// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::{
        BTreeMap,
        BTreeSet,
        HashSet,
    },
    fs,
    io::{
        self,
        ErrorKind,
    },
    mem::discriminant,
    path::Path,
};

use misstep::ResultExt as _;
use serde::{
    Deserialize,
    Serialize,
};

use super::{
    super::local::{
        self,
        PinSource,
    },
    scan::{
        FlakeVisit,
        FollowPolicy,
        OmitPolicy,
        walk_flake_lock,
    },
};
use crate::{
    dispatcher,
    fetch::{
        self,
        CompareStatus,
        compare_planner::CompareSession,
    },
    history::HistoryStore,
    lock::{
        self,
        LockedNode,
    },
    pins::{
        self,
        PinType,
    },
    project::{
        Project,
        write_atomic,
    },
    render::printable,
    scan_diagnostic::{
        ScanDiagnostic,
        ScanFile,
    },
    source::id::SourceId,
};

const AUTO_DEDUP_SCAN_IN_FLIGHT: usize = 16;

#[derive(Default)]
pub struct AutoDedupReport {
    pub changed:               bool,
    pub scan_diagnostics:      BTreeSet<ScanDiagnostic>,
    pub surfaced_fetch_causes: BTreeSet<String>,
    pub unseeded:              Vec<String>,
}

struct AutoFollowAliases {
    targets_by_alias: BTreeMap<String, String>,
}

impl AutoFollowAliases {
    fn from_inputs(inputs: &[pins::Input], all_follow: &BTreeMap<String, String>) -> Self {
        let input_names = inputs
            .iter()
            .map(|i| i.name.as_str())
            .collect::<HashSet<&str>>();

        Self {
            targets_by_alias: all_follow
                .iter()
                .filter(|&(_, target)| {
                    !input_names.contains(target.as_str()) && !target.contains('/')
                })
                .filter_map(|(alias, target)| {
                    Some((
                        pins::rule_name(alias, pins::Side::Flake)?.to_owned(),
                        target.clone(),
                    ))
                })
                .collect(),
        }
    }

    fn is_empty(&self) -> bool {
        self.targets_by_alias.is_empty()
    }

    fn target_for(&self, alias: &str) -> Option<&String> {
        self.targets_by_alias.get(alias)
    }

    fn targets(&self) -> impl Iterator<Item = &String> {
        self.targets_by_alias.values()
    }

    /// aliases for targets not in the lock yet
    fn missing(&self, lock: &lock::LockFile) -> Self {
        Self {
            targets_by_alias: self
                .targets_by_alias
                .iter()
                .filter(|&(_, target)| {
                    lock.get(target).is_none() && !lock.unknown_nodes().any(|name| name == target)
                })
                .map(|(alias, target)| (alias.clone(), target.clone()))
                .collect(),
        }
    }

    fn unobserved<T>(&self, observed: &BTreeMap<String, T>) -> Vec<String> {
        let mut unobserved = BTreeMap::<&str, Vec<String>>::new();
        for (alias, target) in &self.targets_by_alias {
            if !observed.contains_key(target) {
                unobserved
                    .entry(target)
                    .or_default()
                    .push(format!("'{}'", printable(alias)));
            }
        }
        unobserved
            .into_iter()
            .map(|(target, aliases)| {
                format!(
                    "follow target '{}' was not locked, no flake pin locks an input named {}",
                    printable(target),
                    aliases.join(" or "),
                )
            })
            .collect()
    }
}

/// `[all_follow]` targets no flake pin locks, as of each pin's locked rev
#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct SeedMemo {
    targets: BTreeMap<String, String>,
    pins:    BTreeMap<String, String>,
}

impl SeedMemo {
    fn of(missing: &AutoFollowAliases, inputs: &[pins::Input], lock: &lock::LockFile) -> Self {
        let pins = inputs
            .iter()
            .filter(|inp| inp.pin_type == PinType::Flake)
            .filter_map(|inp| {
                let mut identity = lock.get(&inp.name)?.resolved_identity()?.into_string();
                // a patch can change the flake.lock seeding reads
                if let Some(tree) = lock.patched(&inp.name) {
                    identity.push('#');
                    identity.push_str(&tree.nar_hash);
                }
                Some((inp.name.clone(), identity))
            })
            .collect();

        Self {
            targets: missing.targets_by_alias.clone(),
            pins,
        }
    }

    fn load(path: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        write_atomic(path, json).map_err(io::Error::other)
    }

