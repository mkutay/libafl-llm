//! Local, context-aware LLM fuzzing of the Lean kernel.
//!
//! A LibAFL loop replaces one local subterm of an exported Lean declaration
//! with a random term or one that a local Ollama model writes, checks every
//! new export with the official Lean kernel, Nanoda and con-leche, and
//! measures the official kernel's region coverage.

#![cfg(unix)]

pub mod arena;
pub mod checkers;
pub mod coverage;
pub mod export;
pub mod fuzz;
pub mod mutator;
pub mod ollama;
mod process;
pub mod random;
pub mod structured;
pub mod term;

use std::{
    fs,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The lowercase hexadecimal SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The canonical form of a path that must exist, naming it on error.
pub(crate) fn canonical(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()).into())
}
