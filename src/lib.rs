//! Local, context-aware LLM fuzzing of the Lean kernel.
//!
//! A LibAFL loop replaces one local subterm of an exported Lean declaration
//! per request, with a term that an arm chooses: a random term, a mechanical
//! edit, or one that a local Ollama model writes. It checks every new export
//! with the official Lean kernel, Nanoda and con-leche, and measures the
//! official kernel's region coverage and work.
//!
//! - [`export`] reads exports into typed rows and edits them; [`term`] is the
//!   tree form of a replacement and [`text`] its notation.
//! - [`typing`] finds the typed edit sites; [`arms`] chooses replacements.
//! - [`mutator`] and [`fuzz`] run the loop with [`checkers`] and [`coverage`];
//!   [`summary`] totals a run.

#![cfg(unix)]

pub mod arena;
pub mod arms;
pub mod checkers;
pub mod coverage;
pub mod export;
pub mod fuzz;
pub mod mutator;
pub mod ollama;
mod process;
pub mod summary;
pub mod term;
pub mod text;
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
