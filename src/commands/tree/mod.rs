// SPDX-License-Identifier: EUPL-1.2

mod view;

use std::{
    collections::{
        BTreeMap,
        BTreeSet,
        HashSet,
    },
    path::Path,
};

use misstep::{
    Result,
    ResultExt as _,
};

use super::{
    Selection,
    local::{
        self,
        PinSource,
    },
    select,
};
use crate::{
    dispatcher,
    fetch,
    lock::{
        FlakeInputRef,
        FlakeLock,
        LockFile,
        LockedNode,
        PlaceBase,
    },
    pins::{
        self,
        PinType,
        Side,
    },
    project::Project,
    report::{
        LockedSource,
        PinLock,
        PinTree,
        TreeInput,
        TreeReport,
        TreeTarget,
    },
};

const TREE_IN_FLIGHT: usize = 16;
/// real locks nest a handful of levels, so this only stops hostile chains
/// before the recursive walk and view exhaust a worker's stack
pub(super) const MAX_DEPTH: usize = 64;

pub fn tree(project: &Project, selection: Selection<'_>) -> Result<TreeReport> {
    let doc = project.load_pins()?;
    let all = doc.inputs()?;
    let all_follow = doc.all_follows()?;
    let omit_inputs = doc.omit_inputs()?;
    let lock = project.load_lock()?;
    let selected = select(&doc, &all, selection)?;
    let trees = dispatcher::ordered(selected, TREE_IN_FLIGHT, |_, input| {
        pin_tree(input, &all_follow, &omit_inputs, &lock, project.dir())
    });

    let mut warnings = Vec::new();
    let pins = trees
        .into_iter()
        .map(|(pin, pin_warnings)| {
            warnings.extend(pin_warnings);
            pin
        })
        .collect::<Vec<_>>();
    let top_follows = if selection.is_everything() {
        doc.top_follows()?.clone()
    } else {
        BTreeMap::new()
    };
    Ok(TreeReport {
        pins,
        warnings,
        top_follows,
    })
}

pub fn tree_cli(project: &Project, selection: Selection<'_>) -> Result<()> {
    view::print(&tree(project, selection)?);
    Ok(())
}

fn pin_tree(
    input: &pins::Input,
    all_follow: &BTreeMap<String, String>,
    omit_inputs: &BTreeSet<String>,
    lock: &LockFile,
    tack_dir: &Path,
) -> (PinTree, Vec<String>) {
    let locked = lock.get(&input.name);
    let mut tree = PinTree {
        name:   input.name.clone(),
        group:  input.group.clone(),
        lock:   match (locked, lock.unknown_type(&input.name)) {
            (Some(found), _) => {
                let dir = found.dir().or(input.dir.as_deref());
                PinLock::Locked(LockedSource::in_dir(found, dir))
            },
            (None, Some(kind)) => PinLock::Unknown(kind.to_owned()),
            (None, None) => PinLock::Missing,
        },
        inputs: Vec::new(),
    };
    let Some(node) = locked else {
        return (tree, Vec::new());
    };
    if input.pin_type != PinType::Flake {
        return (tree, Vec::new());
    }
    let path = input.dir.as_deref().map_or_else(
        || "flake.lock".to_owned(),
        |subdir| format!("{subdir}/flake.lock"),
    );
    let located = local::locate(input, node, lock, tack_dir);
    let mut warnings = Vec::new();
    if let Some(unbuilt) = located.unbuilt {
        warnings.push(format!(
            "{}: {unbuilt}, so this shows its unpatched flake.lock",
            input.name
        ));
    }
    let parsed = match located.source {
        PinSource::Local(root) => {
            fetch::read_in_tree(&root, &path)
                .with_context(|| format!("read {path} in {}", root.display()))
                .erase()
        },
        PinSource::Locked(locked_node) => fetch::locked_file(locked_node, &path),
    }
    .and_then(|raw| {
        raw.map(|body| {
            FlakeLock::parse(&body)
                .with_context(|| format!("parse {path}"))
                .erase()
        })
        .transpose()
    });
    let flake_lock = match parsed {
        Ok(Some(flake_lock)) => flake_lock,
        Ok(None) => return (tree, warnings),
        Err(err) => {
            warnings.push(format!(
                "{}: could not read its flake.lock: {}",
                input.name,
                fetch::report_line(&err)
            ));
            return (tree, warnings);
        },
    };

    let wiring = Wiring::for_pin(input, all_follow, omit_inputs);
    let mut walk = Walk::new(&flake_lock, wiring);
    walk.owner_dir = input.dir.as_deref().unwrap_or_default();
    tree.inputs = walk.inputs(flake_lock.root(), 0);
    warnings.extend(
        walk.escapes
            .iter()
            .map(|escape| format!("{}: {escape}", input.name)),
    );
    if walk.truncated {
        warnings.push(format!(
            "{}: flake.lock nests inputs deeper than {MAX_DEPTH} levels, deeper ones are not shown",
            input.name
        ));
    }
    (tree, warnings)
}

