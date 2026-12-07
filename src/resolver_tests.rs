use std::fs;

use super::{
    FILE_TYPE,
    MARKER,
    PATCHED,
    PATCHED_DIFF,
    RESOLVER_NIX,
    SIGNED,
    TACK_FOLLOWS,
    TAG,
    VERSION,
    declared,
    ensure_lock,
    walking_follow,
};
use crate::{
    lock::LockFile,
    project::Project,
};

#[test]
fn bundled_resolver_declares_every_lock_feature() {
    let features = declared(RESOLVER_NIX);
    assert!(
        [
            PATCHED,
            PATCHED_DIFF,
            TAG,
            VERSION,
            SIGNED,
            TACK_FOLLOWS,
            FILE_TYPE
        ]
        .iter()
        .all(|feature| features.contains(feature))
    );
}

#[test]
fn walking_follow_names_the_surest_path() {
    let follows = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|&(name, target)| (name.to_owned(), target.to_owned()))
            .collect::<Vec<_>>()
    };
    let pick = |pairs: &[(&str, &str)]| {
        let owned = follows(pairs);
        walking_follow(owned.iter().map(|&(ref name, ref target)| (name, target)))
            .map(str::to_owned)
    };
    assert_eq!(pick(&[("a", "up"), ("b", "up/x")]).as_deref(), Some("b"));
    assert_eq!(
        pick(&[("a", "up/x"), ("b", "up/flake:x"), ("c", "up/tack:x")]).as_deref(),
        Some("c")
    );
    assert_eq!(
        pick(&[("a", "up/x"), ("b", "up/flake:x")]).as_deref(),
        Some("b")
    );
    assert_eq!(pick(&[("a", "up")]), None);
}

const WALKS_UPSTREAM: &str = r#"
[inputs.upstream]
url = "github:example/upstream"

[inputs.nixpkgs]
follows = "upstream/nixpkgs"
"#;

/// the bundled resolver as it was before it could walk into tack pins
fn without_tack_follows(resolver: &str) -> String {
    resolver.replacen(&format!(" {TACK_FOLLOWS}"), "", 1)
}

fn project_with(pins: &str, resolver: &str) -> (tempfile::TempDir, Project) {
    let tmp = tempfile::tempdir().unwrap();
    let project = Project::at(tmp.path().to_path_buf());
    fs::write(project.pins_path(), pins).unwrap();
    fs::write(project.resolver_path(), resolver).unwrap();
    (tmp, project)
}

#[test]
fn follows_path_refreshes_a_managed_resolver() {
    let old = without_tack_follows(RESOLVER_NIX);
    assert!(!declared(&old).contains(&TACK_FOLLOWS));
    let (_tmp, project) = project_with(WALKS_UPSTREAM, &old);
    ensure_lock(&project, &LockFile::new()).unwrap();
    assert_eq!(
        fs::read_to_string(project.resolver_path()).unwrap(),
        RESOLVER_NIX
    );
}

#[test]
fn follows_path_leaves_an_owned_resolver_alone() {
    let owned = without_tack_follows(RESOLVER_NIX).replacen(MARKER, "# my resolver.", 1);
    let (_tmp, project) = project_with(WALKS_UPSTREAM, &owned);
    ensure_lock(&project, &LockFile::new()).unwrap();
    assert_eq!(fs::read_to_string(project.resolver_path()).unwrap(), owned);
}

/// a lock with a root pin of nix's `file` type, which a resolver before
/// `fileType` refuses as an unknown lock type
fn file_lock() -> LockFile {
    LockFile::parse(
        r#"{"empty": {"type": "file", "url": "file:///dev/null", "narHash": "sha256-d6xi4mKdjkX2JFicDIv5niSzpyI0m/Hnm8GGAIU04kY="}}"#,
    )
    .unwrap()
}

const FILE_PIN: &str = "[inputs.empty]\ntype = \"fetch\"\nurl = \"file:///dev/null\"\n";

#[test]
fn a_file_pin_refreshes_a_managed_resolver() {
    let old = RESOLVER_NIX.replacen(&format!(" {FILE_TYPE}"), "", 1);
    assert!(!declared(&old).contains(&FILE_TYPE));
    let (_tmp, project) = project_with(FILE_PIN, &old);
    ensure_lock(&project, &file_lock()).unwrap();
    assert_eq!(
        fs::read_to_string(project.resolver_path()).unwrap(),
        RESOLVER_NIX
    );
}

#[test]
fn a_file_pin_needs_an_owned_resolver_to_read_it() {
    let owned = RESOLVER_NIX
        .replacen(&format!(" {FILE_TYPE}"), "", 1)
        .replacen(MARKER, "# my resolver.", 1);
    let (_tmp, project) = project_with(FILE_PIN, &owned);
    let err = ensure_lock(&project, &file_lock()).unwrap_err();
    assert!(err.to_string().contains("'empty' uses fileType"), "{err}");
    assert_eq!(fs::read_to_string(project.resolver_path()).unwrap(), owned);
}
