// SPDX-License-Identifier: EUPL-1.2

use std::collections::{
    BTreeMap,
    BTreeSet,
    HashMap,
};

use super::{
    compare::{
        classify,
        comparator,
        entry_value,
        group_diverges,
        rev_last_modified,
    },
    model::Entry,
};
use crate::{
    fetch::CompareStatus,
    report::{
        DedupGroup,
        DedupReport,
        FollowKind,
        FollowSuggestions,
        NameSources,
        RevGroup,
    },
    source::id::SourceId,
};

type SourcesByRev<'a> = BTreeMap<&'a str, BTreeMap<&'a str, Vec<Vec<String>>>>;

fn group_sources_by_rev(entries: &[Entry]) -> SourcesByRev<'_> {
    let mut by_rev = BTreeMap::<&str, BTreeMap<&str, Vec<Vec<String>>>>::new();
    for entry in entries {
        let names = by_rev.entry(entry_value(entry)).or_default();
        names
            .entry(entry.name.as_str())
            .or_default()
            .push(entry.path.clone());
    }
    by_rev
}

/// the names a project's pins and top-level follows hold, each with the
/// source it holds, [`None`] where that can't be told
pub(super) type TakenNames = BTreeMap<String, Option<SourceId>>;

pub(super) fn build_report(
    groups: &BTreeMap<SourceId, Vec<Entry>>,
    all_follow: &BTreeMap<String, String>,
    taken: &TakenNames,
    compares: &HashMap<SourceId, HashMap<String, CompareStatus>>,
) -> DedupReport {
    let mut follows = FollowSuggestions::default();
    let mut report_groups = Vec::<DedupGroup>::new();
    // an auto pin suggested for one group takes its name from the others
    let mut claimed = taken.clone();

    for (id, entries) in groups {
        if !group_diverges(entries) {
            continue;
        }

        let by_rev = group_sources_by_rev(entries);
        let comp = comparator(entries);
        let lm_of = rev_last_modified(entries);
        let revs = by_rev
            .into_iter()
            .map(|(rev, name_map)| {
                let name_sources = name_map
                    .into_iter()
                    .map(|(name, sources)| {
                        NameSources {
                            name: name.to_owned(),
                            sources,
                        }
                    })
                    .collect::<Vec<_>>();
                RevGroup {
                    rev:   rev.to_owned(),
                    mark:  classify(id, rev, comp, &lm_of, compares),
                    names: name_sources,
                }
            })
            .collect::<Vec<_>>();

        suggest_follows(id, entries, all_follow, &mut claimed, &mut follows);

        report_groups.push(DedupGroup {
            id: id.to_string(),
            count: entries.len(),
            revs,
        });
    }

    DedupReport {
        groups: report_groups,
        follows,
    }
}

/// copies follow the top pin of their source, else an auto pin of it
fn suggest_follows(
    id: &SourceId,
    entries: &[Entry],
    all_follow: &BTreeMap<String, String>,
    taken: &mut TakenNames,
    follows: &mut FollowSuggestions,
) {
    let (tops, copies) = entries
        .iter()
        .partition::<Vec<_>, _>(|entry| entry.path.is_empty());
    // a copy can only follow the flake in its own directory of the source,
    // and an `[all_follow]` row matches its name wherever it is an input, so
    // a name copies in two directories share can follow neither
    let mut dirs = BTreeMap::<&str, BTreeSet<Option<&str>>>::new();
    for copy in &copies {
        dirs.entry(copy.name.as_str())
            .or_default()
            .insert(copy.dir.as_deref());
    }
    let in_one_dir = dirs.into_iter().filter_map(|(name, in_dirs)| {
        let mut only = in_dirs.into_iter();
        let dir = only.next()?;
        only.next().is_none().then_some((name, dir))
    });
    if tops.is_empty() {
        // an auto pin is the source's top
        let aliases = in_one_dir
            .filter(|&(_, dir)| dir.is_none())
            .map(|(name, _)| name.to_owned())
            .collect::<BTreeSet<String>>();
        if aliases.iter().all(|alias| all_follow.contains_key(alias)) {
            return;
        }
        let canonical = free_name(id, pick_name(id, &aliases), taken);
        taken.insert(canonical.clone(), Some(id.clone()));
        for alias in &aliases {
            if !all_follow.contains_key(alias) {
                follows.suggest(FollowKind::Auto, alias, &canonical);
            }
        }
        return;
    }
    for (name, dir) in in_one_dir {
        let same_flake = tops
            .iter()
            .filter(|top| top.dir.as_deref() == dir)
            .min_by_key(|top| top.name.as_str());
        if let Some(top) = same_flake
            && !all_follow.contains_key(name)
        {
            follows.suggest(FollowKind::Pin, name, &top.name);
        }
    }
}

/// `name`, or where a pin or follow of another source holds it, the first
/// free one of `<owner>-<name>` and `<name>-2`, `<name>-3`, …, since a row
/// onto a taken name would rewire its followers onto that other source
fn free_name(id: &SourceId, name: String, taken: &TakenNames) -> String {
    let free = |candidate: &String| {
        taken
            .get(candidate)
            .is_none_or(|held| held.as_ref() == Some(id))
    };
    if free(&name) {
        return name;
    }
    let owner = match *id {
        SourceId::Github { ref owner, .. } | SourceId::Gitlab { ref owner, .. } => {
            Some(format!("{}-{name}", owner.replace(['.', '/'], "-")))
        },
        SourceId::Git { .. }
        | SourceId::Tarball { .. }
        | SourceId::Indirect { .. }
        | SourceId::Path { .. } => None,
    };
    owner
        .into_iter()
        // one of as many more names as are taken is free
        .chain((2..=taken.len() + 2).map(|count| format!("{name}-{count}")))
        .find(free)
        .unwrap_or(name)
}

pub(super) fn pick_name(id: &SourceId, aliases: &BTreeSet<String>) -> String {
    if let Some(repo) = id.repo_name() {
        return repo.trim_end_matches(".nix").replace('.', "-");
    }
    aliases
        .iter()
        .min_by_key(|name| (name.len(), name.as_str()))
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "reporting_tests.rs"]
mod tests;
