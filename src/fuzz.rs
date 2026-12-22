//! Shared harness and public entry points for campaigns and site checks.

mod calibration;
mod campaign;
mod floor;
mod sites;

pub use campaign::{Config, run, run_with_model};
pub use sites::{SiteCheck, SiteCheckConfig, check_sites};

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Display,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use libafl::Error;
use serde::{Serialize, Serializer};

use crate::{
    Result,
    checkers::{Checked, Checkers, Comparison, Verdict},
    lean::{Export, Parents},
};

/// The seeds, controls, checkers and run directory that every command
/// calibrates. The run directory is implicit and the tool paths are recorded
/// with the corresponding binary hashes.
#[derive(Clone, Serialize)]
pub struct Harness {
    /// Lean source file, directory or manifest of candidates.
    pub seeds: PathBuf,
    /// Select candidate names starting with this prefix.
    pub group: String,
    /// Independent Lean sources whose exports every checker must refuse.
    pub controls: PathBuf,
    /// `lean` from a `KERNEL_COVERAGE` build; see [`crate::checkers::LEAN_REVISION`].
    #[serde(skip)]
    pub lean: PathBuf,
    /// Executables to compare with the official kernel.
    #[serde(skip)]
    pub comparisons: BTreeMap<Comparison, PathBuf>,
    /// Directory of the LLVM tools matching the Clang that built Lean.
    #[serde(skip)]
    pub llvm: PathBuf,
    /// A new directory for the run.
    #[serde(skip)]
    pub output: PathBuf,
    /// The deadline for each checker process.
    #[serde(rename = "checker_timeout_ms", serialize_with = "milliseconds")]
    pub checker_timeout: Duration,
    /// The deadline for each Lean worker request, recorded with the frontend.
    #[serde(skip)]
    pub worker_timeout: Duration,
}

fn milliseconds<S: Serializer>(
    value: &Duration,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_u128(value.as_millis())
}

/// Calibrated inputs and checker state shared by both commands.
struct Setup {
    parents: Parents,
    kernels: Kernels,
    seeds: Vec<AdmittedSeed>,
    baseline: BTreeSet<u32>,
    model_digest: Option<String>,
}

struct AdmittedSeed {
    name: String,
    export: Export,
}

/// The comparison checkers that accepted each corpus entry, by SHA-256: the
/// ones that check the entry's mutants.
type Compared = HashMap<String, BTreeSet<Comparison>>;

/// Runs the configured checkers on each input.
struct Kernels {
    checkers: Checkers,
    work: PathBuf,
    compared: Rc<RefCell<Compared>>,
}

impl Kernels {
    /// Checks a mutant of the corpus entry `parent` with the official kernel
    /// and the comparison checkers that accepted the parent.
    fn check(&self, export: &[u8], parent: &str) -> Result<Checked> {
        let compared = self.compared.borrow();
        let comparisons = compared
            .get(parent)
            .ok_or("a parent is not in the corpus")?;
        self.checkers.check(export, &self.work, comparisons)
    }
}

fn require_checker_setup(checked: &Checked, context: impl Display) -> Result<()> {
    if let Some((name, _)) = checked.verdicts().find(|(_, v)| *v == Verdict::SetupError) {
        return Err(format!("{name} setup error {context}").into());
    }
    Ok(())
}

fn write_json(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<()> {
    Ok(fs::write(path, serde_json::to_vec_pretty(value)?)?)
}

pub(crate) fn failure(error: impl ToString) -> Error {
    Error::unknown(error.to_string())
}
