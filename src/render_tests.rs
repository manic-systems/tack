// SPDX-License-Identifier: EUPL-1.2

use std::collections::BTreeMap;

use super::{
    added_identity,
    file_label,
    short,
};
use crate::lock::LockedNode;

fn file(url: &str) -> LockedNode {
    LockedNode::File {
        url:           url.to_owned(),
        nar_hash:      None,
        last_modified: None,
        extra:         BTreeMap::new(),
    }
}

/// a `file` pin shows as the file it is, not as a url's parent directory
/// (`dev`, `store`), as tarball urls are shortened
#[test]
fn a_file_pin_shows_as_its_file() {
    assert_eq!(file_label("file:///dev/null"), "file:///dev/null");
    assert_eq!(
        file_label("file:///nix/store/agqfxz7l1lzb33v2gx6hllg22hpw6v64-marker"),
        "marker"
    );
    assert_eq!(file_label("file:///home/me/data/pins.json"), "pins.json");
    assert_eq!(file_label("https://h.example/a/b.json?x=1"), "b.json");
    assert_eq!(
        file_label("file:///nix/store/agqfxz7l1lzb33v2gx6hllg22hpw6v64-dir/in-it"),
        "in-it"
    );

    assert_eq!(
        added_identity(&file("file:///dev/null"), "file:///dev/null"),
        "NEW -> file:///dev/null"
    );
    let https = "https://h.example/a/b.json";
    assert_eq!(added_identity(&file(https), https), "NEW -> b.json");
    assert_eq!(short("file:///home/me/data/pins.json"), "pins.json");
    // a tarball's url is still shortened to the directory naming it
    assert_eq!(
        short("https://releases.example/nixos-26.11pre1079315.abcdef1/nixexprs.tar.xz"),
        "nixos-26.11pre1079315"
    );
}
