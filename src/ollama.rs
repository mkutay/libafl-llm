//! A minimal client for a local Ollama server.
//!
//! Requests use HTTP/1.0, so the server closes the connection after one
//! unchunked response.

use std::{
    io::{Read, Write},
    net::TcpStream,
    time::Duration,
};

use serde_json::{Value, json};

use crate::Result;

pub const DEFAULT_MODEL: &str = "gemma4:12b-it-q4_K_M";
pub const DEFAULT_ADDRESS: &str = "127.0.0.1:11434";

/// Sampling options shared by every request; each request adds its own seed.
pub fn sampling() -> Value {
    json!({"temperature": 0.7, "top_p": 0.9, "num_ctx": 8192, "num_predict": 512})
}

/// One generated reply and its token counts.
pub struct Reply {
    pub text: String,
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    /// Generation stopped at the token limit.
    pub truncated: bool,
}

#[derive(Clone)]
pub struct Ollama {
    address: String,
    model: String,
    timeout: Duration,
}

impl Ollama {
    pub fn new(address: &str, model: &str, timeout: Duration) -> Self {
        Self {
            address: address.into(),
            model: model.into(),
            timeout,
        }
    }

    /// The digest of the installed model.
    pub fn digest(&self) -> Result<String> {
        let tags = self.request("GET", "/api/tags", None)?;
        let models = tags["models"].as_array().into_iter().flatten();
        let mut matching = models.filter(|m| m["name"] == self.model || m["model"] == self.model);
        let digest = matching.next().and_then(|m| m["digest"].as_str());
        digest
            .map(str::to_owned)
            .ok_or_else(|| format!("Ollama has no model {}", self.model).into())
    }

    /// Generates one reply constrained by the JSON `schema`.
    pub fn generate(&self, prompt: &str, schema: &Value, seed: u32) -> Result<Reply> {
        let mut options = sampling();
        options["seed"] = seed.into();
        let body = json!({"model": self.model, "prompt": prompt, "format": schema, "stream": false, "think": false, "options": options});
        let response = self.request("POST", "/api/generate", Some(&body))?;
        let text = response["response"].as_str();
        let text = text
            .filter(|_| response["done"] == true)
            .ok_or("Ollama returned no complete reply")?;
        Ok(Reply {
            text: text.into(),
            prompt_tokens: response["prompt_eval_count"].as_u64().unwrap_or(0),
            output_tokens: response["eval_count"].as_u64().unwrap_or(0),
            truncated: response["done_reason"] == "length",
        })
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let body = body
            .map(serde_json::to_vec)
            .transpose()?
            .unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.0\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            self.address,
            body.len()
        );
        let mut stream = TcpStream::connect(&self.address)?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        stream.write_all(&[head.as_bytes(), &body].concat())?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        parse_response(&response)
    }
}

/// The JSON body of a successful HTTP response.
fn parse_response(response: &str) -> Result<Value> {
    let (head, body) = response
        .split_once("\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let status = head.split(' ').nth(1).unwrap_or_default();
    if status != "200" {
        return Err(format!("Ollama answered HTTP {status}: {body}").into());
    }
    Ok(serde_json::from_str(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_successful_json_responses_are_accepted() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"done\":true}";
        assert_eq!(parse_response(ok).unwrap(), json!({"done": true}));
        assert!(parse_response("HTTP/1.1 404 Not Found\r\n\r\n{\"error\":\"model\"}").is_err());
        assert!(parse_response("HTTP/1.1 200 OK\r\n\r\nnot json").is_err());
        assert!(parse_response("no header").is_err());
    }
}
