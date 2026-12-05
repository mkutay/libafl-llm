//! The arms: how each request's replacement is chosen.
//!
//! Every arm answers the same requests: a parent, a typed site, a request
//! seed and an intent. Every arm writes its replacement as a [`Term`] in the
//! same language, so arms differ only in how they choose it.
//!
//! [`Term`]: crate::term::Term

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

pub mod model;
pub mod random;
pub mod structured;

/// How replacements are chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arm {
    /// A random term of the material at hand; see [`random`].
    Random,
    /// A mechanical edit of the request's intent; see [`structured`].
    Structured,
    /// The model sees the original subterm; see [`model`].
    Minimal,
    /// The model also sees the expected type, the binders in scope and the
    /// types of the constants used.
    Typed,
}

impl Arm {
    pub fn uses_model(self) -> bool {
        matches!(self, Self::Minimal | Self::Typed)
    }
}

impl FromStr for Arm {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "random" => Ok(Self::Random),
            "structured" => Ok(Self::Structured),
            "minimal" => Ok(Self::Minimal),
            "typed" => Ok(Self::Typed),
            _ => Err(format!(
                "unknown arm {text}; use random, structured, minimal or typed"
            )),
        }
    }
}

/// What a request's edit is meant to do, and so how it is measured. Each
/// request draws one with its site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Intent {
    /// The same value by a route the kernel must check: accepted, and
    /// measured by the new regions of accepted runs.
    Same,
    /// A nearly equal value: usually rejected, and measured by checking regions.
    Near,
    /// A value at a typing rule's boundary, so far universe levels: measured
    /// by checking regions and verdicts.
    Boundary,
    /// A value that costs more to check: measured by kernel work.
    Cost,
}

impl Intent {
    pub const ALL: [Self; 4] = [Self::Same, Self::Near, Self::Boundary, Self::Cost];

    pub fn name(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Near => "near",
            Self::Boundary => "boundary",
            Self::Cost => "cost",
        }
    }
}

impl fmt::Display for Intent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Intent {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|intent| intent.name() == text)
            .ok_or_else(|| format!("unknown intent {text}; use same, near, boundary or cost"))
    }
}
