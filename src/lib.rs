//! Local mutation and differential checking of exported Lean core terms.
//! Checker processes use LibAFL's command executor and observers.

#![cfg(unix)]

pub mod arena;

mod artifacts;

use std::error::Error as StdError;

use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, Box<dyn StdError>>;

/// How a checker process ended, before interpreting its output.
/// The exit code and signal number are recorded separately.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Exited,
    Signal,
    Timeout,
}
