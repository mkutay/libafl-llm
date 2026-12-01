#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

use libafl_llm::{Outcome, execute_lean};
use tempfile::TempDir;

fn fixture() -> (TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let program = directory.path().join("target.sh");
    fs::write(
        &program,
        r#"#!/bin/sh
case "$(cat "$1")" in
  ok) printf 'CHECK_RESULT_1 ok\n'; exit 0 ;;
  reject) printf 'CHECK_RESULT_1 ok\nerror: ordinary rejection\n'; exit 1 ;;
  panic) printf 'PANIC at seed assertion\n' >&2; exit 1 ;;
  signal) kill -TERM $$ ;;
  timeout) printf 'CHECK_RESULT_1 before timeout\n'; exec /bin/sleep 5 ;;
  large) exec /bin/dd if=/dev/zero bs=65536 count=4 ;;
  *) exit 7 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    (directory, program)
}

#[test]
fn records_target_behavior_on_normal_and_rejected_executions() {
    let (_directory, program) = fixture();
    for (input, expected) in [
        (b"ok".as_slice(), Outcome::ExitZero),
        (b"reject", Outcome::DiagnosticRejection),
    ] {
        let result = execute_lean(&program, input, Duration::from_secs(5)).unwrap();
        assert_eq!(result.outcome, expected);
        assert_eq!(result.libafl_exit_kind, "Ok");
        assert_eq!(result.observations.checker_return_markers, 1);
        assert_eq!(result.executions, 1);
    }
}

#[test]
fn separates_panic_text_from_a_process_signal() {
    let (_directory, program) = fixture();
    let panic = execute_lean(&program, b"panic", Duration::from_secs(5)).unwrap();
    assert_eq!(panic.outcome, Outcome::DiagnosticRejection);
    assert_eq!(panic.libafl_exit_kind, "Ok");
    assert!(panic.observations.panic_output);
    let signal = execute_lean(&program, b"signal", Duration::from_secs(5)).unwrap();
    assert_eq!(signal.outcome, Outcome::Signal);
    assert_eq!(signal.libafl_exit_kind, "Crash");
    assert!(signal.signal.is_some());
    assert!(!signal.observations.panic_output);
}

#[test]
fn retains_partial_output_when_the_target_times_out() {
    let (_directory, program) = fixture();
    let result = execute_lean(&program, b"timeout", Duration::from_millis(250)).unwrap();
    assert_eq!(result.outcome, Outcome::Timeout);
    assert_eq!(result.libafl_exit_kind, "Timeout");
    assert_eq!(result.observations.checker_return_markers, 1);
    assert_eq!(result.exit_code, None);
}

#[test]
fn output_larger_than_a_pipe_buffer_does_not_block_execution() {
    let (_directory, program) = fixture();
    let result = execute_lean(&program, b"large", Duration::from_secs(5)).unwrap();
    assert_eq!(result.outcome, Outcome::ExitZero);
    assert_eq!(result.stdout.len(), 262_144);
}
