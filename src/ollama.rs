//! A client for a local Ollama server: one non-streaming generation per
//! request for a Lean term, and the installed model's digest.

use std::{num::NonZeroU32, sync::LazyLock, time::Duration};

use clap::{ArgAction, Args};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use ureq::{Agent, Body, http::Response};

use crate::{
    Result,
    model::{Model, Reply},
};

/// Shared with the cloud warm-up. Only the cloud installation pins the digest.
#[derive(Deserialize)]
pub(crate) struct Defaults {
    pub model: String,
    num_ctx: NonZeroU32,
}

pub(crate) static DEFAULTS: LazyLock<Defaults> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../ollama.json")).expect("invalid ollama.json")
});

/// Sampling settings shared by all requests in a campaign.
#[derive(Args, Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Sampling {
    /// Sampling temperature.
    #[arg(long, default_value_t = 0.7)]
    pub temperature: f64,
    /// Nucleus sampling probability.
    #[arg(long, default_value_t = 0.9)]
    pub top_p: f64,
    /// Context window in tokens.
    #[arg(long, default_value_t = DEFAULTS.num_ctx)]
    pub num_ctx: NonZeroU32,
    /// Maximum output tokens per reply. A reply that reaches it fails.
    #[arg(long, default_value = "256")]
    pub num_predict: NonZeroU32,
    /// End each reply at its first blank line.
    #[arg(long, action = ArgAction::Set, default_value_t = false)]
    pub stop_at_blank_line: bool,
}

impl Sampling {
    pub(crate) fn validate(&self) -> Result<()> {
        if !self.temperature.is_finite() || self.temperature < 0.0 {
            return Err("temperature must be finite and nonnegative".into());
        }
        if !(0.0..=1.0).contains(&self.top_p) {
            return Err("top-p must be between 0 and 1".into());
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Ollama {
    agent: Agent,
    /// `http://host:port`.
    base: String,
    model: String,
    sampling: Sampling,
}

impl Ollama {
    pub fn new(address: &str, model: &str, timeout: Duration, sampling: Sampling) -> Self {
        let agent = Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            // One connection per request: model calls are seconds apart.
            .max_idle_connections(0)
            .build()
            .into();
        Self {
            agent,
            base: format!("http://{address}"),
            model: model.into(),
            sampling,
        }
    }

    fn request(&self, prompt: &str, seed: u32) -> serde_json::Value {
        let mut request = json!({
            "model": self.model,
            "prompt": prompt,
            "stream": false,
            "think": false,
            "options": {
                "seed": seed,
                "temperature": self.sampling.temperature,
                "top_p": self.sampling.top_p,
                "num_ctx": self.sampling.num_ctx,
                "num_predict": self.sampling.num_predict,
            },
        });
        if self.sampling.stop_at_blank_line {
            request["options"]["stop"] = json!(["\n\n"]);
        }
        request
    }
}

impl Model for Ollama {
    /// The digest of the installed model.
    fn digest(&self) -> Result<String> {
        let response = self.agent.get(format!("{}/api/tags", self.base)).call()?;
        model_digest(response, &self.model)
    }

    /// The response body contains the model's plain Lean text.
    fn generate(&mut self, prompt: &str, seed: u32) -> Result<Reply> {
        let request = self.request(prompt, seed);
        let url = format!("{}/api/generate", self.base);
        read(self.agent.post(url).send_json(request)?)
    }
}

fn model_digest(response: Response<Body>, name: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct Tags {
        models: Vec<Tag>,
    }
    #[derive(Deserialize)]
    struct Tag {
        name: String,
        model: Option<String>,
        digest: String,
    }
    let tags: Tags = read(response)?;
    tags.models
        .into_iter()
        .find(|tag| tag.name == name || tag.model.as_deref() == Some(name))
        .map(|tag| tag.digest)
        .ok_or_else(|| format!("Ollama has no model {name}").into())
}

fn read<T: DeserializeOwned>(mut response: Response<Body>) -> Result<T> {
    let status = response.status();
    if !status.is_success() {
        let body = response.body_mut().read_to_string().unwrap_or_default();
        return Err(format!("Ollama answered HTTP {}: {body}", status.as_u16()).into());
    }
    Ok(response.body_mut().read_json()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(body: &str) -> Response<Body> {
        Response::new(Body::builder().data(body))
    }

    #[test]
    fn generation_requests_plain_text() {
        let mut client = Ollama::new(
            "localhost",
            "test",
            Duration::from_secs(1),
            Sampling {
                temperature: 0.0,
                top_p: 1.0,
                num_ctx: NonZeroU32::MIN,
                num_predict: NonZeroU32::MIN,
                stop_at_blank_line: false,
            },
        );
        let request = client.request("example := Prop", 23);
        assert_eq!(request["prompt"], "example := Prop");
        assert_eq!(request["options"]["seed"], 23);
        assert!(request.get("format").is_none());
        assert_eq!(request["think"], false);
        assert_eq!(request["stream"], false);
        assert!(request["options"].get("stop").is_none());

        client.sampling.stop_at_blank_line = true;
        let request = client.request("example := Prop", 23);
        assert_eq!(request["options"]["stop"], json!(["\n\n"]));
    }

    #[test]
    fn digest_matches_either_model_identifier() {
        let tags = r#"{"models":[{"name":"first","digest":"a"},{"name":"second","model":"alias","digest":"b"}]}"#;
        assert_eq!(model_digest(response(tags), "first").unwrap(), "a");
        assert_eq!(model_digest(response(tags), "alias").unwrap(), "b");
        assert!(model_digest(response(tags), "missing").is_err());
    }

    #[test]
    fn token_counts_are_a_pair_even_when_one_is_zero() {
        let full: Reply = read(response(
            r#"{"done":true,"response":"ok","prompt_eval_count":0,"eval_count":3}"#,
        ))
        .unwrap();
        assert_eq!(full.tokens(), Some([0, 3]));
        let cut: Reply = read(response(
            r#"{"done":true,"done_reason":"length","response":"partial","eval_count":2}"#,
        ))
        .unwrap();
        assert!(cut.truncated());
        assert_eq!(cut.tokens(), None);
    }

    #[test]
    fn http_errors_include_the_status_and_diagnostic() {
        let error = Response::builder()
            .status(500)
            .body(Body::builder().data("model failed"))
            .unwrap();
        let message = read::<Reply>(error).unwrap_err().to_string();
        assert!(message.contains("500") && message.contains("model failed"));
    }
}
