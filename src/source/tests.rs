// SPDX-License-Identifier: EUPL-1.2

use std::path::Path;

use super::{
    FlakeQuery,
    localize_path_url_with_warning,
};

#[test]
fn localize_keeps_store_copied_path_urls_reachable() {
    let tack = Path::new("/home/u/proj/.tack");

    assert_eq!(
        localize_path_url_with_warning("path:./vendor/dep", tack).url,
        "path:../vendor/dep"
    );
    assert_eq!(
        localize_path_url_with_warning("path:../sibling", tack).url,
        "path:/home/u/sibling"
    );
}

/// Nix reads `dir` and `submodules` out of any flake url's query, and only
/// `submodules=1` is true
#[test]
fn flake_query_splits_dir_and_submodules_from_the_url() {
    let query = FlakeQuery::of("github:o/r?ref=x&dir=a%2Fb&submodules=1#frag");
    assert_eq!(query.url, "github:o/r?ref=x#frag");
    assert_eq!(query.dir.as_deref(), Some("a/b"));
    assert_eq!(query.submodules, Some(true));

    let plain = FlakeQuery::of("git+https://h/r?submodules=true&dir=");
    assert_eq!(plain.url, "git+https://h/r");
    assert_eq!(plain.dir, None);
    assert_eq!(plain.submodules, Some(false));

    assert_eq!(FlakeQuery::of("path:./x").url, "path:./x");
    let err = plain.submodules_with("p", Some(true)).unwrap_err();
    assert!(format!("{err}").contains("keep one"), "{err}");
    assert_eq!(query.dir_with("p", Some("a/b")).unwrap(), Some("a/b"));
    let clash = query.dir_with("p", Some("c")).unwrap_err();
    assert!(format!("{clash}").contains("keep one"), "{clash}");
}

/// a `file://` url, or one written `file+https://`, is one file, as nix
/// has it
#[test]
fn a_file_url_is_one_file() {
    assert_eq!(
        "file:///dev/null".parse::<super::Source>().unwrap(),
        super::Source::File {
            url: "file:///dev/null".to_owned(),
        }
    );
    assert_eq!(
        "file+https://example.org/notes.txt"
            .parse::<super::Source>()
            .unwrap(),
        super::Source::File {
            url: "https://example.org/notes.txt".to_owned(),
        }
    );
}
