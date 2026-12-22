//! The official Lean kernel and the Nanoda and con-leche checkers.

use std::{
    collections::{BTreeMap, BTreeSet},
    env::{self, consts::DLL_SUFFIX},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Result, canonical,
    coverage::{self, Coverage, Profiler},
    process::{self, Outcome, Record},
    sha256,
};

/// Lean 4.36.0 with the `KERNEL_COVERAGE` build option, whose kernel coverage
/// ends at a rejected declaration: the `kernel-coverage` branch of
/// <https://github.com/mkutay/lean4>. Its build also provides `leanchecker`.
pub const LEAN_REVISION: &str = "ecf6e526fbab154bce752432c3d71a80f757bacf";
const NANODA_REVISION: &str = "7aa17cf6d5aca6a298db935f5a317076db2d1e25";
const NANODA_VERSION: &str = "0.4.33";
const CON_LECHE_REVISION: &str = "b46cb0e6138d975e657857526839a3c7d8a1df20";

const INPUT: &str = "input.ndjson";
const NANODA_CONFIG_FILE: &str = "nanoda.json";
const OFFICIAL_ENV: &[(&str, &str)] = &[("LLVM_PROFILE_FILE", coverage::PROFILE)];

/// Environment options read by the pinned con-leche executable.
const CON_LECHE_ENV: &[&str] = &[
    "CON_LECHE_INFER_ONLY",
    "CON_LECHE_INMODEL",
    "CON_LECHE_INMODEL_CENSUS",
    "CON_LECHE_INMODEL_DUMP",
    "CON_LECHE_NO_PROOF_CERTS",
    "CON_LECHE_PROJREC_TRACE",
    "CON_LECHE_ROUTE_TRACE",
    "CON_LECHE_VERBOSE",
];

/// Differential checkers are keyed by name. Only official Lean supplies coverage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Comparison {
    Nanoda,
    ConLeche,
}

impl Comparison {
    pub fn name(self) -> &'static str {
        match self {
            Self::Nanoda => "nanoda",
            Self::ConLeche => "con-leche",
        }
    }
}

/// A binary and its SHA-256, as a run records it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Binary {
    pub path: PathBuf,
    pub sha256: String,
}

impl Binary {
    pub fn of(path: &Path) -> Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            sha256: sha256(&fs::read(path)?),
        })
    }
}

/// A checker's identity and invocation, as recorded in a run.
#[derive(Serialize)]
struct CheckerSetup {
    #[serde(flatten)]
    binary: Binary,
    /// Source pin from the setup instructions.
    expected_revision: &'static str,
    /// The reported version, when the checker provides one.
    version: Option<String>,
    args: &'static [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<&'static str, String>,
}

/// One thread, a 32 MiB stack, Lean's three standard axioms and no others,
/// natural and string extensions, and no output but the success line that
/// marks acceptance.
const NANODA_CONFIG: &str = r#"{"export_file_path":"input.ndjson","num_threads":1,"stack_size_bytes":33554432,"permitted_axioms":["propext","Quot.sound","Classical.choice"],"unpermitted_axiom_hard_error":true,"nat_extension":true,"string_extension":true,"print_success_message":true,"print_axioms":false}"#;

/// One checker's judgement of an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Accepted,
    /// A typed rejection.
    Rejected,
    /// A Nanoda panic, its usual way of refusing an ill-typed term.
    Panic,
    ParseError,
    SetupError,
    Unsupported,
    Signal,
    Timeout,
    /// An exit status or output that none of the above explains.
    Unknown,
}

/// A single checker's result for an export.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct CheckResult {
    pub verdict: Verdict,
    pub seconds: f64,
}

