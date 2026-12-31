// SPDX-License-Identifier: EUPL-1.2

use std::path::Path;

use super::{
    Source,
    localize_path_url_with_warning,
};

#[test]
fn gitlab_flake_refs_are_decoded_once() {
    for (url, expected) in [
        ("gitlab:group/repo/feature%2Ftest", "feature/test"),
        ("gitlab:group/repo?ref=feature%2Ftest", "feature/test"),
        ("gitlab:group/repo/feature/test", "feature/test"),
        ("gitlab:group/repo?ref=feature%252Ftest", "feature%2Ftest"),
    ] {
        let source = url.parse::<Source>().unwrap();
        assert_eq!(source.git_target().unwrap().reff, Some(expected), "{url}");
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