/// the resolver applies a pin's own follows on its first level only, and
/// `[all_follow]` and omits at every depth, but for a rule onto the pin
/// itself on its first level
struct Wiring<'a> {
    first:         BTreeMap<&'a str, &'a str>,
    deeper:        BTreeMap<&'a str, &'a str>,
    omitted:       BTreeSet<String>,
    kept:          &'a BTreeSet<String>,
    /// first-level inputs other pins follow into, which an omit can't drop
    self_followed: BTreeSet<&'a str>,
}

impl<'a> Wiring<'a> {
    fn for_pin(
        input: &'a pins::Input,
        all_follow: &'a BTreeMap<String, String>,
        omit_inputs: &BTreeSet<String>,
    ) -> Self {
        let into_self = format!("{}/", input.name);
        let mut first = BTreeMap::new();
        let mut deeper = BTreeMap::new();
        let mut self_followed = BTreeSet::new();
        for (alias, target) in all_follow {
            let Some(name) = pins::rule_name(alias, Side::Flake) else {
                continue;
            };
            if target.starts_with(&into_self) {
                self_followed.insert(name);
            }
            if pins::rules_match(&input.excludes, Side::Flake, name) {
                continue;
            }
            deeper.insert(name, target.as_str());
            // a rule onto a path resolves its target without the rule, so it
            // rewires that path's own inputs too
            if *target != input.name {
                first.insert(name, target.as_str());
            }
        }
        for (alias, target) in &input.follows {
            if let Some(name) = pins::rule_name(alias, Side::Flake) {
                first.insert(name, target.as_str());
            }
        }
        Self {
            first,
            deeper,
            omitted: omit_inputs.union(&input.omit_inputs).cloned().collect(),
            kept: &input.keep_inputs,
            self_followed,
        }
    }

    fn omits(&self, input: &str, depth: usize) -> bool {
        !(depth == 0 && self.self_followed.contains(input))
            && pins::rules_match(&self.omitted, Side::Flake, input)
            && !pins::rules_match(self.kept, Side::Flake, input)
    }

    fn target(&self, input: &str, depth: usize) -> Option<&'a str> {
        let level = if depth == 0 {
            &self.first
        } else {
            &self.deeper
        };
        level.get(input).copied()
    }
}

/// where a follows path leads
enum Reached<'a> {
    Node(&'a str),
    /// a pin, or an input of one, a follow rule rewired a step to
    Pin(String),
    Omitted,
}

struct Walk<'a> {
    flake_lock: &'a FlakeLock,
    wiring:     Wiring<'a>,
    /// below the first level every node sees the same follows, so listing a
    /// node's inputs once is exact, and a lock sharing nodes between many
    /// parents stays linear instead of exponential
    expanded:   HashSet<&'a str>,
    truncated:  bool,
    /// the dir of the flake owning the lock, in its source
    owner_dir:  &'a str,
    /// relative `path` nodes that leave their flake's source, which the
    /// resolver refuses
    escapes:    Vec<String>,
}

impl<'a> Walk<'a> {
    fn new(flake_lock: &'a FlakeLock, wiring: Wiring<'a>) -> Self {
        Self {
            flake_lock,
            wiring,
            expanded: HashSet::from([flake_lock.root()]),
            truncated: false,
            owner_dir: "",
            escapes: Vec::new(),
        }
    }

