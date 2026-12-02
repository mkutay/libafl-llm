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
