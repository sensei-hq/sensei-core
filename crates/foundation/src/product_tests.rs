use super::*;

#[test]
fn an_unrecorded_version_is_an_error_that_names_the_fix() {
    let v = VersionCell::new();
    let err = v.get().unwrap_err();
    assert!(err.contains("product::record_version"), "{err}");
}

#[test]
fn a_recorded_version_is_what_reads_back() {
    let v = VersionCell::new();
    v.record("0.29.0").unwrap();
    assert_eq!(v.get(), Ok("0.29.0"));
}

#[test]
fn recording_the_same_version_again_is_fine() {
    let v = VersionCell::new();
    v.record("0.29.0").unwrap();
    assert_eq!(v.record("0.29.0"), Ok(()));
    assert_eq!(v.get(), Ok("0.29.0"));
}

#[test]
fn recording_a_different_version_is_refused_and_keeps_the_first() {
    let v = VersionCell::new();
    v.record("0.29.0").unwrap();
    let err = v.record("0.30.0").unwrap_err();
    assert!(err.contains("0.29.0") && err.contains("0.30.0"), "{err}");
    assert_eq!(v.get(), Ok("0.29.0"));
}
