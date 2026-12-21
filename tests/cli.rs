use std::process::Command;

const BINARY: &str = env!("CARGO_BIN_EXE_libafl-llm");

#[test]
fn help_describes_the_fuzz_command() {
    let output = Command::new(BINARY).arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for text in [
        "libafl-llm fuzz",
        "--arm <ARM>",
        "minimal or typed",
        "--seeds <PATH>",
        ".lean files",
        "seeds/controls.json",
        "--controls <PATH>",
        "--intents <LIST>",
        "same,near,boundary,cost",
        "--grow <GROW>",
        "true, false",
        "gemma4:12b-it-q4_K_M",
        "127.0.0.1:11434",
    ] {
        assert!(help.contains(text), "missing {text}");
    }
}

#[test]
fn invalid_arguments_fail_without_writing_files() {
    let directory = tempfile::tempdir().unwrap();
    for (args, diagnostic) in [
        (&["misspelled"][..], "misspelled"),
        (&["fuzz", "--misspelled", "x"], "--misspelled"),
        (&["fuzz", "--arm", "random"], "unknown arm"),
        (&["fuzz", "--arm", "structured"], "unknown arm"),
        (&["fuzz", "--intents", "same,,near"], "unknown intent"),
        (&["fuzz", "--requests", "0"], "invalid value '0'"),
        (&["fuzz", "--grow", "yes"], "invalid value 'yes'"),
        (
            &["fuzz", "--intents", "near", "--intents", "same"],
            "multiple times",
        ),
    ] {
        let output = Command::new(BINARY)
            .args(args)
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
