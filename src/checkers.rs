//! The official kernel with coverage, and the checkers it is compared with.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    Result,
    coverage::{self, Coverage, Profiler},
    process::{self, Outcome, Record},
    toolchain::{Binary, Crate, Release, Toolchains},
};
use Verdict::*;

/// One checker: a program, how to run it on an export and how to read its
/// answer.
struct Checker {
    name: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    /// The environment it runs with, which is otherwise empty.
    env: &'static [(&'static str, &'static str)],
    rules: &'static [Rule],
}

/// An exit code, the start of a line printed with it, and what the two mean
/// together. Neither is enough alone: every checker exits with 1 both for an
/// ill-typed export and for a malformed one.
type Rule = (i32, &'static str, Verdict);

/// The file that every checker reads, in its working directory.
const INPUT: &str = "input.ndjson";

/// The pinned Lean's kernel, built with coverage.
const OFFICIAL: Checker = Checker {
    name: "official",
    program: "leanchecker",
    args: LEANCHECKER_ARGS,
    env: &[],
    rules: LEANCHECKER,
};

/// The other checkers that come with the pinned Lean.
const BUNDLED: [Checker; 3] = [
    // An independent checker with a soundness theorem.
    Checker {
        name: "con-leche",
        program: "con-leche",
        args: CON_ARGS,
        env: &[],
        rules: CON_LECHE,
    },
    // con-leche in Rust.
    Checker {
        name: "con-ron",
        program: "con-ron",
        args: CON_ARGS,
        env: &[],
        rules: CON_RON,
    },
    // The official kernel with an allocator that stops on memory errors.
    Checker {
        name: "paranoid",
        program: "leanchecker-paranoid",
        args: LEANCHECKER_ARGS,
        env: &[],
        rules: LEANCHECKER,
    },
];

/// The pinned Lean's kernel with its assertions on, which stops at a broken
/// invariant that the official build passes over.
const ASSERTIONS: Checker = Checker {
    name: "assertions",
    program: "leanchecker-assert",
    ..OFFICIAL
};

/// The pinned Lean's kernel with sanitizers, which stops at undefined behaviour
/// or a memory error in its C++ code.
const SANITIZERS: Checker = Checker {
    name: "sanitizers",
    program: "leanchecker-sanitize",
    // A report aborts the run, so the harness sees a signal. Leak checks are
    // off because Lean's runtime does not free everything at exit, and ASan's
    // alternate signal stack clashes with the one that Lean's runtime installs.
    env: &[
        (
            "ASAN_OPTIONS",
            "abort_on_error=1:detect_leaks=0:use_sigaltstack=0",
        ),
        ("UBSAN_OPTIONS", "abort_on_error=1:print_stacktrace=1"),
    ],
    ..OFFICIAL
};

/// An independent checker in Rust that accepts every axiom, built by
/// `scripts/build_kernel.py`.
const SOKONANODA: Checker = Checker {
    name: "sokonanoda",
    program: "sokonanoda",
    args: &[
        "--nat-extension",
        "--string-extension",
        "--axiom-allow-all",
        "--threads=1",
        INPUT,
    ],
    env: &[],
    rules: &[
        (0, "checked ", Accepted),
        (1, "rejected: ", Rejected),
        (1, "Failed to open export file: ", SetupError),
        (1, "Failed to map export file: ", SetupError),
        // It prints this hint after any other error reading the export,
        // such as `EOF while parsing an object at line 2 column 0`.
        (1, "run with `--help` for command-line options", ParseError),
        (2, "declined: ", Unsupported),
        (2, "error: ", SetupError),
    ],
};

/// The official kernel of the latest Lean release.
const RELEASE: Checker = Checker {
    name: "release",
    ..OFFICIAL
};

const LEANCHECKER_ARGS: &[&str] = &["--from-export", INPUT];
const LEANCHECKER: &[Rule] = &[
    (0, "Lean default kernel accepts the solution", Accepted),
    (1, "Lean default kernel rejects the solution: ", Rejected),
    (1, "uncaught exception: line ", ParseError),
    (1, "uncaught exception: no such file", SetupError),
    (1, "uncaught exception: permission denied", SetupError),
];

const CON_ARGS: &[&str] = &["--verified", "--jobs=1", INPUT];
const CON_LECHE: &[Rule] = &[
    (0, "con-leche: accepted ", Accepted),
    (1, "con-leche: invalid: input.ndjson:", ParseError),
    (1, "con-leche: invalid: ", Rejected),
    (2, "con-leche: not implemented yet: ", Unsupported),
    (3, "con-leche: internal error: no such file", SetupError),
    (3, "con-leche: internal error: permission", SetupError),
    (3, "con-leche: unknown option ", SetupError),
];
const CON_RON: &[Rule] = &[
    (0, "con-ron: accepted ", Accepted),
    (1, "con-ron: invalid: input.ndjson:", ParseError),
    (1, "con-ron: rejected: ", Rejected),
    (2, "con-ron: declined: ", Unsupported),
    (3, "con-ron: input.ndjson: ", SetupError),
    (3, "con-ron: unknown option ", SetupError),
];

/// How a panic in Lean, in its runtime and in Rust starts, and a failed
/// assertion in Lean's C++. Lean's `panic!` prints and carries on, so a checker
/// can still give an answer after one; a failed assertion aborts.
const PANICS: [&str; 4] = [
    "PANIC at ",
    "INTERNAL PANIC: ",
    "thread '",
    "LEAN ASSERTION VIOLATION",
];

/// One checker's judgement of an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Accepted,
    /// A typed rejection.
    Rejected,
    /// A failed assertion inside the checker, whatever its answer was.
    Panic,
    ParseError,
    SetupError,
    Unsupported,
    Signal,
    Timeout,
    /// An exit status or output that none of the above explains.
    Unknown,
}

