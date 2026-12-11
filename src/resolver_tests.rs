use std::cmp::Ordering;

use super::{
    PATCHED,
    PATCHED_DIFF,
    RESOLVER_NIX,
    SIGNED,
    TACK_VERSION,
    TAG,
    VERSION,
    compare_versions,
    current_resolver,
    declared,
    resolver_version,
};

#[test]
fn bundled_resolver_declares_every_lock_feature() {
    let features = declared(RESOLVER_NIX);
    assert!(
        [PATCHED, PATCHED_DIFF, TAG, VERSION, SIGNED]
            .iter()
            .all(|feature| features.contains(feature))
    );
}

#[test]
fn compare_versions_orders_dotted_versions_numerically() {
    assert_eq!(compare_versions("1.9.0", "2.0.0"), Ordering::Less);
    assert_eq!(compare_versions("2.0.0", "2.0.0"), Ordering::Equal);
    assert_eq!(compare_versions("2.0.10", "2.0.9"), Ordering::Greater);
    assert_eq!(compare_versions("2", "2.0.0"), Ordering::Equal);
}

#[test]
fn current_resolver_stamps_the_running_tack_version() {
    assert_eq!(resolver_version(&current_resolver()), Some(TACK_VERSION));
    assert_eq!(resolver_version("# tack-version: 1.9.0\n"), Some("1.9.0"));
    assert_eq!(resolver_version("# plain comment\n"), None);
}
