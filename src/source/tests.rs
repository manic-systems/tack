// SPDX-License-Identifier: EUPL-1.2

use std::path::Path;

use super::{
    Source,
    localize_path_url_with_warning,
};

#[test]
fn url_refs_are_decoded_once() {
    for (url, expected) in [
        ("gitlab:group/repo/feature%2Ftest", "feature/test"),
        ("gitlab:group/repo?ref=feature%2Ftest", "feature/test"),
        ("gitlab:group/repo/feature/test", "feature/test"),
        ("gitlab:group/repo?ref=feature%252Ftest", "feature%2Ftest"),
        ("github:o/r/feature%2Ftest", "feature/test"),
        ("github:o/r?ref=feature%2Ftest", "feature/test"),
        (
            "git+https://gitlab.com/group/repo.git?ref=feature%2Ftest",
            "feature/test",
        ),
    ] {
        let reff = match url.parse::<Source>().unwrap() {
            Source::Github { reff, .. }
            | Source::Gitlab { reff, .. }
            | Source::Git { reff, .. } => reff,
            Source::Tarball { .. } | Source::Path { .. } => None,
        };
        assert_eq!(reff.as_deref(), Some(expected), "{url}");
    }
}

#[test]
fn full_hash_in_the_path_is_a_rev() {
    const REV: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "89abcdef0123456789abcdef0123456789abcdef";
    for (path_query, want_reff, want_rev) in [
        (REV.to_owned(), None, Some(REV)),
        (REV.to_ascii_uppercase(), None, Some(REV)),
        (format!("{REV}?ref=main"), Some("main"), Some(REV)),
        (format!("{REV}?rev={OTHER}"), None, Some(OTHER)),
        (format!("main?rev={REV}"), Some("main"), Some(REV)),
        ("0123456".to_owned(), Some("0123456"), None),
    ] {
        for scheme in ["github", "gitlab"] {
            let url = format!("{scheme}:o/r/{path_query}");
            let parsed = match url.parse::<Source>().unwrap() {
                Source::Github { reff, rev, .. } | Source::Gitlab { reff, rev, .. } => (reff, rev),
                Source::Git { .. } | Source::Tarball { .. } | Source::Path { .. } => (None, None),
            };
            assert_eq!(
                (parsed.0.as_deref(), parsed.1.as_deref()),
                (want_reff, want_rev),
                "{url}"
            );
        }
    }
}

#[test]
fn invalid_percent_encoding_is_rejected() {
    for url in [
        "github:o%zz/r",
        "github:o/r/a%2",
        "github:o/r/a%+1",
        "github:o/r?ref=a%zz",
        "gitlab:o/r?ref=%ff",
        "gitlab:o/r?host=%",
        "git+https://x.com/o/r%zz",
        "git+https://x.com/o/r?ref=a%zz",
        "git+https://x.com/o/r?foo=%zz",
    ] {
        let err = url.parse::<Source>().unwrap_err().to_string();
        assert!(err.contains("invalid percent-encoding"), "{url}: {err}");
    }
}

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
