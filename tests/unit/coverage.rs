use super::*;

#[test]
fn region_measurement_excludes_parsing_gaps_and_unexecuted_regions() {
    let export = json!({"data":[{"functions":[{"name":"checker","filenames":["/cache/nanoda_lib-abc/rev/src/tc.rs","/cache/nanoda_lib-abc/rev/src/parser.rs"],
        "regions":[[1,1,2,1,3,0,0,0],[3,1,4,1,0,0,0,0],[5,1,6,1,2,1,0,0],[7,1,8,1,2,0,0,3]]}]}]});
    let counts = regions(&export).unwrap();
    assert_eq!(counts.len(), 2);
    assert_eq!(counts.values().filter(|n| **n > 0).count(), 1);
}

#[test]
fn checking_mapping_failures_cannot_be_ignored() {
    assert!(
        check_mapping_diagnostics(
            "warning: 1 functions have mismatched data\nhash-mismatch: _9hashbrown\n"
        )
        .is_ok()
    );
    assert!(check_mapping_diagnostics("hash-mismatch: _10nanoda_lib\n").is_err());
    assert!(check_mapping_diagnostics("hash-mismatch: _10nanoda_lib_6memchr\n").is_err());
    assert!(check_mapping_diagnostics("warning: 1 functions have mismatched data\n").is_err());
    assert!(check_mapping_diagnostics("unexpected warning\n").is_err());
}
