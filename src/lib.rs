//! Local, context-aware LLM fuzzing of the Lean kernel.
//!
//! A LibAFL loop replaces one local subterm of an exported Lean declaration,
//! using a random recipe or a local Ollama model, and checks every new export
//! with the official Lean kernel, Nanoda and con-leche.

#![cfg(unix)]

pub mod arena;
pub mod checkers;
pub mod export;
pub mod fuzz;
pub mod mutator;
pub mod ollama;
mod process;
pub mod recipe;

use sha2::{Digest, Sha256};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The lowercase hexadecimal SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
