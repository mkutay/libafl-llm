use super::*;

fn process(code: i32, stdout: &str, stderr: &str) -> ProcessRecord {
    ProcessRecord {
        program: "/fixture".into(),
        args: vec![],
        environment: BTreeMap::new(),
        directory: "/tmp".into(),
        timeout_ms: 1000,
        outcome: if code == 0 {
            Outcome::ExitZero
        } else {
            Outcome::DiagnosticRejection
        },
        libafl_exit_kind: "Ok".into(),
        exit_code: Some(code),
        signal: None,
        seconds: 0.0,
        stdout: stdout.into(),
        stderr: stderr.into(),
    }
}

#[test]
fn zero_exit_without_checker_acceptance_is_not_an_accept() {
    assert_ne!(decision("official", &process(0, "", "")), "accepted");
    assert_ne!(
        decision("nanoda", &process(0, "NANODA_PROBE accepted\n", "")),
        "accepted"
    );
}

#[test]
fn con_leche_invalid_is_a_semantic_rejection() {
    assert_eq!(
        decision(
            "con-leche",
            &process(1, "", "con-leche: invalid: type mismatch")
        ),
        "rejected"
    );
    assert_ne!(
        decision("con-leche", &process(1, "", "unrelated error")),
        "rejected"
    );
}

#[test]
fn parsing_panics_and_unsupported_inputs_do_not_satisfy_negative_controls() {
    assert!(!expected_matches("reject", "parser_panic"));
    assert!(!expected_matches("reject", "declined"));
    assert_eq!(
        decision("nanoda", &process(12, "", "assertion failed")),
        "parser_panic"
    );
    assert_eq!(
        decision(
            "nanoda",
            &process(
                20,
                "NANODA_PROBE parsed\nNANODA_PROBE checking_panic\n",
                "assertion failed"
            )
        ),
        "checking_panic"
    );
}
