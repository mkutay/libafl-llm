//! Import Kernel Arena's published exports as provenance-preserving mutation seeds.

mod corpus;
pub mod mutations;
pub mod study;
pub use corpus::{DEFAULT_BASE, fetch, import, select_seeds, verify, verify_selection};
