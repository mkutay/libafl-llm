//! The official Lean kernel and the Nanoda and con-leche checkers.

use std::{
    collections::BTreeMap,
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

/// The three checkers, in the order of [`Checked::verdicts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checker {
    Official,
    Nanoda,
    ConLeche,
}

impl Checker {
    pub const ALL: [Self; 3] = [Self::Official, Self::Nanoda, Self::ConLeche];

    pub fn name(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::Nanoda => "nanoda",
            Self::ConLeche => "con-leche",
        }
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Self::Official => &["--from-export", INPUT],
            Self::Nanoda => &[NANODA_CONFIG_FILE],
            Self::ConLeche => &["--verified", "--jobs=1", INPUT],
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
pub(crate) struct CheckerSetup<'a> {
    #[serde(flatten)]
    binary: Binary,
    /// Source pin from the setup instructions.
    expected_revision: &'static str,
    /// The reported version, when the checker provides one.
    version: Option<&'a str>,
    args: &'static [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<&'static str, String>,
}

/// One thread, a 32 MiB stack, no permitted axioms, natural and string
/// extensions, and no output but the success line that marks acceptance.
const NANODA_CONFIG: &str = r#"{"export_file_path":"input.ndjson","num_threads":1,"stack_size_bytes":33554432,"permitted_axioms":[],"unpermitted_axiom_hard_error":true,"nat_extension":true,"string_extension":true,"print_success_message":true,"print_axioms":false}"#;

/// One checker's judgement of an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Accepted,
    /// A typed rejection.
    Rejected,
    /// A Nanoda panic, its usual way of refusing an ill-typed term.
    Panic,
    ParseError,
    Unsupported,
    Signal,
    Timeout,
    /// An exit status or output that none of the above explains.
    Unknown,
}

/// The three verdicts on one export.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checked {
    pub verdicts: [Verdict; 3],
    /// The official kernel's `(kernel) …` error line when it rejects the export.
    pub kernel_error: Option<String>,
    pub seconds: [f64; 3],
    /// The official kernel's coverage; absent when a stopped run left no profile.
    pub coverage: Option<Coverage>,
}

impl Checked {
    pub fn accepted(&self) -> bool {
        self.verdicts.iter().all(|v| *v == Verdict::Accepted)
    }

    /// A disagreement on acceptance or an outcome that needs a closer look.
    /// A panic alone is Nanoda refusing, not a lead.
    pub fn lead(&self) -> bool {
        let accepted = self
            .verdicts
            .iter()
            .filter(|v| **v == Verdict::Accepted)
            .count();
        (1..3).contains(&accepted)
            || self
                .verdicts
                .iter()
                .any(|v| matches!(v, Verdict::Signal | Verdict::Timeout | Verdict::Unknown))
    }
}

pub struct Checkers {
    programs: [PathBuf; 3],
    lean_version: String,
    timeout: Duration,
    pub profiler: Profiler,
}

impl Checkers {
    /// Finds `leanchecker` and the kernel library beside `lean`, checks the
    /// Lean revision and Nanoda version, and selects the LLVM coverage tools.
    pub fn new(
        lean: &Path,
        nanoda: &Path,
        con_leche: &Path,
        llvm: &Path,
        timeout: Duration,
    ) -> Result<Self> {
        let lean = canonical(lean)?;
        let bin = lean.parent().ok_or("lean has no parent directory")?;
        let programs = [
            canonical(&bin.join("leanchecker"))?,
            canonical(nanoda)?,
            canonical(con_leche)?,
        ];
        let library = bin.join(format!("../lib/lean/libleanshared{DLL_SUFFIX}"));
        let scratch = tempfile::tempdir()?;
        let version = process::run(&lean, &["--version"], OFFICIAL_ENV, scratch.path(), timeout)?;
        if version.exit_code != Some(0) || !version.stdout.contains(LEAN_REVISION) {
            let lean = lean.display();
            return Err(format!("{lean} is not at revision {LEAN_REVISION}").into());
        }
        let nanoda = &programs[1];
        let help = process::run(nanoda, &["--help"], &[], scratch.path(), timeout)
            .map_err(|error| format!("{} --help: {error}", nanoda.display()))?;
        let banner = help.stdout.lines().next().unwrap_or_default();
        if help.exit_code != Some(0) || banner.strip_prefix("nanoda_bin ") != Some(NANODA_VERSION) {
            return Err(format!(
                "{} --help must report nanoda_bin {NANODA_VERSION}. Got {banner:?} ({:?}, exit code {:?}). \
                 Install revision {NANODA_REVISION} with Cargo as shown in the README.",
                nanoda.display(),
                help.outcome,
                help.exit_code
            )
            .into());
        }
        let profiler = Profiler::new(llvm, &library)?;
        Ok(Self {
            programs,
            lean_version: version.stdout.trim().to_owned(),
            timeout,
            profiler,
        })
    }