impl CheckResult {
    fn from_run(run: &Record, interpret: fn(&Record) -> Verdict) -> Self {
        let verdict = match run.outcome {
            Outcome::Timeout => Verdict::Timeout,
            Outcome::Signal => Verdict::Signal,
            Outcome::Exited => interpret(run),
        };
        Self {
            verdict,
            seconds: run.seconds,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checked {
    pub official: CheckResult,
    pub comparisons: BTreeMap<Comparison, CheckResult>,
    /// The official kernel's error line when it rejects the export.
    pub kernel_error: Option<String>,
    /// Absent on setup failure or when a stopped official run left no profile.
    pub coverage: Option<Coverage>,
}

impl Checked {
    pub fn results(&self) -> impl Iterator<Item = (&'static str, &CheckResult)> {
        std::iter::once(("official", &self.official)).chain(
            self.comparisons
                .iter()
                .map(|(kind, result)| (kind.name(), result)),
        )
    }

    pub fn verdicts(&self) -> impl Iterator<Item = (&'static str, Verdict)> {
        self.results().map(|(name, result)| (name, result.verdict))
    }

    /// The comparison checkers that accepted the export, which alone check its
    /// mutants: a refusal of the parent leaves nothing to compare them with.
    pub fn accepted_by(&self) -> BTreeSet<Comparison> {
        self.comparisons
            .iter()
            .filter(|(_, result)| result.verdict == Verdict::Accepted)
            .map(|(&kind, _)| kind)
            .collect()
    }

    /// An acceptance disagreement or an unexplained outcome. A Nanoda panic
    /// on a rejected export is an expected refusal.
    pub fn lead(&self) -> bool {
        use Verdict::*;
        let official = self.official.verdict;
        self.verdicts().any(|(_, v)| match v {
            Signal | Timeout | Unknown => true,
            SetupError => false,
            _ => official != SetupError && (v == Accepted) != (official == Accepted),
        })
    }
}

/// The recorded setup is the one used to launch each checker.
#[derive(Serialize)]
pub struct Checkers {
    official: CheckerSetup,
    #[serde(flatten)]
    comparisons: BTreeMap<Comparison, CheckerSetup>,
    #[serde(skip)]
    timeout: Duration,
    #[serde(skip)]
    pub profiler: Profiler,
}

impl Checkers {
    pub fn new(
        lean: &Path,
        comparisons: &BTreeMap<Comparison, PathBuf>,
        llvm: &Path,
        timeout: Duration,
    ) -> Result<Self> {
        let lean = canonical(lean)?;
        let bin = lean.parent().ok_or("lean has no parent directory")?;
        let library = bin.join(format!("../lib/lean/libleanshared{DLL_SUFFIX}"));
        let scratch = tempfile::tempdir()?;
        let version = process::run(&lean, &["--version"], OFFICIAL_ENV, scratch.path(), timeout)?;
        if version.exit_code != Some(0) || !version.stdout.contains(LEAN_REVISION) {
            return Err(format!("{} is not at revision {LEAN_REVISION}", lean.display()).into());
        }
        let official = CheckerSetup {
            binary: Binary::of(&canonical(&bin.join("leanchecker"))?)?,
            expected_revision: LEAN_REVISION,
            version: Some(version.stdout.trim().to_owned()),
            args: &["--from-export", INPUT],
            env: OFFICIAL_ENV
                .iter()
                .map(|&(k, v)| (k, v.to_owned()))
                .collect(),
            config: None,
        };
        let mut programs = BTreeMap::new();
        for (&kind, path) in comparisons {
            programs.insert(kind, kind.setup(path, scratch.path(), timeout)?);
        }
        Ok(Self {
            official,
            comparisons: programs,
            timeout,
            profiler: Profiler::new(llvm, &library)?,
        })
    }

    /// The comparison checkers of this run.
    pub fn comparisons(&self) -> BTreeSet<Comparison> {
        self.comparisons.keys().copied().collect()
    }

    /// Read the official profile before running the configured checkers among
    /// `selected`, stopping at the first setup error and returning the results
    /// collected so far.
    pub fn check(
        &self,
        export: &[u8],
        dir: &Path,
        selected: &BTreeSet<Comparison>,
    ) -> Result<Checked> {
        self.profiler.clear(dir)?;
        let run = self.official.run(export, dir, self.timeout)?;
        let official = CheckResult::from_run(&run, lean_verdict);
        let coverage = match official.verdict {
            Verdict::SetupError => None,
            _ => self.profiler.read(dir, run.outcome == Outcome::Exited)?,
        };
        let kernel_error = (official.verdict == Verdict::Rejected).then(|| {
            run.stdout
                .lines()
                .find(|line| line.starts_with("(kernel)"))
                .or_else(|| run.stdout.lines().next())
                .unwrap_or_default()
                .to_owned()
        });
        let mut comparisons = BTreeMap::new();
        if official.verdict != Verdict::SetupError {
            let programs = self.comparisons.iter();
            for (&kind, program) in programs.filter(|(kind, _)| selected.contains(kind)) {
                let result = kind.check(program, export, dir, self.timeout)?;
                comparisons.insert(kind, result);
                if result.verdict == Verdict::SetupError {
                    break;
                }
            }
        }
        Ok(Checked {
            official,
            comparisons,
            kernel_error,
            coverage,
        })
    }
}

impl CheckerSetup {
    fn run(&self, export: &[u8], dir: &Path, timeout: Duration) -> Result<Record> {
        fs::write(dir.join(INPUT), export)?;
        let env: Vec<_> = self.env.iter().map(|(&k, v)| (k, v.as_str())).collect();
        process::run(&self.binary.path, self.args, &env, dir, timeout)
    }
}

impl Comparison {
    fn setup(self, path: &Path, dir: &Path, timeout: Duration) -> Result<CheckerSetup> {
        let path = canonical(path)?;
        let binary = Binary::of(&path)?;
        match self {
            Self::Nanoda => {
                let help = process::run(&path, &["--help"], &[], dir, timeout)?;
                let banner = help.stdout.lines().next().unwrap_or_default();
                if help.exit_code != Some(0)
                    || banner.strip_prefix("nanoda_bin ") != Some(NANODA_VERSION)
                {
                    return Err(format!(
                        "{} --help must report nanoda_bin {NANODA_VERSION}. Got {banner:?} ({:?}, exit code {:?}). \
                         Install revision {NANODA_REVISION} as shown in the README.",
                        path.display(), help.outcome, help.exit_code
                    ).into());
                }
                Ok(CheckerSetup {
                    binary,
                    expected_revision: NANODA_REVISION,
                    version: Some(NANODA_VERSION.into()),
                    args: &[NANODA_CONFIG_FILE],
                    config: Some(serde_json::from_str(NANODA_CONFIG)?),
                    env: BTreeMap::new(),
                })
            }
            Self::ConLeche => Ok(CheckerSetup {
                binary,
                expected_revision: CON_LECHE_REVISION,
                version: None,
                args: &["--verified", "--jobs=1", INPUT],
                config: None,
                env: CON_LECHE_ENV
                    .iter()
                    .filter_map(|&name| {
                        env::var_os(name).map(|value| (name, value.to_string_lossy().into_owned()))
                    })
                    .collect(),
            }),
        }
    }

    fn check(
        self,
        program: &CheckerSetup,
        export: &[u8],
        dir: &Path,
        timeout: Duration,
    ) -> Result<CheckResult> {
        let interpret = match self {
            Self::Nanoda => {
                fs::write(dir.join(NANODA_CONFIG_FILE), NANODA_CONFIG)?;
                nanoda_verdict
            }
            Self::ConLeche => con_leche_verdict,
        };
        let run = program.run(export, dir, timeout)?;
        Ok(CheckResult::from_run(&run, interpret))
    }
}

fn lean_verdict(run: &Record) -> Verdict {
    use Verdict::*;
    let says = |text: &str| run.stdout.contains(text) || run.stderr.contains(text);
    let rejected = says("Lean default kernel rejects the solution:")
        || says("Quotient post-check rejects the solution:");
    let setup = says("Exactly one export file expected")
        || says("no such file or directory")
        || says("permission denied");
    let mut lines = run.stderr.lines().chain(run.stdout.lines());
    match run.exit_code {
        Some(0) if says("Lean default kernel accepts the solution") => Accepted,
        Some(1) if rejected => Rejected,
        Some(1) if lines.any(export_error) => ParseError,
        Some(1) if setup => SetupError,
        _ => Unknown,
    }
}

/// Recognise LeanExport.Parse diagnostics without treating every exception as a parse error.
fn export_error(line: &str) -> bool {
    let msg = line.strip_prefix("uncaught exception: ").unwrap_or(line);
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| msg.starts_with(prefix));
    if starts(&["Name", "Expr", "Level", "RecursorRule"]) {
        return msg.contains(" not found ")
            || msg.ends_with(" bound twice")
            || msg.ends_with(" invalid");
    }
    msg.ends_with("Info invalid")
        || starts(&[
            "Invalid JSON",
            "Expected JSON object",
            "Unknown export object",
            "Invalid binder info:",
            "Duplicate declaration:",
            "Unknown safety parameter:",
            "unknown quot kind:",
            "failed to convert to name idx",
            "Inductive invalid",
        ])
}

fn nanoda_verdict(run: &Record) -> Verdict {
    use Verdict::*;
    let accepted = run
        .stdout
        .lines()
        .any(|line| line.starts_with("Checked ") && line.ends_with(" declarations with no errors"));
    let error = run.stderr.strip_prefix("Error: ");
    let setup = error.is_some_and(|msg| {
        msg.starts_with("failed to open configuration file:")
            || msg.starts_with("Failed to open export file:")
            || msg.starts_with("incompatible config options:")
    });
    match run.exit_code {
        Some(0) if accepted => Accepted,
        Some(101) if run.stderr.contains("panicked at") => Panic,
        Some(1) if setup => SetupError,
        Some(1) if error.is_some() => ParseError,
        Some(2) if run.stderr.contains("not supported by this checker") => Unsupported,
        _ => Unknown,
    }
}

fn con_leche_verdict(run: &Record) -> Verdict {
    use Verdict::*;
    let verified = run.stdout.lines().any(|line| {
        line.starts_with("con-leche: accepted ") && line.ends_with(" declarations (--verified)")
    });
    let says = |text: &str| run.stdout.contains(text) || run.stderr.contains(text);
    let setup = says("usage: con-leche")
        || says("con-leche: unknown option")
        || says("con-leche: CON_LECHE_");
    let malformed = run
        .stderr
        .lines()
        .any(|line| line.starts_with("con-leche: input.ndjson:"));
    match run.exit_code {
        Some(0) if verified => Accepted,
        Some(1) if says("con-leche: invalid:") => Rejected,
        Some(2) => Unsupported,
        Some(3) if malformed => ParseError,
        Some(3) if setup => SetupError,
        _ => Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::{Verdict::*, *};

    fn exited(code: i32, stdout: &str, stderr: &str) -> Record {
        Record {
            outcome: Outcome::Exited,
            exit_code: Some(code),
            signal: None,
            seconds: 0.0,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn an_exit_status_alone_is_not_a_verdict() {
        assert_eq!(lean_verdict(&exited(0, "", "")), Unknown);
        assert_eq!(lean_verdict(&exited(1, "", "unrelated failure")), Unknown);
        assert_eq!(nanoda_verdict(&exited(0, "", "")), Unknown);
        assert_eq!(nanoda_verdict(&exited(101, "", "")), Unknown);
        assert_eq!(con_leche_verdict(&exited(1, "", "unrelated")), Unknown);
        let bad_option = "con-leche: unknown option --bad-option\n";
        assert_eq!(con_leche_verdict(&exited(3, "", bad_option)), SetupError);
        let trusted = "con-leche: accepted 1 declarations (--trusted)\n";
        assert_eq!(con_leche_verdict(&exited(0, trusted, "")), Unknown);
    }

    #[test]
    fn setup_failures_are_distinct_from_export_errors() {
        let lean = |message: &str| lean_verdict(&exited(1, "", message));
        assert_eq!(lean("uncaught exception: Expr not found 12"), ParseError);
        assert_eq!(lean("uncaught exception: permission denied"), SetupError);
        assert_eq!(lean("uncaught exception: internal error"), Unknown);
        let config = "Error: failed to open configuration file: NotFound";
        assert_eq!(nanoda_verdict(&exited(1, "", config)), SetupError);
        assert_eq!(con_leche_verdict(&exited(3, "", "internal error")), Unknown);
    }

    #[test]
    fn checker_outputs_have_distinct_verdicts() {
        let rejection = "Lean default kernel rejects the solution: while replaying declaration 'f':\n(kernel) type mismatch\n";
        assert_eq!(lean_verdict(&exited(1, rejection, "")), Rejected);
        assert_eq!(
            lean_verdict(&exited(1, "", "uncaught exception: Invalid JSON")),
            ParseError
        );
        let accepted = "Checked 3 declarations with no errors\n";
        assert_eq!(nanoda_verdict(&exited(0, accepted, "")), Accepted);
        let panic = "\nthread 'thread_0' panicked at src/tc.rs:1006:9:\nassertion failed\n";
        assert_eq!(nanoda_verdict(&exited(101, "", panic)), Panic);
        let unread = "Error: export file declares unpermitted axiom \"ax\"\n";
        assert_eq!(nanoda_verdict(&exited(1, "", unread)), ParseError);
        let duplicate = "Attempted to insert duplicate Expr; not supported by this checker\n";
        assert_eq!(nanoda_verdict(&exited(2, "", duplicate)), Unsupported);
        let verified = "con-leche: accepted 1 declarations (--verified)\n";
        assert_eq!(con_leche_verdict(&exited(0, verified, "")), Accepted);
        assert_eq!(
            con_leche_verdict(&exited(1, "", "con-leche: invalid: type mismatch")),
            Rejected
        );
        assert_eq!(con_leche_verdict(&exited(2, "", "")), Unsupported);
        let malformed = "con-leche: input.ndjson:2: expected ',' or '}' (byte 1)\n";
        assert_eq!(con_leche_verdict(&exited(3, "", malformed)), ParseError);
        let killed = Record {
            outcome: Outcome::Signal,
            ..exited(0, "", "")
        };
        assert_eq!(CheckResult::from_run(&killed, lean_verdict).verdict, Signal);
    }

    #[test]
    fn leads_are_disagreements_or_unexplained_outcomes() {
        use Comparison::*;
        let result = |verdict| CheckResult {
            verdict,
            seconds: 0.0,
        };
        let checked = |official, comparisons: &[(Comparison, Verdict)]| Checked {
            official: result(official),
            comparisons: comparisons.iter().map(|&(k, v)| (k, result(v))).collect(),
            kernel_error: None,
            coverage: None,
        };
        assert!(!checked(Accepted, &[]).lead());
        assert!(checked(Unknown, &[]).lead());
        assert!(!checked(Accepted, &[(Nanoda, SetupError)]).lead());
        assert!(!checked(SetupError, &[(Nanoda, Accepted)]).lead());
        assert!(checked(Accepted, &[(ConLeche, Rejected)]).lead());
        assert!(!checked(Rejected, &[(Nanoda, Panic), (ConLeche, Rejected)]).lead());
        assert!(checked(Rejected, &[(Nanoda, Accepted), (ConLeche, Rejected)]).lead());
        assert!(checked(Rejected, &[(Nanoda, Panic), (ConLeche, Timeout)]).lead());
    }

    #[test]
    fn only_comparisons_that_accept_an_export_check_its_mutants() {
        use Comparison::*;
        let result = |verdict| CheckResult {
            verdict,
            seconds: 0.0,
        };
        let checked = |official, comparisons: &[(Comparison, Verdict)]| Checked {
            official: result(official),
            comparisons: comparisons.iter().map(|&(k, v)| (k, result(v))).collect(),
            kernel_error: None,
            coverage: None,
        };
        let accepted_by = |official, comparisons| -> Vec<_> {
            checked(official, comparisons)
                .accepted_by()
                .into_iter()
                .collect()
        };
        let both = [(Nanoda, Accepted), (ConLeche, Accepted)];
        assert_eq!(accepted_by(Accepted, &both), [Nanoda, ConLeche]);
        let refused = [(Nanoda, ParseError), (ConLeche, Accepted)];
        assert_eq!(accepted_by(Accepted, &refused), [ConLeche]);
        assert_eq!(accepted_by(Rejected, &[(ConLeche, Unsupported)]), []);
    }
}
