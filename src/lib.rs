//! Local, context-aware mutation of exported Lean terms.
//!
//! [`fuzz::run`] uses Ollama. [`fuzz::run_with_model`] accepts a model callback
//! for replay. Both use the same [`lean`] frontend, [`checkers`] and [`coverage`].

#![cfg(unix)]

pub mod arms;
pub mod checkers;
pub mod coverage;
pub mod export;
pub mod fuzz;
pub mod lean;
pub mod model;
pub mod mutator;
pub mod ollama;
mod process;
pub mod seed;
pub mod summary;
pub mod term;
pub mod typing;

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