    /// Each checker binary by checker name.
    pub fn binaries(&self) -> Result<BTreeMap<&'static str, Binary>> {
        Ok(self
            .describe()?
            .into_iter()
            .map(|(name, setup)| (name, setup.binary))
            .collect())
    }

    pub(crate) fn describe(&self) -> Result<BTreeMap<&'static str, CheckerSetup<'_>>> {
        Checker::ALL
            .into_iter()
            .zip(&self.programs)
            .map(|(checker, path)| {
                let (version, expected_revision, env) = match checker {
                    Checker::Official => (
                        Some(self.lean_version.as_str()),
                        LEAN_REVISION,
                        OFFICIAL_ENV
                            .iter()
                            .map(|&(name, value)| (name, value.to_owned()))
                            .collect(),
                    ),
                    Checker::Nanoda => (Some(NANODA_VERSION), NANODA_REVISION, BTreeMap::new()),
                    Checker::ConLeche => (
                        None,
                        CON_LECHE_REVISION,
                        CON_LECHE_ENV
                            .iter()
                            .filter_map(|&name| {
                                env::var_os(name)
                                    .map(|value| (name, value.to_string_lossy().into_owned()))
                            })
                            .collect(),
                    ),
                };
                let config = match checker {
                    Checker::Nanoda => Some(serde_json::from_str(NANODA_CONFIG)?),
                    _ => None,
                };
                Ok((
                    checker.name(),
                    CheckerSetup {
                        binary: Binary::of(path)?,
                        expected_revision,
                        version,
                        args: checker.args(),
                        config,
                        env,
                    },
                ))
            })
            .collect()
    }

    /// Checks `export` with all three checkers, using `dir` as their working directory.
    pub fn check(&self, export: &[u8], dir: &Path) -> Result<Checked> {
        fs::write(dir.join(INPUT), export)?;
        fs::write(dir.join(NANODA_CONFIG_FILE), NANODA_CONFIG)?;
        self.profiler.clear(dir)?;
        let official = process::run(
            &self.programs[0],
            Checker::Official.args(),
            OFFICIAL_ENV,
            dir,
            self.timeout,
        )?;
        let coverage = self
            .profiler
            .read(dir, official.outcome == Outcome::Exited)?;
        let runs = [
            official,
            process::run(
                &self.programs[1],
                Checker::Nanoda.args(),
                &[],
                dir,
                self.timeout,
            )?,
            process::run(
                &self.programs[2],
                Checker::ConLeche.args(),
                &[],
                dir,
                self.timeout,
            )?,
        ];
        let verdicts = [0, 1, 2].map(|i| verdict(Checker::ALL[i], &runs[i]));
        let stdout = &runs[0].stdout;
        let kernel_error = (verdicts[0] == Verdict::Rejected).then(|| {
            stdout
                .lines()
                .find(|line| line.starts_with("(kernel)"))
                .or_else(|| stdout.lines().next())
                .unwrap_or_default()
                .to_owned()
        });
        Ok(Checked {
            verdicts,
            kernel_error,
            seconds: runs.map(|run| run.seconds),
            coverage,
        })
    }
}

