//! Local, context-aware mutation of Lean terms.
//!
//! [`fuzz::run`] takes a [`model::Model`], either the CLI's [`ollama::Ollama`]
//! client or a replay of saved replies.

#![cfg(unix)]

pub mod arms;
pub mod checkers;
pub mod coverage;
pub mod fuzz;
pub mod lean;
pub mod model;
pub mod mutator;
pub mod ollama;
mod process;
pub mod seed;
pub mod summary;
pub mod toolchain;

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::Serialize;
use sha2::{Digest, Sha256};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The lowercase hexadecimal SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Writes one compact JSON value followed by a newline.
pub fn write_json_line(
    mut writer: impl Write,
    value: &(impl Serialize + ?Sized),
) -> io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    writer.write_all(&line)
}

/// The canonical form of a path that must exist, naming it on error.
pub(crate) fn canonical(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()).into())
}
