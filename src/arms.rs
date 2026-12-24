//! The context and mutation goal given to the model.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// How much context the model sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Arm {
    /// The original subterm and the names of the locals in scope.
    Minimal,
    /// Also include the expected type and the types of locals and dependencies.
    Typed,
}

/// The edit goal drawn alongside each site.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Intent {
    /// A definitionally equal term.
    Same,
    /// A small change to the original.
    Near,
    /// A typing boundary, such as a universe level or projection.
    Boundary,
}

impl Intent {
    pub const ALL: [Self; 3] = [Self::Same, Self::Near, Self::Boundary];
}
