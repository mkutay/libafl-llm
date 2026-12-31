//! Runs checkers and LLVM tools with a deadline.

use std::{
    fs::File,
    io::{Read, Seek},
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use wait_timeout::ChildExt;

use crate::{Result, canonical};

/// How a process ended. Its exit code is recorded separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Exited,
    Signal,
    Timeout,
}

/// What one process did.
#[derive(Clone, Debug)]
pub struct Record {
    pub exit: Exit,
    pub exit_code: Option<i32>,
    pub seconds: f64,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `program` in `directory` with only the given environment variables,
/// killing it after `timeout`. Output goes to temporary files, so a large
/// output cannot block the child on a full pipe.
pub fn run(
    program: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    directory: &Path,
    timeout: Duration,
) -> Result<Record> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    let mut command = Command::new(canonical(program)?);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .current_dir(canonical(directory)?)
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?);

    let start = Instant::now();
    let mut child = command.spawn()?;
    let status = child.wait_timeout(timeout);
    // Reap the child on both timeout and wait failure. The kill signal is ours.
    if !matches!(status, Ok(Some(_))) {
        child.kill()?;
        child.wait()?;
    }
    let seconds = start.elapsed().as_secs_f64();
    let status = status?;
    let exit = match status {
        None => Exit::Timeout,
        Some(status) if status.signal().is_some() => Exit::Signal,
        Some(_) => Exit::Exited,
    };
    Ok(Record {
        exit,
        exit_code: status.and_then(|s| s.code()),
        seconds,
        stdout: read_output(stdout)?,
        stderr: read_output(stderr)?,
    })
}

fn read_output(mut file: File) -> Result<String> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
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
        assert_eq!((record.exit, record.exit_code), (Exit::Exited, Some(20)));
    }

    #[test]
    fn distinguishes_signals_and_deadlines() {
        let signal = shell("kill -TERM $$", Duration::from_secs(1));
        assert_eq!(signal.exit, Exit::Signal);
        assert_eq!(signal.exit_code, None);
        let timeout = shell(
            "printf 'before deadline'; while :; do :; done",
            Duration::from_millis(50),
        );
        assert_eq!(timeout.exit, Exit::Timeout);
        assert_eq!(timeout.exit_code, None);
        assert_eq!(timeout.stdout, "before deadline");
    }

    #[test]
    fn output_larger_than_a_pipe_buffer_does_not_block() {
        let record = shell(
            "dd if=/dev/zero bs=65536 count=4 2>/dev/null",
            Duration::from_secs(5),
        );
        assert_eq!((record.exit, record.exit_code), (Exit::Exited, Some(0)));
        assert_eq!(record.stdout.len(), 262_144);
    }
}