    fn clear(path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

/// synthetic `[all_follow]` targets that `tack update` hasn't locked yet
pub fn pending_targets(
    inputs: &[pins::Input],
    all_follow: &BTreeMap<String, String>,
    lock: &lock::LockFile,
) -> BTreeSet<String> {
    AutoFollowAliases::from_inputs(inputs, all_follow)
        .missing(lock)
        .targets()
        .cloned()
        .collect()
}

#[derive(Clone)]
struct LockObservation {
    last_modified: i64,
    node:          LockedNode,
}

impl From<LockedNode> for LockObservation {
    fn from(node: LockedNode) -> Self {
        let last_modified = node
            .last_modified()
            .and_then(|lm| i64::try_from(lm).ok())
            .unwrap_or(0);
        Self {
            last_modified,
            node,
        }
    }
}

impl LockObservation {
    #[cfg(test)]
    const fn new(last_modified: i64, node: LockedNode) -> Self {
        Self {
            last_modified,
            node,
        }
    }

    fn choose<C>(observations: Vec<Self>, mut compare: C) -> Option<LockedNode>
    where
        C: FnMut(&LockedNode, &LockedNode) -> Option<CompareStatus>,
    {
        let mut iter = observations.into_iter();
        let mut winner = iter.next()?;
        for candidate in iter {
            match compare(&winner.node, &candidate.node) {
                Some(CompareStatus::Ahead) => winner = candidate,
                Some(CompareStatus::Behind | CompareStatus::Identical) => {},
                Some(CompareStatus::Diverged) | None => {
                    if candidate.last_modified > winner.last_modified {
                        winner = candidate;
                    }
                },
            }
        }
        Some(winner.node)
    }
}

#[derive(Default)]
struct ScanBatch {
    observations: Vec<(String, LockObservation)>,
    diagnostics:  BTreeSet<ScanDiagnostic>,
}

pub fn auto_dedup_scoped(
    inputs: &[pins::Input],
    all_follow: &BTreeMap<String, String>,
    lock: &mut lock::LockFile,
    only: &[String],
    project: &Project,
) -> AutoDedupReport {
    let seed_memo = HistoryStore::for_project(project)
        .state_dir()
        .join("unseeded-follows.json");
    auto_dedup_inner(
        inputs,
        all_follow,
        lock,
        Some(only),
        &seed_memo,
        project.dir(),
    )
}

fn auto_dedup_inner(
    inputs: &[pins::Input],
    all_follow: &BTreeMap<String, String>,
    lock: &mut lock::LockFile,
    only: Option<&[String]>,
    seed_memo: &Path,
    tack_dir: &Path,
) -> AutoDedupReport {
    let aliases = AutoFollowAliases::from_inputs(inputs, all_follow);
    let mut valid = inputs
        .iter()
        .map(|i| i.name.clone())
        .collect::<HashSet<String>>();
    valid.extend(aliases.targets().cloned());
    let mut changed = prune_stale_auto_entries(lock, &valid);
    let comparator = CompareSession::new();

    if aliases.is_empty() {
        return AutoDedupReport {
            changed,
            ..AutoDedupReport::default()
        };
    }

    // seed missing targets from every pin, and only refresh locked ones from
    // pins that moved
    let missing = aliases.missing(lock);
    let searched = !missing.is_empty()
        && SeedMemo::load(seed_memo)
            .is_some_and(|memo| memo == SeedMemo::of(&missing, inputs, lock));
    let scan_jobs = inputs
        .iter()
        .filter_map(|inp| {
            let refresh = only.is_none_or(|names| names.contains(&inp.name));
            if refresh {
                Some((inp, &aliases))
            } else {
                (!missing.is_empty() && !searched).then_some((inp, &missing))
            }
        })
        .collect::<Vec<_>>();
    let batches = scan_batches(scan_jobs, lock, tack_dir);
    let mut observations = BTreeMap::<String, Vec<LockObservation>>::new();
    let mut scan_diagnostics = BTreeSet::<ScanDiagnostic>::new();
    for batch in batches {
        scan_diagnostics.extend(batch.diagnostics);
        for (target, observation) in batch.observations {
            observations.entry(target).or_default().push(observation);
        }
    }

    let mut unseeded = if scan_diagnostics.is_empty() {
        missing.unobserved(&observations)
    } else {
        Vec::new()
    };

    for (target, mut obs) in observations {
        if lock.patched(&target).is_some() || lock.unknown_nodes().any(|name| name == target) {
            continue;
        }
        if let Some(current) = lock.get(&target) {
            obs.insert(0, LockObservation::from(current.clone()));
        }
        restrict_to_seed_identity(&mut obs);
        if let Some(winner) = LockObservation::choose(obs, |base, head| {
            comparator.compare_locked_nodes(base, head)
        }) && lock.get(&target) != Some(&winner)
        {
            lock.insert(target, winner);
            changed = true;
        }
    }

    if !searched && scan_diagnostics.is_empty() {
        let still_missing = aliases.missing(lock);
        let recorded = if still_missing.is_empty() {
            SeedMemo::clear(seed_memo)
        } else {
            SeedMemo::of(&still_missing, inputs, lock).save(seed_memo)
        };
        if let Err(err) = recorded {
            unseeded.push(format!(
                "could not record unseeded follow targets in {}: {err}",
                seed_memo.display()
            ));
        }
    }

    AutoDedupReport {
        changed,
        scan_diagnostics,
        surfaced_fetch_causes: comparator.into_surfaced(),
        unseeded,
    }
}

fn scan_batches(
    jobs: Vec<(&pins::Input, &AutoFollowAliases)>,
    lock: &lock::LockFile,
    tack_dir: &Path,
) -> Vec<ScanBatch> {
    let scan_jobs = jobs
        .into_iter()
        .filter(|&(inp, _)| inp.pin_type == PinType::Flake)
        .collect::<Vec<_>>();
    dispatcher::ordered(
        scan_jobs,
        AUTO_DEDUP_SCAN_IN_FLIGHT,
        |_, (input, aliases)| scan_input(input, aliases, lock, tack_dir),
    )
    .into_iter()
    .flatten()
    .collect::<Vec<ScanBatch>>()
}

fn scan_input(
    input: &pins::Input,
    aliases: &AutoFollowAliases,
    lock: &lock::LockFile,
    tack_dir: &Path,
) -> Option<ScanBatch> {
    let node = lock.get(&input.name)?;
    let path = vec![input.name.clone()];
    let mut batch = ScanBatch::default();
    // the resolver reads the flake in the pin's `dir`, not the source's top
    let file = input.dir.as_deref().map_or_else(
        || ScanFile::FlakeLock.as_path().to_owned(),
        |subdir| format!("{subdir}/{}", ScanFile::FlakeLock.as_path()),
    );
    // update reports a patched tree it couldn't build, so an unpatched read
    // needs no warning here
    let read = match local::locate(input, node, lock, tack_dir).source {
        PinSource::Local(root) => {
            fetch::read_in_tree(&root, &file)
                .with_context(|| format!("read {file} in {}", root.display()))
                .erase()
        },
        PinSource::Locked(&(LockedNode::Path { .. } | LockedNode::Indirect { .. })) => return None,
        PinSource::Locked(locked) => fetch::locked_scan_file(locked, &file),
    };
    let raw_body = match read {
        Ok(Some(raw)) => raw,
        Ok(None) => return None,
        Err(err) => {
            batch.diagnostics.insert(ScanDiagnostic::fetch(
                &path,
                ScanFile::FlakeLock,
                fetch::report_line(&err),
            ));
            return Some(batch);
        },
    };
    let parsed = match lock::FlakeLock::parse(&raw_body) {
        Ok(parsed) => parsed,
        Err(err) => {
            batch
                .diagnostics
                .insert(ScanDiagnostic::parse(&path, ScanFile::FlakeLock, err));
            return Some(batch);
        },
    };
    let Some(root) = parsed.root_node() else {
        batch.diagnostics.insert(ScanDiagnostic::parse(
            &path,
            ScanFile::FlakeLock,
            format!("flake lock root node '{}' does not exist", parsed.root()),
        ));
        return Some(batch);
    };
    // an omitted input can still be a follow target the resolver needs locked
    let (omit, follow) = (OmitPolicy::default(), FollowPolicy::default());
    walk_flake_lock(&parsed, root, &path, &omit, &follow, |visit| {
        match visit {
            FlakeVisit::Locked { name, locked, .. } => {
                // an auto pin is the source's top, which a flake in a
                // directory of it isn't
                // and a relative path is a directory of this flake, which
                // the auto pin would read from the project's `.tack`
                if locked.dir().is_none()
                    && !locked.is_relative_path()
                    && let Some(target) = aliases.target_for(name)
                {
                    batch
                        .observations
                        .push((target.clone(), LockObservation::from(locked.clone())));
                }
            },
            FlakeVisit::Unresolved(err) => {
                batch
                    .diagnostics
                    .insert(ScanDiagnostic::parse(&path, ScanFile::FlakeLock, err));
            },
            FlakeVisit::Followed { .. } | FlakeVisit::TooDeep => {},
        }
    });
    Some(batch)
}

/// the observations of the first's source, as its kind locks it, and in its
/// directory: a flake in another directory of a source is another flake,
/// so not a copy of it
fn restrict_to_seed_identity(observations: &mut Vec<LockObservation>) {
    let Some(seed) = observations.first() else {
        return;
    };
    let reference_id = SourceId::from_locked(&seed.node);
    let reference_kind = discriminant(&seed.node);
    let reference_dir = seed.node.dir().map(str::to_owned);
    observations.retain(|obs| {
        discriminant(&obs.node) == reference_kind
            && SourceId::from_locked(&obs.node) == reference_id
            && obs.node.dir() == reference_dir.as_deref()
    });
}

fn prune_stale_auto_entries(lock: &mut lock::LockFile, valid: &HashSet<String>) -> bool {
    let stale = lock
        .keys()
        .filter(|key| !valid.contains(key.as_str()))
        .cloned()
        .collect::<Vec<String>>();
    for key in &stale {
        lock.remove(key);
    }
    !stale.is_empty()
}

#[cfg(test)]
#[path = "auto_tests.rs"]
mod tests;