    /// a node's source, a relative `path` one where the resolver finds it:
    /// in the flake owning the lock, as a path from that flake's dir, or in
    /// the source of the node it is a path in
    fn source(&mut self, node: &str, locked: &LockedNode) -> LockedSource {
        let Some(place) = self.flake_lock.relative_place(node, self.owner_dir) else {
            return LockedSource::from(locked);
        };
        let Some(parts) = place.parts else {
            let shown = LockedSource::from(locked);
            self.escapes.push(format!(
                "flake.lock node '{node}' is {}, which leaves the source of the flake holding it, \
                 so the resolver refuses it",
                shown.url
            ));
            return shown;
        };
        match place.base {
            PlaceBase::Owner => {
                LockedSource {
                    url: format!("path:{}", relative_path(self.owner_dir, &parts)),
                    ..LockedSource::from(locked)
                }
            },
            PlaceBase::Node(parent) => {
                let Some(in_source) = self.flake_lock.locked(parent) else {
                    return LockedSource::from(locked);
                };
                let dir = parts.join("/");
                LockedSource::in_dir(in_source, (!dir.is_empty()).then_some(dir.as_str()))
            },
        }
    }

    fn inputs(&mut self, node: &str, depth: usize) -> Vec<TreeInput> {
        let flake_lock = self.flake_lock;
        flake_lock
            .inputs(node)
            .filter_map(|(name, input)| {
                let target = if let Some(pin) = self.wiring.target(name, depth) {
                    TreeTarget::FollowsPin(pin.to_owned())
                } else if flake_lock.ref_is_placeholder(input) {
                    return None;
                } else if self.wiring.omits(name, depth) {
                    TreeTarget::Omitted
                } else {
                    match *input {
                        FlakeInputRef::Follows(ref path) => {
                            match self.follow(path, 0) {
                                Some(Reached::Pin(pin)) => TreeTarget::FollowsPin(pin),
                                Some(Reached::Omitted) => TreeTarget::Omitted,
                                Some(Reached::Node(_)) | None => {
                                    TreeTarget::FollowsInput(path.clone())
                                },
                            }
                        },
                        FlakeInputRef::Node(ref child) => self.node(child, depth + 1)?,
                    }
                };
                Some(TreeInput {
                    name: name.to_owned(),
                    target,
                })
            })
            .collect()
    }

    /// where a lock follows path leads once the pin's wiring applies: as in
    /// the resolver, it starts at the root's inputs as wired at the first
    /// level, then each step takes the wired input of where it got to.
    /// [`None`] at a dead end, a placeholder, or a loop of follows paths
    fn follow(&self, path: &[String], hops: usize) -> Option<Reached<'a>> {
        if hops > MAX_DEPTH {
            return None;
        }
        let flake_lock = self.flake_lock;
        let mut at = Reached::Node(flake_lock.root());
        for (depth, step) in path.iter().enumerate() {
            let node = match at {
                Reached::Node(node) => node,
                Reached::Pin(pin) => {
                    return Some(Reached::Pin(format!("{pin}/{}", path[depth..].join("/"))));
                },
                Reached::Omitted => return None,
            };
            if let Some(pin) = self.wiring.target(step, depth) {
                at = Reached::Pin(pin.to_owned());
                continue;
            }
            let (_, input) = flake_lock.inputs(node).find(|&(name, _)| name == step)?;
            if flake_lock.ref_is_placeholder(input) {
                return None;
            }
            at = if self.wiring.omits(step, depth) {
                Reached::Omitted
            } else {
                match *input {
                    FlakeInputRef::Follows(ref nested) => self.follow(nested, hops + 1)?,
                    FlakeInputRef::Node(ref child) => Reached::Node(child),
                }
            };
        }
        Some(at)
    }

    fn node(&mut self, node: &'a str, depth: usize) -> Option<TreeTarget> {
        let Some(locked) = self.flake_lock.locked(node) else {
            let kind = self.flake_lock.unknown_type(node)?;
            return Some(TreeTarget::Unknown(kind.to_owned()));
        };
        let source = self.source(node, locked);
        if !self.expanded.insert(node) {
            return Some(TreeTarget::Repeated(source));
        }
        let inputs = if depth < MAX_DEPTH {
            self.inputs(node, depth)
        } else {
            self.truncated = true;
            Vec::new()
        };
        Some(TreeTarget::Locked { source, inputs })
    }
}

/// `to`, parts from a source's top, as a path from `from`, a dir in it
fn relative_path(from_dir: &str, to: &[String]) -> String {
    let from = from_dir
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>();
    let shared = from
        .iter()
        .zip(to)
        .take_while(|&(here, there)| *here == there.as_str())
        .count();
    let mut steps = vec![".."; from.len() - shared];
    steps.extend(to[shared..].iter().map(String::as_str));
    match steps.first() {
        None => ".".to_owned(),
        Some(&"..") => steps.join("/"),
        Some(_) => format!("./{}", steps.join("/")),
    }
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
