use std::process::Command;

const BINARY: &str = env!("CARGO_BIN_EXE_libafl-llm");

fn command() -> Command {
    let mut command = Command::new(BINARY);
    command
        .env_remove("LIBAFL_LLM_LEAN")
        .env_remove("LIBAFL_LLM_RELEASE")
        .env_remove("LIBAFL_LLM_KERNEL");
    command
}

#[test]
fn help_describes_the_fuzz_command() {
    let output = command().arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for text in [
        "libafl-llm fuzz",
        "--arm <ARM>",
        "minimal or typed",
        "LIBAFL_LLM_LEAN",
        "LIBAFL_LLM_RELEASE",
        "LIBAFL_LLM_KERNEL",
        "--seeds <PATH>",
        "JSON manifest of .lean files",
        "seeds/controls.json",
        "--controls <PATH>",
        "--intents <LIST>",
        "same,near,boundary",
        "--grow <GROW>",
        "true, false",
        "gemma4:12b-it-q4_K_M",
        "127.0.0.1:11434",
    ] {
        assert!(help.contains(text), "missing {text}");
    }
}

#[test]
fn lean_can_come_from_the_environment() {
    let mut check = command();
    check.args(["check-sites", "--output", "x"]);
    let output = check.output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("Usage:") && error.contains("--lean"),
        "{error}"
    );

    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing-lean");
    let output = check.env("LIBAFL_LLM_LEAN", &missing).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(missing.to_str().unwrap()), "{error}");
    assert!(!error.contains("Usage:"), "{error}");
}

#[test]
fn invalid_arguments_fail_without_writing_files() {
    let directory = tempfile::tempdir().unwrap();
    for (args, diagnostic) in [
        (&["misspelled"][..], "misspelled"),
        (&["fuzz", "--misspelled", "x"], "--misspelled"),
        (&["fuzz", "--arm", "random"], "invalid value 'random'"),
        (
            &["fuzz", "--arm", "structured"],
            "invalid value 'structured'",
        ),
        (
            &["fuzz", "--intents", "same,,near"],
            "a value is required for '--intents",
        ),
        (&["fuzz", "--requests", "0"], "invalid value '0'"),
        (&["fuzz", "--timeout-ms", "1.5"], "invalid value '1.5'"),
        (&["fuzz", "--num-predict", "0"], "invalid value '0'"),
        (
            &["fuzz", "--arm", "typed", "--temperature", "NaN"],
            "temperature must be finite",
        ),
        (
            &["fuzz", "--arm", "typed", "--top-p", "1.1"],
            "top-p must be between 0 and 1",
        ),
        (&["fuzz", "--grow", "yes"], "invalid value 'yes'"),
        (
            &["fuzz", "--intents", "near", "--intents", "same"],
            "multiple times",
        ),
    ] {
        let output = command()
            .args(args)
            .args(["--lean", "missing", "--output", "out"])
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(diagnostic),
            "{args:?}"
        );
    }
    assert_eq!(directory.path().read_dir().unwrap().count(), 0);
}
