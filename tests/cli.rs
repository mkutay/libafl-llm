use std::process::Command;

const BINARY: &str = env!("CARGO_BIN_EXE_libafl-llm");

#[test]
fn help_describes_the_kernel_workflows() {
    let output = Command::new(BINARY).arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for command in [
        "arena check",
        "arena verify",
        "arena mutate",
        "arena analyze",
        "arena mutation-plan",
        "arena model-plan",
        "arena model-sample",
        "arena model-check",
        "kernel-coverage-analyze",
    ] {
        assert!(help.contains(command), "missing {command}");
    }
    assert!(!help.contains("elaborator"));
    assert!(!help.contains("fixed-sites"));
}

#[test]
fn removed_and_unknown_commands_cannot_fall_back_to_source_execution() {
    let directory = tempfile::tempdir().unwrap();
    for command in [
        "execute",
        "campaign",
        "experiment",
        "analyze",
        "observe-elaborator",
        "fixed-sites",
        "sample-gemma",
        "check-gemma",
        "summarize-gemma",
        "coercions",
        "kernel-pilot",
        "kernel-analyze",
        "misspelled-command",
        "--lean",
    ] {
        let output = Command::new(BINARY)
            .arg(command)
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{command}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unknown command"),
            "{command}"
        );
    }
    assert_eq!(directory.path().read_dir().unwrap().count(), 0);
}

#[test]
fn archived_calibration_commands_are_not_live_workflows() {
    let directory = tempfile::tempdir().unwrap();
    for action in [
        "witness-plan",
        "witness-check",
        "witness-combine",
        "fetch",
        "import",
        "bundled",
    ] {
        let output = Command::new(BINARY)
            .args(["arena", action])
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{action}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("unknown Arena command"));
    }
    assert_eq!(directory.path().read_dir().unwrap().count(), 0);
}
