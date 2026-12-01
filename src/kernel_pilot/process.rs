use std::{
    cell::Cell,
    collections::BTreeMap,
    fs::{self, File},
    io::{Seek, SeekFrom},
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
    state::NopState,
};
use libafl_bolts::{ownedref::OwnedSlice, tuples::tuple_list};
use serde::{Deserialize, Serialize};

use crate::{Outcome, Result, artifacts::sha256};

#[derive(Debug)]
struct Process {
    program: PathBuf,
    args: Vec<String>,
    directory: PathBuf,
    environment: BTreeMap<String, String>,
    stdout: File,
    stderr: File,
    timeout: Duration,
    status: Cell<Option<ExitStatus>>,
}

impl HasTimeout for Process {
    fn timeout(&self) -> Duration {
        self.timeout
    }
}

impl CommandConfigurator<Child> for Process {
    fn spawn_child(&mut self, _: OwnedSlice<'_, u8>) -> std::result::Result<Child, Error> {
        self.status.set(None);
        self.stdout.set_len(0)?;
        self.stdout.seek(SeekFrom::Start(0))?;
        self.stderr.set_len(0)?;
        self.stderr.seek(SeekFrom::Start(0))?;
        Ok(Command::new(&self.program)
            .args(&self.args)
            .envs(&self.environment)
            .current_dir(&self.directory)
            .stdin(Stdio::null())
            .stdout(self.stdout.try_clone()?)
            .stderr(self.stderr.try_clone()?)
            .spawn()?)
    }

    fn exit_kind_from_status(&self, status: &ExitStatus) -> ExitKind {
        self.status.set(Some(*status));
        if status.signal().is_some() {
            ExitKind::Crash
        } else {
            ExitKind::Ok
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProcessRecord {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub directory: PathBuf,
    pub timeout_ms: u128,
    pub outcome: Outcome,
    pub libafl_exit_kind: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub seconds: f64,
    pub stdout: String,
    pub stderr: String,
}

pub fn run(
    program: &Path,
    args: &[String],
    directory: &Path,
    environment: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<ProcessRecord> {
    if timeout.is_zero() {
        return Err("timeout must be positive".into());
    }
    let program = fs::canonicalize(program)?;
    let directory = fs::canonicalize(directory)?;
    let out = tempfile::tempfile()?;
    let err = tempfile::tempfile()?;
    let observers = tuple_list!(
        TimeObserver::new("kernel_time"),
        StdOutObserver::new_file("kernel_stdout".into(), out.try_clone()?),
        StdErrObserver::new_file("kernel_stderr".into(), err.try_clone()?)
    );
    let process = Process {
        program: program.clone(),
        args: args.to_vec(),
        directory: directory.clone(),
        environment: environment.clone(),
        stdout: out,
        stderr: err,
        timeout,
        status: Cell::new(None),
    };
    let mut executor = process.into_executor(observers, None, None);
    let mut state = NopState::<BytesInput>::new();
    let input = BytesInput::new(vec![]);
    executor.observers_mut().pre_exec_all(&mut state, &input)?;
    let exit = executor.run_target(&mut BytesInputConverter::new(), &mut state, &mut (), &input)?;
    executor
        .observers_mut()
        .post_exec_all(&mut state, &input, &exit)?;
    let status = executor.inner().status.get();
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
    let observers = executor.observers();
    Ok(ProcessRecord {
        program,
        args: args.to_vec(),
        environment: environment.clone(),
        directory,
        timeout_ms: timeout.as_millis(),
        outcome,
        libafl_exit_kind: format!("{exit:?}"),
        exit_code,
        signal,
        seconds: observers.0.last_runtime().unwrap_or_default().as_secs_f64(),
        stdout: String::from_utf8_lossy(observers.1.0.output.as_deref().unwrap_or_default()).into(),
        stderr: String::from_utf8_lossy(observers.1.1.0.output.as_deref().unwrap_or_default())
            .into(),
    })
}

pub fn binary(path: &Path) -> Result<serde_json::Value> {
    let path = fs::canonicalize(path)?;
    Ok(serde_json::json!({"path":path,"sha256":sha256(&fs::read(path)?) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checker_process_preserves_output_environment_and_abnormal_exit() {
        let directory = tempfile::tempdir().unwrap();
        let record = run(
            Path::new("/bin/sh"),
            &[
                "-c".into(),
                "printf '%s' \"$KERNEL_TEST_VALUE\"; printf 'diagnostic' >&2; exit 20".into(),
            ],
            directory.path(),
            &BTreeMap::from([("KERNEL_TEST_VALUE".into(), "value with spaces".into())]),
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(record.stdout, "value with spaces");
        assert_eq!(record.stderr, "diagnostic");
        assert_eq!(record.exit_code, Some(20));
        assert_eq!(record.outcome, Outcome::AbnormalExit);
    }

    #[test]
    fn checker_process_distinguishes_signal_and_deadline() {
        let directory = tempfile::tempdir().unwrap();
        let signal = run(
            Path::new("/bin/sh"),
            &["-c".into(), "kill -TERM $$".into()],
            directory.path(),
            &BTreeMap::new(),
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(signal.outcome, Outcome::Signal);
        let timeout = run(
            Path::new("/bin/sh"),
            &[
                "-c".into(),
                "printf 'before deadline'; while :; do :; done".into(),
            ],
            directory.path(),
            &BTreeMap::new(),
            Duration::from_millis(50),
        )
        .unwrap();
        assert_eq!(timeout.outcome, Outcome::Timeout);
        assert_eq!(timeout.stdout, "before deadline");
    }

    #[test]
    fn checker_output_larger_than_a_pipe_buffer_does_not_block() {
        let directory = tempfile::tempdir().unwrap();
        let record = run(
            Path::new("/bin/dd"),
            &["if=/dev/zero".into(), "bs=65536".into(), "count=4".into()],
            directory.path(),
            &BTreeMap::new(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(record.outcome, Outcome::ExitZero);
        assert_eq!(record.stdout.len(), 262_144);
    }
}
