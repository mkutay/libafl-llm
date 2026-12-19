//! The context and mutation goal given to the model.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

/// How much context the model sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arm {
    /// The original subterm and the names of the locals in scope.
    Minimal,
    /// Also include the expected type and the types of locals and dependencies.
    Typed,
}

impl FromStr for Arm {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "minimal" => Ok(Self::Minimal),
            "typed" => Ok(Self::Typed),
            _ => Err(format!("unknown arm {text} (expected minimal or typed)")),
        }
    }
}

/// The edit goal drawn alongside each site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Intent {
    /// A definitionally equal term.
    Same,
    /// A small change to the original.
    Near,
    /// A typing boundary, such as a universe level or projection.
    Boundary,
    /// A definitionally equal term that takes more work to check.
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
