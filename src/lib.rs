//! Local mutation and differential checking of exported Lean core terms.
//! Checker processes use LibAFL's command executor and observers.

#![cfg(unix)]

pub mod arena;
pub mod kernel_pilot;
pub mod kernel_study;

mod artifacts;

use std::error::Error as StdError;

use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, Box<dyn StdError>>;

/// Process outcomes, before interpreting a checker's stage and diagnostics.
/// The serialized exit-one label is retained for existing kernel archives;
/// it does not by itself establish semantic rejection.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    ExitZero,
    DiagnosticRejection,
    AbnormalExit,
    Signal,
    Timeout,
}
