// SPDX-License-Identifier: EUPL-1.2

use super::{
    CompareJob,
    CompareSource,
};
use crate::{
    lock::LockedNode,
    source::Source,
};

fn git_node(url: &str, rev: &str) -> LockedNode {
    LockedNode::from_value(serde_json::json!({
        "type": "git",
        "url": url,
        "rev": rev,
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    }))
    .unwrap()
}

/// a git url is compared where it is, as written: a path, or a host's
/// paths, can tell case apart, so a lowercased one may be no repo at all
#[test]
fn a_git_url_is_compared_as_written() {
    let url = "file:///scratch/MiXed/Repo";
    let base = git_node(&format!("{url}?ref=main"), &"1".repeat(40));
    let head = git_node(url, &"2".repeat(40));
    let locked = CompareJob::from_locked(&base, &head).unwrap();
    assert_eq!(locked.source, CompareSource::Git {
        url: url.to_owned(),
    });

    let source = format!("git+{url}").parse::<Source>().unwrap();
    let written = CompareJob::from_source(&source, &"1".repeat(40), &"2".repeat(40)).unwrap();
    assert_eq!(written.source, CompareSource::Git {
        url: url.to_owned(),
    });
}
