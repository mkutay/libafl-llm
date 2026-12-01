//! A bounded, standalone Lean runner using LibAFL's command executor and observers.
//! Bounded experiment orchestration calls this backend directly.

#![cfg(unix)]

pub mod arena;
pub mod campaign;
pub mod elaborator_observability;
pub mod experiment;
pub mod feedback_analysis;
pub mod fixed_sites;
pub mod kernel_pilot;
pub mod kernel_study;
pub mod synthesis_trace;

mod artifacts;

use std::{
    cell::Cell,
    error::Error as StdError,
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::Duration,
};

use libafl::{
    Error,
    executors::{Executor, ExitKind, HasObservers, HasTimeout, command::CommandConfigurator},
    inputs::{BytesInput, BytesInputConverter},
    observers::{ObserversTuple, StdErrObserver, StdOutObserver, TimeObserver},
    state::{HasExecutions, NopState},
};
use libafl_bolts::{ownedref::OwnedSlice, tuples::tuple_list};
use serde::{Deserialize, Serialize};

use artifacts::sha256;

pub type Result<T> = std::result::Result<T, Box<dyn StdError>>;

#[derive(Debug)]
struct LeanCommand {
    program: PathBuf,
    arguments: Vec<&'static str>,
    directory: PathBuf,
    stdin: Option<File>,
    stdout: File,
    stderr: File,
    timeout: Duration,
    status: Cell<Option<ExitStatus>>,
}

impl HasTimeout for LeanCommand {
    fn timeout(&self) -> Duration {
        self.timeout
    }
}

impl CommandConfigurator<Child> for LeanCommand {
    fn spawn_child(&mut self, bytes: OwnedSlice<'_, u8>) -> std::result::Result<Child, Error> {
        self.status.set(None);
        fs::write(self.directory.join("Probe.lean"), &*bytes)?;
        self.stdout.set_len(0)?;
        self.stdout.seek(SeekFrom::Start(0))?;
        self.stderr.set_len(0)?;
        self.stderr.seek(SeekFrom::Start(0))?;
        let stdin = match &self.stdin {
            Some(file) => Stdio::from(file.try_clone()?),
            None => Stdio::null(),
        };
        Ok(Command::new(&self.program)
            .args(&self.arguments)
            .arg("Probe.lean")
            .current_dir(&self.directory)
            .stdin(stdin)
            .stdout(self.stdout.try_clone()?)
            .stderr(self.stderr.try_clone()?)
            .spawn()?)
    }

