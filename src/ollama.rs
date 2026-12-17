//! A client for a local Ollama server: one non-streaming generation per
//! request, constrained to a JSON schema, and the installed model's digest.

use std::{num::NonZeroU32, time::Duration};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use ureq::{Agent, Body, http::Response};

use crate::Result;

/// Sampling settings shared by all requests in a campaign.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Sampling {
    pub temperature: f64,
    pub top_p: f64,
    /// The context window, in tokens.
    pub num_ctx: NonZeroU32,
    /// The most output tokens.
    pub num_predict: NonZeroU32,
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

/// One generated reply and its token counts.
pub struct Reply {
    pub text: String,
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    /// Generation stopped at the token limit.
    pub truncated: bool,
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

    /// The digest of the installed model.
    pub fn digest(&self) -> Result<String> {
        let tags: Tags = read(self.agent.get(format!("{}/api/tags", self.base)).call())?;
        let mut models = tags.models.into_iter();
        let model = models.find(|tag| tag.name == self.model || tag.model == self.model);
        model
            .map(|tag| tag.digest)
            .ok_or_else(|| format!("Ollama has no model {}", self.model).into())
    }

    /// Generates one reply constrained by the JSON `schema`.
    pub fn generate(&self, prompt: &str, schema: &Value, seed: u32) -> Result<Reply> {
        #[derive(Serialize)]
        struct Options {
            #[serde(flatten)]
            sampling: Sampling,
            seed: u32,
        }
        let options = Options {
            sampling: self.sampling,
            seed,
        };
        let request = json!({
            "model": self.model,
            "prompt": prompt,
            "format": schema,
            "stream": false,
            "think": false,
            "options": options,
        });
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
