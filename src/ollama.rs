//! A client for a local Ollama server: one non-streaming generation per
//! request, constrained to a JSON schema, and the installed model's digest.

use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use ureq::{Agent, Body, http::Response};

use crate::Result;

pub const DEFAULT_MODEL: &str = "gemma4:12b-it-q4_K_M";
pub const DEFAULT_ADDRESS: &str = "127.0.0.1:11434";

/// Sampling options. Every request uses [`sampling`] with its own seed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sampling {
    pub temperature: f64,
    pub top_p: f64,
    /// The context window, in tokens.
    pub num_ctx: u32,
    /// The most output tokens.
    pub num_predict: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u32>,
}

pub fn sampling() -> Sampling {
    Sampling {
        temperature: 0.7,
        top_p: 0.9,
        num_ctx: 8192,
        num_predict: 512,
        seed: None,
    }
}

/// One generated reply and its token counts.
pub struct Reply {
    pub text: String,
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    /// Generation stopped at the token limit.
    pub truncated: bool,
}

#[derive(Serialize)]
struct Generate<'a> {
    model: &'a str,
    prompt: &'a str,
    /// The JSON schema of the reply.
    format: &'a Value,
    stream: bool,
    think: bool,
    options: Sampling,
}

#[derive(Deserialize)]
struct Generated {
    response: String,
    done: bool,
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: u64,
    #[serde(default)]
    eval_count: u64,
}

#[derive(Deserialize)]
struct Tags {
    models: Vec<Tag>,
}

#[derive(Deserialize)]
struct Tag {
    name: String,
    #[serde(default)]
    model: String,
    digest: String,
}

#[derive(Clone)]
pub struct Ollama {
    agent: Agent,
    /// `http://host:port`.
    base: String,
    model: String,
}

impl Ollama {
    /// A client for `model` on the server at `address` (`host:port`); each
    /// request may take up to `timeout`.
    pub fn new(address: &str, model: &str, timeout: Duration) -> Self {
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
        }
    }

    /// The digest of the installed model.
    pub fn digest(&self) -> Result<String> {
        let response = self.agent.get(format!("{}/api/tags", self.base)).call();
        let tags: Tags = read(response)?;
        let mut models = tags.models.into_iter();
        let model = models.find(|tag| tag.name == self.model || tag.model == self.model);
        model
            .map(|tag| tag.digest)
            .ok_or_else(|| format!("Ollama has no model {}", self.model).into())
    }

    /// Generates one reply constrained by the JSON `schema`.
    pub fn generate(&self, prompt: &str, schema: &Value, seed: u32) -> Result<Reply> {
        let request = Generate {
            model: &self.model,
            prompt,
            format: schema,
            stream: false,
            think: false,
            options: Sampling {
                seed: Some(seed),
                ..sampling()
            },
        };
        let url = format!("{}/api/generate", self.base);
        let generated: Generated = read(self.agent.post(url).send_json(&request))?;
        if !generated.done {
            return Err("Ollama returned no complete reply".into());
        }
        Ok(Reply {
            text: generated.response,
            prompt_tokens: generated.prompt_eval_count,
            output_tokens: generated.eval_count,
            truncated: generated.done_reason.as_deref() == Some("length"),
        })
    }
}

/// The JSON body of a successful response.
fn read<T: DeserializeOwned>(
    response: std::result::Result<Response<Body>, ureq::Error>,
) -> Result<T> {
    let mut response = response?;
    let status = response.status();
    if !status.is_success() {
        let body = response.body_mut().read_to_string().unwrap_or_default();
        return Err(format!("Ollama answered HTTP {}: {body}", status.as_u16()).into());
    }
    Ok(response.body_mut().read_json()?)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn requests_carry_the_schema_sampling_and_seed() {
        let schema = json!({"type": "object"});
        let request = Generate {
            model: DEFAULT_MODEL,
            prompt: "p",
            format: &schema,
            stream: false,
            think: false,
            options: Sampling {
                seed: Some(7),
                ..sampling()
            },
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({"model": DEFAULT_MODEL, "prompt": "p", "format": {"type": "object"},
                   "stream": false, "think": false,
                   "options": {"temperature": 0.7, "top_p": 0.9, "num_ctx": 8192, "num_predict": 512, "seed": 7}})
        );
        let recorded = serde_json::to_value(sampling()).unwrap();
        assert!(
            recorded.get("seed").is_none(),
            "a run records sampling without a seed"
        );
    }
}
