// SPDX-License-Identifier: EUPL-1.2

use std::collections::{
    BTreeMap,
    HashMap,
};

use super::build_report;
use crate::{
    commands::dedup::model::{
        Entry,
        Identity,
        IdentityKind,
    },
    pins::Side,
    report::{
        FollowKind,
        FollowSuggestions,
    },
    source::id::SourceId,
};

fn entry(path: &[&str], name: &str, rev: &str, dir: Option<&str>) -> Entry {
    Entry {
        path:     path.iter().map(|item| (*item).to_owned()).collect(),
        name:     name.to_owned(),
        side:     Side::Flake,
        identity: Some(Identity {
            kind:  IdentityKind::Rev,
            value: rev.to_owned(),
        }),
        lm:       None,
        dir:      dir.map(str::to_owned),
    }
}

fn suggestions(entries: Vec<Entry>) -> FollowSuggestions {
    let groups = BTreeMap::from([(SourceId::github("o", "u"), entries)]);
    build_report(&groups, &BTreeMap::new(), &HashMap::new()).follows
}

fn expected(kind: FollowKind, rows: &[(&str, &str)]) -> FollowSuggestions {
    let mut follows = FollowSuggestions::default();
    for &(alias, target) in rows {
        follows.suggest(kind, alias, target);
    }
    follows
}

/// a flake in a directory of a source is another flake, so it follows
/// neither the source's top pin nor an auto pin, which is the source's top
#[test]
fn a_flake_in_a_directory_follows_only_its_own_directory() {
    let onto_top = suggestions(vec![
        entry(&[], "u", "1", None),
        entry(&[], "u-sub", "1", Some("sub")),
        entry(&["a"], "utils", "2", None),
        entry(&["b"], "sub2", "3", Some("sub2")),
        entry(&["c"], "insub", "4", Some("sub")),
    ]);
    assert_eq!(
        onto_top,
        expected(FollowKind::Pin, &[("utils", "u"), ("insub", "u-sub")])
    );

    let onto_auto = suggestions(vec![
        entry(&["a"], "utils", "2", None),
        entry(&["b"], "sub2", "3", Some("sub2")),
    ]);
    assert_eq!(onto_auto, expected(FollowKind::Auto, &[("utils", "u")]));

    // a row for `u` would rewire b's flake in sub2 too
    let shared_name = suggestions(vec![
        entry(&["a"], "u", "2", None),
        entry(&["b"], "u", "3", Some("sub2")),
    ]);
    assert_eq!(shared_name, FollowSuggestions::default());
}
