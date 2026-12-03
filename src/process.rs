//! Runs one checker process with LibAFL's command executor and observers.

use std::{
    cell::Cell,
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

use crate::Result;

/// How a process ended. Its exit code and signal are recorded separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Exited,
    Signal,
    Timeout,
}

/// What one process did.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub outcome: Outcome,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub seconds: f64,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug)]
struct Process {
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
    directory: PathBuf,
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
        for output in [&mut self.stdout, &mut self.stderr] {
            output.set_len(0)?;
            output.seek(SeekFrom::Start(0))?;
        }
        Ok(Command::new(&self.program)
            .args(&self.args)
            .envs(self.env.iter().cloned())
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

/// Runs `program` in `directory` with extra environment variables, killing it
/// after `timeout`. Output goes to temporary files, so a large output cannot
/// block the child on a full pipe.
pub fn run(
    program: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    directory: &Path,
    timeout: Duration,
) -> Result<Record> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    let observers = tuple_list!(
        TimeObserver::new("time"),
        StdOutObserver::new_file("stdout".into(), stdout.try_clone()?),
        StdErrObserver::new_file("stderr".into(), stderr.try_clone()?)
    );
    let process = Process {
        program: fs::canonicalize(program)?,
        args: args.iter().map(|arg| arg.to_string()).collect(),
        env: env
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        directory: fs::canonicalize(directory)?,
        stdout,
        stderr,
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
    let signal = status.and_then(|s| s.signal());
    let outcome = if exit == ExitKind::Timeout {
        Outcome::Timeout
    } else if signal.is_some() {
        Outcome::Signal
    } else {
        Outcome::Exited
    };
    let observers = executor.observers();
    let (time, (out, (err, ()))) = &*observers;
    let text = |bytes: &Option<Vec<u8>>| {
        String::from_utf8_lossy(bytes.as_deref().unwrap_or_default()).into_owned()
    };
    Ok(Record {
        outcome,
        exit_code: status.and_then(|s| s.code()),
        signal,
        seconds: time.last_runtime().unwrap_or_default().as_secs_f64(),
        stdout: text(&out.output),
        stderr: text(&err.output),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str, timeout: Duration) -> Record {
        let directory = tempfile::tempdir().unwrap();
        run(
            Path::new("/bin/sh"),
            &["-c", script],
            &[("GREETING", "output")],
            directory.path(),
            timeout,
        )
        .unwrap()
    }

    #[test]
    fn keeps_output_and_exit_code_and_passes_the_environment() {
        let record = shell(
            "printf \"$GREETING\"; printf 'diagnostic' >&2; exit 20",
            Duration::from_secs(1),
        );
        assert_eq!(record.stdout, "output");
        assert_eq!(record.stderr, "diagnostic");
        assert_eq!(
            (record.outcome, record.exit_code),
            (Outcome::Exited, Some(20))
        );
    }

    #[test]
    fn distinguishes_signals_and_deadlines() {
        let signal = shell("kill -TERM $$", Duration::from_secs(1));
        assert_eq!(signal.outcome, Outcome::Signal);
        let timeout = shell(
            "printf 'before deadline'; while :; do :; done",
            Duration::from_millis(50),
        );
        assert_eq!(timeout.outcome, Outcome::Timeout);
        assert_eq!(timeout.stdout, "before deadline");
    }

    #[test]
    fn output_larger_than_a_pipe_buffer_does_not_block() {
        let record = shell(
            "dd if=/dev/zero bs=65536 count=4 2>/dev/null",
            Duration::from_secs(5),
        );
        assert_eq!(
            (record.outcome, record.exit_code),
            (Outcome::Exited, Some(0))
        );
        assert_eq!(record.stdout.len(), 262_144);
    }
}