/// Reads a verdict from a checker's exit status and output.
pub(crate) fn verdict(checker: Checker, run: &Record) -> Verdict {
    use {Checker::*, Verdict::*};
    match run.outcome {
        Outcome::Timeout => return Timeout,
        Outcome::Signal => return Signal,
        Outcome::Exited => {}
    }
    let says = |text: &str| run.stdout.contains(text) || run.stderr.contains(text);
    let checked_all = || {
        run.stdout.lines().any(|line| {
            line.starts_with("Checked ") && line.ends_with(" declarations with no errors")
        })
    };
    let verified = || {
        run.stdout.lines().any(|line| {
            line.starts_with("con-leche: accepted ") && line.ends_with(" declarations (--verified)")
        })
    };
    match (checker, run.exit_code) {
        (Official, Some(0)) if says("Lean default kernel accepts the solution") => Accepted,
        (Official, Some(1))
            if says("Lean default kernel rejects the solution:")
                || says("Quotient post-check rejects the solution:") =>
        {
            Rejected
        }
        (Official, Some(1)) => ParseError,
        (Nanoda, Some(0)) if checked_all() => Accepted,
        (Nanoda, Some(101)) if run.stderr.contains("panicked at") => Panic,
        (Nanoda, Some(1)) if run.stderr.starts_with("Error: ") => ParseError,
        (Nanoda, Some(2)) if run.stderr.contains("not supported by this checker") => Unsupported,
        (ConLeche, Some(0)) if verified() => Accepted,
        (ConLeche, Some(1)) if says("con-leche: invalid:") => Rejected,
        (ConLeche, Some(2)) => Unsupported,
        // con-leche also exits 3 on usage errors and internal failures.
        (ConLeche, Some(3))
            if run
                .stderr
                .lines()
                .any(|line| line.starts_with("con-leche: input.ndjson:")) =>
        {
            ParseError
        }
        _ => Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::{Checker::*, Verdict::*, *};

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
        assert_eq!(verdict(Official, &exited(0, "", "")), Unknown);
        assert_eq!(verdict(Nanoda, &exited(0, "", "")), Unknown);
        assert_eq!(verdict(Nanoda, &exited(101, "", "")), Unknown);
        assert_eq!(verdict(ConLeche, &exited(1, "", "unrelated")), Unknown);
        let bad_option = "con-leche: unknown option --bad-option\n";
        assert_eq!(verdict(ConLeche, &exited(3, "", bad_option)), Unknown);
        let trusted = "con-leche: accepted 1 declarations (--trusted)\n";
        assert_eq!(verdict(ConLeche, &exited(0, trusted, "")), Unknown);
    }

    #[test]
    fn checker_outputs_have_distinct_verdicts() {
        let rejection = "Lean default kernel rejects the solution: while replaying declaration 'f':\n(kernel) type mismatch\n";
        assert_eq!(verdict(Official, &exited(1, rejection, "")), Rejected);
        assert_eq!(
            verdict(Official, &exited(1, "", "uncaught exception: Invalid JSON")),
            ParseError
        );
        let accepted = "Checked 3 declarations with no errors\n";
        assert_eq!(verdict(Nanoda, &exited(0, accepted, "")), Accepted);
        let panic = "\nthread 'thread_0' panicked at src/tc.rs:1006:9:\nassertion failed\n";
        assert_eq!(verdict(Nanoda, &exited(101, "", panic)), Panic);
        let unread = "Error: export file declares unpermitted axiom \"ax\"\n";
        assert_eq!(verdict(Nanoda, &exited(1, "", unread)), ParseError);
        let duplicate = "Attempted to insert duplicate Expr; not supported by this checker\n";
        assert_eq!(verdict(Nanoda, &exited(2, "", duplicate)), Unsupported);
        let verified = "con-leche: accepted 1 declarations (--verified)\n";
        assert_eq!(verdict(ConLeche, &exited(0, verified, "")), Accepted);
        assert_eq!(
            verdict(
                ConLeche,
                &exited(1, "", "con-leche: invalid: type mismatch")
            ),
            Rejected
        );
        assert_eq!(verdict(ConLeche, &exited(2, "", "")), Unsupported);
        let malformed = "con-leche: input.ndjson:2: expected ',' or '}' (byte 1)\n";
        assert_eq!(verdict(ConLeche, &exited(3, "", malformed)), ParseError);
        let killed = Record {
            outcome: Outcome::Signal,
            ..exited(0, "", "")
        };
        assert_eq!(verdict(Official, &killed), Signal);
    }

    #[test]
    fn leads_are_disagreements_or_unexplained_outcomes() {
        let checked = |verdicts| Checked {
            verdicts,
            kernel_error: None,
            seconds: [0.0; 3],
            coverage: None,
        };
        assert!(checked([Accepted; 3]).accepted());
        assert!(!checked([Accepted; 3]).lead());
        assert!(!checked([Rejected, Panic, Rejected]).lead());
        assert!(checked([Rejected, Accepted, Rejected]).lead());
        assert!(checked([Rejected, Panic, Timeout]).lead());
    }
}
