use std::process::Command;

const BINARY: &str = env!("CARGO_BIN_EXE_libafl-llm");

#[test]
fn help_lists_the_kernel_workflows() {
    let output = Command::new(BINARY).arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for command in [
        "arena verify",
        "arena seeds",
        "arena check",
        "arena analyze",
        "arena mutation-plan",
        "arena mutate",
        "arena model-plan",
        "arena model-sample",
        "arena model-check",
        "kernel-coverage",
        "kernel-coverage-analyze",
    ] {
        assert!(help.contains(command), "missing {command}");
    }
}

#[test]
fn unknown_commands_fail_without_writing_files() {
    let directory = tempfile::tempdir().unwrap();
    for args in [&["misspelled"][..], &["arena", "misspelled"]] {
        let output = Command::new(BINARY)
            .args(args)
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unknown"),
            "{args:?}"
        );
    }
    assert_eq!(directory.path().read_dir().unwrap().count(), 0);
}
