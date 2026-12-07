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
    build_report(&groups, &BTreeMap::new(), &BTreeMap::new(), &HashMap::new()).follows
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

fn auto_rows(
    groups: Vec<(SourceId, Vec<Entry>)>,
    taken: &[(&str, Option<SourceId>)],
) -> FollowSuggestions {
    let by_source = groups.into_iter().collect::<BTreeMap<_, _>>();
    let held = taken
        .iter()
        .map(|&(name, ref source)| (name.to_owned(), source.clone()))
        .collect();
    build_report(&by_source, &BTreeMap::new(), &held, &HashMap::new()).follows
}

fn copies_named(name: &str) -> Vec<Entry> {
    vec![
        entry(&["a"], name, "1", None),
        entry(&["b"], name, "2", None),
    ]
}

/// an auto pin is never suggested onto a name a pin or a top-level follow
/// of another source holds, which would rewire its followers onto that
/// source, nor onto the name another group's auto pin takes
#[test]
fn auto_pins_take_no_name_another_source_holds() {
    let ours = SourceId::github("o", "u");
    let other = Some(SourceId::github("x", "u"));

    let held_by_pin = auto_rows(vec![(ours.clone(), copies_named("utils"))], &[(
        "u",
        other.clone(),
    )]);
    assert_eq!(held_by_pin, expected(FollowKind::Auto, &[("utils", "o-u")]));

    let held_by_follow = auto_rows(vec![(ours.clone(), copies_named("utils"))], &[
        ("u", None),
        ("o-u", other),
    ]);
    assert_eq!(
        held_by_follow,
        expected(FollowKind::Auto, &[("utils", "u-2")])
    );

    let same_source = auto_rows(vec![(ours.clone(), copies_named("utils"))], &[(
        "u",
        Some(ours.clone()),
    )]);
    assert_eq!(same_source, expected(FollowKind::Auto, &[("utils", "u")]));

    let two_groups = auto_rows(
        vec![
            (ours, copies_named("utils")),
            (SourceId::github("p", "u"), copies_named("p-utils")),
        ],
        &[],
    );
    assert_eq!(
        two_groups,
        expected(FollowKind::Auto, &[("utils", "u"), ("p-utils", "p-u")])
    );
}
