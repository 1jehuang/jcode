// These harnesses call the verbatim production version comparator extracted by
// check.py. The comparison implementation is not duplicated in this module.
#[kani::proof]
#[kani::unwind(3)]
fn two_component_versions_are_lexicographic() {
    let a0: u64 = kani::any();
    let a1: u64 = kani::any();
    let b0: u64 = kani::any();
    let b1: u64 = kani::any();
    let ordering = version_cmp(&[a0, a1], &[b0, b1]);
    assert_eq!(
        ordering == std::cmp::Ordering::Greater,
        a0 > b0 || (a0 == b0 && a1 > b1)
    );
    assert_eq!(
        ordering == std::cmp::Ordering::Less,
        a0 < b0 || (a0 == b0 && a1 < b1)
    );
    assert_eq!(ordering == std::cmp::Ordering::Equal, a0 == b0 && a1 == b1);
}

#[kani::proof]
#[kani::unwind(3)]
fn missing_components_are_zero_not_older_by_length() {
    let major: u64 = kani::any();
    let minor: u64 = kani::any();
    let ordering = version_cmp(&[major], &[major, minor]);
    assert_eq!(ordering == std::cmp::Ordering::Equal, minor == 0);
    assert_eq!(ordering == std::cmp::Ordering::Less, minor > 0);
    assert_ne!(ordering, std::cmp::Ordering::Greater);
    assert_eq!(version_cmp(&[], &[0, 0]), std::cmp::Ordering::Equal);
}