/// What a run means: a timeout, a panic however else the run ended, a signal,
/// or the verdict of the first rule that the finished run matches.
fn interpret(run: &Record, rules: &[Rule]) -> Verdict {
    let says = |start: &str| {
        let mut lines = run.stdout.lines().chain(run.stderr.lines());
        lines.any(|line| line.starts_with(start))
    };
    match run.outcome {
        Outcome::Timeout => Timeout,
        _ if PANICS.into_iter().any(says) => Panic,
        Outcome::Signal => Signal,
        Outcome::Exited => rules
            .iter()
            .find(|(code, start, _)| run.exit_code == Some(*code) && says(start))
            .map_or(Unknown, |&(_, _, verdict)| verdict),
    }
}

/// A single checker's result for an export.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct CheckResult {
    pub verdict: Verdict,
    pub seconds: f64,
}

/// A checker's result with its standard output and standard error.
#[derive(Serialize)]
pub struct CheckOutput {
    #[serde(flatten)]
    pub result: CheckResult,
    pub output: String,
}

impl CheckOutput {
    fn new((result, run): (CheckResult, Record)) -> Self {
        Self {
            result,
            output: format!("{}\n{}", run.stdout, run.stderr),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checked {
    pub official: CheckResult,
    pub comparisons: BTreeMap<String, CheckResult>,
    /// The official kernel's error line when it rejects the export.
    pub kernel_error: Option<String>,
    /// Absent on setup failure or when a stopped official run left no profile.
    pub coverage: Option<Coverage>,
}

impl Checked {
    /// The complete profile of an official acceptance.
    pub(crate) fn accepted_profile(&self) -> Option<&[u32]> {
        self.coverage
            .as_ref()
            .filter(|p| self.official.verdict == Accepted && p.complete)
            .map(|p| p.regions.as_slice())
    }

    pub fn results(&self) -> impl Iterator<Item = (&str, &CheckResult)> {
        let comparisons = self.comparisons.iter();
        std::iter::once((OFFICIAL.name, &self.official))
            .chain(comparisons.map(|(name, result)| (name.as_str(), result)))
    }

    pub fn verdicts(&self) -> impl Iterator<Item = (&str, Verdict)> {
        self.results().map(|(name, result)| (name, result.verdict))
    }

    /// The comparison checkers that accepted the export.
    pub fn accepted_by(&self) -> BTreeSet<String> {
        self.comparisons
            .iter()
            .filter(|(_, result)| result.verdict == Accepted)
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// An acceptance disagreement, or an outcome that no checker should have. A
    /// checker that cannot run or declines the export takes no side.
    pub fn lead(&self) -> bool {
        let official = self.official.verdict;
        self.verdicts().any(|(_, verdict)| match verdict {
            Panic | Signal | Timeout | Unknown => true,
            SetupError | Unsupported => false,
            _ => official != SetupError && (verdict == Accepted) != (official == Accepted),
        })
    }
}

/// Where a checker comes from, as a run records it.
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
enum Origin {
    /// A Lean toolchain, or a kernel built from its commit.
    Lean(Release),
    Crate(Crate),
}

/// A checker as a run records it and starts it.
#[derive(Serialize)]
struct Program {
    #[serde(flatten)]
    binary: Binary,
    #[serde(flatten)]
    origin: Origin,
    args: &'static [&'static str],
    env: BTreeMap<&'static str, &'static str>,
    #[serde(skip)]
    rules: &'static [Rule],
}

impl Program {
    fn new(checker: &Checker, path: &Path, origin: Origin) -> Result<Self> {
        Ok(Self {
            binary: Binary::of(path)?,
            origin,
            args: checker.args,
            env: checker.env.iter().copied().collect(),
            rules: checker.rules,
        })
    }

    fn check(&self, export: &[u8], dir: &Path, timeout: Duration) -> Result<(CheckResult, Record)> {
        fs::write(dir.join(INPUT), export)?;
        let env: Vec<_> = self
            .env
            .iter()
            .map(|(&name, &value)| (name, value))
            .collect();
        let run = process::run(&self.binary.path, self.args, &env, dir, timeout)?;
        let verdict = interpret(&run, self.rules);
        let seconds = run.seconds;
        Ok((CheckResult { verdict, seconds }, run))
    }
}

/// The recorded setup is the one used to launch each checker.
#[derive(Serialize)]
pub struct Checkers {
    official: Program,
    #[serde(flatten)]
    comparisons: BTreeMap<String, Program>,
    #[serde(skip)]
    timeout: Duration,
    #[serde(skip)]
    pub profiler: Profiler,
}

impl Checkers {
    pub fn new(toolchains: &Toolchains, timeout: Duration) -> Result<Self> {
        let Toolchains {
            lean,
            release,
            kernel,
        } = toolchains;
        let pinned = Origin::Lean(lean.clone());
        let mut official =
            Program::new(&OFFICIAL, &kernel.program(OFFICIAL.program), pinned.clone())?;
        official.env.insert("LLVM_PROFILE_FILE", coverage::PROFILE);
        let mut comparisons = BTreeMap::new();
        let bundled = BUNDLED.iter().map(|checker| (checker, lean));
        let latest = release.iter().map(|release| (&RELEASE, release));
        let supplied = bundled.chain(latest).map(|(checker, from)| {
            (
                checker,
                from.program(checker.program),
                Origin::Lean(from.clone()),
            )
        });
        let built = [&ASSERTIONS, &SANITIZERS]
            .map(|checker| (checker, kernel.program(checker.program), pinned.clone()));
        let origin = Origin::Crate(kernel.sokonanoda.clone());
        let sokonanoda = (&SOKONANODA, kernel.program(SOKONANODA.program), origin);
        for (checker, path, origin) in supplied.chain(built).chain([sokonanoda]) {
            let program = Program::new(checker, &path, origin)?;
            comparisons.insert(checker.name.to_owned(), program);
        }
        Ok(Self {
            official,
            comparisons,
            timeout,
            profiler: Profiler::new(kernel)?,
        })
    }

    /// The checkers of this run, the official one first.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(OFFICIAL.name).chain(self.comparisons.keys().map(String::as_str))
    }

    /// The comparison checkers of this run.
    pub fn comparisons(&self) -> BTreeSet<String> {
        self.comparisons.keys().cloned().collect()
    }

    fn check_official(&self, export: &[u8], dir: &Path) -> Result<(CheckResult, Record)> {
        self.profiler.clear(dir)?;
        self.official.check(export, dir, self.timeout)
    }

    /// Run every selected checker, keeping its output instead of coverage.
    pub fn check_with_output(
        &self,
        export: &[u8],
        dir: &Path,
        selected: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, CheckOutput>> {
        let mut results = BTreeMap::new();
        if selected.contains(OFFICIAL.name) {
            let run = self.check_official(export, dir)?;
            results.insert(OFFICIAL.name.to_owned(), CheckOutput::new(run));
        }
        for (name, program) in &self.comparisons {
            if selected.contains(name) {
                let run = program.check(export, dir, self.timeout)?;
                results.insert(name.clone(), CheckOutput::new(run));
            }
        }
        Ok(results)
    }

    /// Read the official profile before running the comparison checkers among
    /// `selected`, stopping at the first setup error and returning the results
    /// collected so far.
    pub fn check(&self, export: &[u8], dir: &Path, selected: &BTreeSet<String>) -> Result<Checked> {
        let (official, run) = self.check_official(export, dir)?;
        let mut checked = Checked {
            official,
            comparisons: BTreeMap::new(),
            kernel_error: (official.verdict == Rejected).then(|| kernel_error(&run)),
            coverage: None,
        };
        if official.verdict == SetupError {
            return Ok(checked);
        }
        checked.coverage = self.profiler.read(dir, run.outcome == Outcome::Exited)?;
        checked.comparisons = self.compare(export, dir, selected)?;
        Ok(checked)
    }

    /// Runs the selected comparison checkers until the first setup error.
    pub fn compare(
        &self,
        export: &[u8],
        dir: &Path,
        selected: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, CheckResult>> {
        let mut comparisons = BTreeMap::new();
        for (name, program) in &self.comparisons {
            if !selected.contains(name) {
                continue;
            }
            let (result, _) = program.check(export, dir, self.timeout)?;
            comparisons.insert(name.clone(), result);
            if result.verdict == SetupError {
                break;
            }
        }
        Ok(comparisons)
    }
}

/// The kernel's own line in a rejection, or the first line if the export was
/// refused before the kernel saw it.
fn kernel_error(run: &Record) -> String {
    let mut lines = run.stdout.lines();
    let first = lines.next().unwrap_or_default();
    lines
        .find(|line| line.starts_with("(kernel)"))
        .unwrap_or(first)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(rules: &[Rule], code: i32, output: &str) -> Verdict {
        let run = Record {
            outcome: Outcome::Exited,
            exit_code: Some(code),
            signal: None,
            seconds: 0.0,
            stdout: String::new(),
            stderr: output.into(),
        };
        interpret(&run, rules)
    }

    /// What the checkers print.
    #[test]
    fn each_answer_has_its_verdict() {
        let lean = |code, output| read(LEANCHECKER, code, output);
        let accepted = "Lean default kernel accepts the solution\n";
        assert_eq!(lean(0, accepted), Accepted);
        let rejected = "Lean default kernel rejects the solution: while replaying declaration 'f':\n(kernel) type mismatch\n";
        assert_eq!(lean(1, rejected), Rejected);
        let malformed = "uncaught exception: line 2: expected ',' or '}' (byte 1)\n";
        assert_eq!(lean(1, malformed), ParseError);
        let unread =
            "uncaught exception: permission denied (error code: 13)\n  file: input.ndjson\n";
        assert_eq!(lean(1, unread), SetupError);

        // con-leche prints statistics before its answer.
        let con_leche = |code, output: &str| {
            let output = format!("con-leche: stats: phases: parse 0.0s\ncon-leche: {output}\n");
            read(CON_LECHE, code, &output)
        };
        let accepted = "accepted 3 declarations (--verified)";
        assert_eq!(con_leche(0, accepted), Accepted);
        assert_eq!(con_leche(1, "invalid: type mismatch"), Rejected);
        assert_eq!(
            con_leche(1, "invalid: input.ndjson:2: expected ','"),
            ParseError
        );
        assert_eq!(con_leche(2, "not implemented yet: an axiom"), Unsupported);
        let missing = "internal error: no such file or directory (error code: 2)";
        assert_eq!(con_leche(3, missing), SetupError);
        assert_eq!(con_leche(3, "unknown option \"--fast\""), SetupError);

        let con_ron = |code, output| read(CON_RON, code, &format!("con-ron: {output}\n"));
        assert_eq!(con_ron(0, accepted), Accepted);
        assert_eq!(con_ron(1, "rejected: type mismatch"), Rejected);
        assert_eq!(
            con_ron(1, "invalid: input.ndjson:2: expected ','"),
            ParseError
        );
        assert_eq!(con_ron(2, "declined: non-standard axiom"), Unsupported);
        assert_eq!(
            con_ron(3, "input.ndjson: No such file or directory"),
            SetupError
        );

        let sokonanoda = |code, output: &str| read(SOKONANODA.rules, code, output);
        assert_eq!(
            sokonanoda(0, "checked 3 declarations in 0.004s\n"),
            Accepted
        );
        assert_eq!(sokonanoda(1, "rejected: type mismatch\n"), Rejected);
        let hint = "run with `--help` for command-line options";
        let malformed = format!("EOF while parsing an object at line 2 column 0\n\n{hint}\n");
        assert_eq!(sokonanoda(1, &malformed), ParseError);
        let missing = r#"Failed to open export file: Os { code: 2, kind: NotFound, message: "No such file or directory" }"#;
        assert_eq!(sokonanoda(1, &format!("{missing}\n\n{hint}\n")), SetupError);
        let unmapped = format!("Failed to map export file: Invalid argument\n\n{hint}\n");
        assert_eq!(sokonanoda(1, &unmapped), SetupError);
        assert_eq!(sokonanoda(2, "declined: an axiom\n"), Unsupported);
        let unknown = "error: unexpected argument '--fast' found\n";
        assert_eq!(sokonanoda(2, unknown), SetupError);
    }

    #[test]
    fn neither_an_exit_code_nor_a_line_is_an_answer_alone() {
        for rules in [LEANCHECKER, CON_LECHE, CON_RON, SOKONANODA.rules] {
            for code in 0..=3 {
                assert_eq!(read(rules, code, "unrelated failure\n"), Unknown);
            }
        }
        let accepted = "Lean default kernel accepts the solution\n";
        assert_eq!(read(LEANCHECKER, 1, accepted), Unknown);
        let internal = "con-leche: internal error: unreachable\n";
        assert_eq!(read(CON_LECHE, 3, internal), Unknown);
    }

    #[test]
    fn a_panic_outranks_the_answer_that_follows_it() {
        for panic in [
            "PANIC at Lean.Expr.bindingBody! Lean.Expr:9:2: binding expected",
            "INTERNAL PANIC: out of memory",
            "\nthread 'check-0' (7) panicked at src/lib.rs:1:2:",
            "LEAN ASSERTION VIOLATION\nFile: src/kernel/type_checker.cpp\nLine: 270",
        ] {
            let output = format!("{panic}\nLean default kernel accepts the solution\n");
            assert_eq!(read(LEANCHECKER, 0, &output), Panic);
        }
    }

    #[test]
    fn sokonanoda_reports_an_internal_error_with_a_rust_panic() {
        let output = "internal error: \nthread 'main' panicked at src/checker/tc.rs:1:2:\nboom\n";
        assert_eq!(read(SOKONANODA.rules, 3, output), Panic);
    }

    #[test]
    fn a_failed_assertion_is_a_panic_although_it_aborts() {
        let stopped = |outcome, stderr: &str| {
            let run = Record {
                outcome,
                exit_code: None,
                signal: Some(6),
                seconds: 0.0,
                stdout: String::new(),
                stderr: stderr.into(),
            };
            interpret(&run, LEANCHECKER)
        };
        let assertion = "LEAN ASSERTION VIOLATION\nFile: src/kernel/type_checker.cpp\nLine: 270\ni < args.size()\n";
        assert_eq!(stopped(Outcome::Signal, assertion), Panic);
        assert_eq!(stopped(Outcome::Signal, ""), Signal);
        assert_eq!(stopped(Outcome::Timeout, assertion), Timeout);
    }

    fn checked(official: Verdict, comparisons: &[(&str, Verdict)]) -> Checked {
        let result = |verdict| CheckResult {
            verdict,
            seconds: 0.0,
        };
        Checked {
            official: result(official),
            comparisons: comparisons
                .iter()
                .map(|&(name, verdict)| (name.to_owned(), result(verdict)))
                .collect(),
            kernel_error: None,
            coverage: None,
        }
    }

    #[test]
    fn leads_are_disagreements_or_unexplained_outcomes() {
        for (official, comparison, lead) in [
            (Accepted, Accepted, false),
            (Accepted, Rejected, true),
            (Accepted, ParseError, true),
            (Accepted, SetupError, false),
            (Accepted, Unsupported, false),
            (Accepted, Panic, true),
            (Rejected, Rejected, false),
            (Rejected, ParseError, false),
            (Rejected, Unsupported, false),
            (Rejected, Accepted, true),
            (Rejected, Panic, true),
            (Rejected, Timeout, true),
            (SetupError, Accepted, false),
        ] {
            let checked = checked(official, &[("release", comparison)]);
            assert_eq!(checked.lead(), lead, "{official:?} {comparison:?}");
        }
        assert!(checked(Unknown, &[]).lead());
    }

    #[test]
    fn accepted_by_lists_only_acceptances() {
        let accepted_by =
            |comparisons| Vec::from_iter(checked(Accepted, comparisons).accepted_by());
        let both = [("con-leche", Accepted), ("con-ron", Accepted)];
        assert_eq!(accepted_by(&both), ["con-leche", "con-ron"]);
        let refused = [("con-leche", Unsupported), ("con-ron", Accepted)];
        assert_eq!(accepted_by(&refused), ["con-ron"]);
        assert!(accepted_by(&[("con-leche", Rejected)]).is_empty());
    }
}
