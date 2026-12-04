use std::process::Command;

const BINARY: &str = env!("CARGO_BIN_EXE_libafl-llm");

#[test]
fn help_describes_the_fuzz_command() {
    let output = Command::new(BINARY).arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for text in [
        "libafl-llm fuzz",
        "--arm random|structured|minimal|typed",
        "--intents LIST",
        "--grow true|false",
    ] {
        assert!(help.contains(text), "missing {text}");
    }
}

#[test]
fn unknown_commands_and_arguments_fail_without_writing_files() {
    let directory = tempfile::tempdir().unwrap();
    let invalid_arm = [
        "fuzz", "--arm", "bogus", "--lean", "lean", "--nanoda", "nanoda", "--output", "out",
    ];
    for args in [
        &["misspelled"][..],
        &["fuzz", "--misspelled", "x"],
        &invalid_arm,
    ] {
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