    fn exit_kind_from_status(&self, status: &ExitStatus) -> ExitKind {
        self.status.set(Some(*status));
        // A normal diagnostic exit is a completed execution, not a crash.
        // A signal is a crash candidate; SIGKILL alone does not establish OOM.
        if status.signal().is_some() {
            ExitKind::Crash
        } else {
            ExitKind::Ok
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    ExitZero,
    DiagnosticRejection,
    AbnormalExit,
    Signal,
    Timeout,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Observations {
    /// Only the explicit markers used by the regression pilot, not coverage.
    pub checker_return_markers: usize,
    pub panic_output: bool,
    pub mentions_sorry_ax: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Execution {
    pub schema_version: u32,
    pub runner_version: String,
    pub libafl_version: String,
    pub lean_executable: PathBuf,
    pub source_sha256: String,
    pub source_bytes: usize,
    pub timeout_ms: u128,
    pub outcome: Outcome,
    pub libafl_exit_kind: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub elapsed_seconds: f64,
    pub executions: u64,
    pub stdout: String,
    pub stderr: String,
    pub observations: Observations,
}

/// Run one complete source file. The input is copied into an isolated temporary
/// directory as Probe.lean. Imports must resolve through Lean's installed modules
/// or the caller's LEAN_PATH. The timeout currently bounds the direct child.
pub fn execute_lean(program: &Path, source: &[u8], timeout: Duration) -> Result<Execution> {
    execute_lean_with_state(program, source, timeout, &mut NopState::<BytesInput>::new())
}

pub(crate) fn execute_lean_with_state<S: HasExecutions>(
    program: &Path,
    source: &[u8],
    timeout: Duration,
    state: &mut S,
) -> Result<Execution> {
    execute_lean_with_args(program, source, timeout, state, &[])
}

pub(crate) fn execute_lean_with_args<S: HasExecutions>(
    program: &Path,
    source: &[u8],
    timeout: Duration,
    state: &mut S,
    arguments: &[&'static str],
) -> Result<Execution> {
    execute(program, source, timeout, state, arguments, None)
}

pub(crate) fn execute_lean_with_stdin(
    program: &Path,
    source: &[u8],
    timeout: Duration,
    arguments: &[&'static str],
    input: &[u8],
) -> Result<Execution> {
    let mut stdin = tempfile::tempfile()?;
    stdin.write_all(input)?;
    stdin.rewind()?;
    execute(
        program,
        source,
        timeout,
        &mut NopState::<BytesInput>::new(),
        arguments,
        Some(stdin),
    )
}

fn execute<S: HasExecutions>(
    program: &Path,
    source: &[u8],
    timeout: Duration,
    state: &mut S,
    arguments: &[&'static str],
    stdin: Option<File>,
) -> Result<Execution> {
    if timeout.is_zero() {
        return Err("timeout must be positive".into());
    }
    // Canonicalize before changing the child's working directory.
    let program = fs::canonicalize(program)?;
    let directory = tempfile::tempdir()?;
    let stdout_file = tempfile::tempfile()?;
    let stderr_file = tempfile::tempfile()?;
    let stdout = StdOutObserver::new_file("stdout".into(), stdout_file.try_clone()?);
    let stderr = StdErrObserver::new_file("stderr".into(), stderr_file.try_clone()?);
    let time = TimeObserver::new("execution_time");
    let command = LeanCommand {
        program: program.clone(),
        arguments: arguments.to_vec(),
        directory: directory.path().to_path_buf(),
        stdin,
        stdout: stdout_file,
        stderr: stderr_file,
        timeout,
        status: Cell::new(None),
    };
    // File-backed capture avoids waiting on a child blocked on a full pipe.
    let mut executor = command.into_executor(tuple_list!(time, stdout, stderr), None, None);
    let input = BytesInput::new(source.to_vec());
    let mut converter = BytesInputConverter::new();
    executor.observers_mut().pre_exec_all(state, &input)?;
    let exit = executor.run_target(&mut converter, state, &mut (), &input)?;
    executor
        .observers_mut()
        .post_exec_all(state, &input, &exit)?;
    let status = executor.inner().status.get();
    let observers = executor.observers();
    let elapsed_seconds = observers.0.last_runtime().unwrap_or_default().as_secs_f64();
    let stdout =
        String::from_utf8_lossy(observers.1.0.output.as_deref().unwrap_or_default()).into_owned();
    let stderr =
        String::from_utf8_lossy(observers.1.1.0.output.as_deref().unwrap_or_default()).into_owned();
    let exit_code = status.and_then(|s| s.code());
    let signal = status.and_then(|s| s.signal());
    let outcome = if exit == ExitKind::Timeout {
        Outcome::Timeout
    } else if signal.is_some() {
        Outcome::Signal
    } else {
        match exit_code {
            Some(0) => Outcome::ExitZero,
            Some(1) => Outcome::DiagnosticRejection,
            _ => Outcome::AbnormalExit,
        }
    };
    let observations = Observations {
        checker_return_markers: stdout
            .lines()
            .filter(|line| {
                line.starts_with("CHECK_RESULT_1 ") || line.starts_with("CHECK_RESULT_2 ")
            })
            .count(),
        panic_output: stdout.contains("PANIC at") || stderr.contains("PANIC at"),
        mentions_sorry_ax: stdout.contains("sorryAx") || stderr.contains("sorryAx"),
    };
    Ok(Execution {
        schema_version: 1,
        runner_version: env!("CARGO_PKG_VERSION").into(),
        libafl_version: "0.16.1".into(),
        lean_executable: program,
        source_sha256: sha256(source),
        source_bytes: source.len(),
        timeout_ms: timeout.as_millis(),
        outcome,
        libafl_exit_kind: format!("{exit:?}"),
        exit_code,
        signal,
        elapsed_seconds,
        executions: *state.executions(),
        stdout,
        stderr,
        observations,
    })
}
