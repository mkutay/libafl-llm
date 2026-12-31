//! Shared harness and public entry points for campaigns and site checks.

mod calibration;
mod campaign;
mod floor;
mod sites;

pub use campaign::{Config, run};
pub use sites::{SiteCheck, SiteCheckConfig, check_sites};

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    fmt::Display,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use clap::{Args, builder::ArgPredicate};
use libafl::Error;
use serde::Serialize;
use serde_json::json;

use crate::{
    Result,
    checkers::{Checked, Checkers, Verdict},
    lean::{Export, Frontend, Parents},
    sha256,
    toolchain::Toolchains,
    write_json_line,
};

/// Toolchains and deadline for the kernel checkers.
#[derive(Args, Clone, Serialize)]
pub struct CheckerOptions {
    /// Directory of the Lean nightly that lean-toolchain names.
    #[arg(
        long,
        value_name = "DIR",
        env = "LIBAFL_LLM_LEAN",
        hide_env_values = true
    )]
    #[serde(skip)]
    pub lean: PathBuf,
    /// Directory of the latest Lean release, whose kernel joins the comparison.
    #[arg(
        long,
        value_name = "DIR",
        env = "LIBAFL_LLM_RELEASE",
        hide_env_values = true
    )]
    #[serde(skip)]
    pub release: Option<PathBuf>,
    /// Directory of the instrumented kernel built by scripts/build_kernel.py.
    #[arg(
        long,
        value_name = "DIR",
        env = "LIBAFL_LLM_KERNEL",
        hide_env_values = true,
        default_value = "target/kernel"
    )]
    #[serde(skip)]
    pub kernel: PathBuf,
    /// Deadline for each checker process in milliseconds.
    #[arg(
        long = "timeout-ms",
        value_name = "TIMEOUT_MS",
        default_value_t = 30_000
    )]
    pub checker_timeout_ms: u64,
}

impl CheckerOptions {
    pub fn open(&self) -> Result<Checkers> {
        let toolchains = Toolchains::open(&self.lean, self.release.as_deref(), &self.kernel)?;
        Checkers::new(&toolchains, Duration::from_millis(self.checker_timeout_ms))
    }
}

/// Shared settings for campaigns and site checks. Run records identify the
/// programs by their hashes and record the worker timeout with the frontend.
#[derive(Args, Clone, Serialize)]
pub struct Harness {
    #[command(flatten)]
    #[serde(flatten)]
    pub checkers: CheckerOptions,
    /// New directory for the run.
    #[arg(long, value_name = "NEW_DIR")]
    #[serde(skip)]
    pub output: PathBuf,
    // Resolve the conditional default before Clap fills in the default seeds path.
    /// Seed name prefix. Defaults to tutorial/ for bundled seeds and all names with --seeds.
    #[arg(
        long,
        value_name = "PREFIX",
        hide_default_value = true,
        default_value = "tutorial/",
        default_value_if("seeds", ArgPredicate::IsPresent, "")
    )]
    pub group: String,
    /// JSON manifest of .lean files and their SHA-256 hashes.
    #[arg(long, value_name = "PATH", default_value = "seeds/seeds.json")]
    pub seeds: PathBuf,
    /// Separate JSON manifest of Lean sources the checkers must reject.
    #[arg(long, value_name = "PATH", default_value = "seeds/controls.json")]
    pub controls: PathBuf,
    /// Deadline for each Lean worker request in milliseconds.
    #[arg(long, default_value_t = 60_000)]
    #[serde(skip)]
    pub worker_timeout_ms: u64,
}

/// Calibrated inputs and checker state shared by both commands.
struct Setup {
    parents: Parents,
    kernels: Kernels,
    seeds: Vec<(String, Export)>,
    /// The regions that each admitted seed reaches, by its SHA-256.
    profiles: HashMap<String, Vec<u32>>,
    model_digest: Option<String>,
}

/// The comparison checkers that accepted each corpus entry's whole program, by SHA-256.
type Compared = HashMap<String, BTreeSet<String>>;

/// Runs the configured checkers on each input.
struct Kernels {
    checkers: Checkers,
    work: PathBuf,
    compared: RefCell<Compared>,
    parts: RefCell<HashMap<(String, String), BTreeSet<String>>>,
    part_log: fs::File,
}

impl Kernels {
    /// Checkers for edits of this declaration. A checker that declined the
    /// parent's part may judge a mutant whose edit removed what it declined.
    fn comparisons(
        &self,
        frontend: &mut Frontend,
        parent: &str,
        declaration: &str,
    ) -> Result<BTreeSet<String>> {
        let key = (parent.to_owned(), declaration.to_owned());
        if let Some(selected) = self.parts.borrow().get(&key) {
            return Ok(selected.clone());
        }
        let mut selected = self
            .compared
            .borrow()
            .get(parent)
            .cloned()
            .ok_or("a parent is not in the corpus")?;
        let missing = &self.checkers.comparisons() - &selected;
        if !missing.is_empty() {
            let bytes = frontend.part(parent, declaration)?;
            let comparisons = self.checkers.compare(&bytes, &self.work, &missing)?;
            let row = json!({
                "parent": parent, "declaration": declaration,
                "part": sha256(&bytes), "comparisons": comparisons,
            });
            write_json_line(&self.part_log, &row)?;
            for (name, result) in comparisons {
                match result.verdict {
                    Verdict::Accepted | Verdict::Unsupported => {
                        selected.insert(name);
                    }
                    Verdict::SetupError => {
                        return Err(
                            format!("{name} setup error on {declaration} of {parent}").into()
                        );
                    }
                    _ => {}
                }
            }
        }
        self.parts.borrow_mut().insert(key, selected.clone());
        Ok(selected)
    }

    fn check(&self, export: &[u8], comparisons: &BTreeSet<String>) -> Result<Checked> {
        self.checkers.check(export, &self.work, comparisons)
    }

    fn check_official(&self, export: &[u8]) -> Result<Checked> {
        self.check(export, &BTreeSet::new())
    }
}

fn require_checker_setup(checked: &Checked, context: impl Display) -> Result<()> {
    if let Some((name, _)) = checked.verdicts().find(|(_, v)| *v == Verdict::SetupError) {
        return Err(format!("{name} setup error {context}").into());
    }
    Ok(())
}

/// Where a run keeps the export with this SHA-256.
pub(crate) fn input_path(output: &Path, hash: &str) -> PathBuf {
    output.join("inputs").join(format!("{hash}.ndjson"))
}

fn write_json(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<()> {
    Ok(fs::write(path, serde_json::to_vec_pretty(value)?)?)
}

pub(crate) fn failure(error: impl ToString) -> Error {
    Error::unknown(error.to_string())
}
