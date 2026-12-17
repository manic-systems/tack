// SPDX-License-Identifier: EUPL-1.2

use std::{
    ffi::OsStr,
    fs,
    io,
    path::Path,
};

use misstep::{
    Result,
    ResultExt as _,
};

use crate::{
    error::user_bail,
    lock::{
        LockFile,
        LockedNode,
    },
    pins::{
        PinType,
        PinsDoc,
    },
    project::{
        self,
        Project,
    },
};

pub const RESOLVER_NIX: &str = include_str!("../.tack/default.nix");
pub const MARKER: &str = "# tack-managed resolver.";
const FEATURES_PREFIX: &str = "# tack-resolver:";

pub const PATCHED: &str = "patched";
pub const PATCHED_DIFF: &str = "patchedDiff";
pub const TAG: &str = "tag";
pub const VERSION: &str = "version";
pub const SIGNED: &str = "signedBy";
pub const GROUPS: &str = "groups";
pub const ARCHIVE: &str = "archive";
pub const DEFAULT_TYPE: &str = "defaultType";
pub const NESTED_GROUPS: &str = "nestedGroups";
pub const TOP_FOLLOWS: &str = "topFollows";
pub const PUBLIC: &str = "public";
pub const FLAKE_INPUTS: &str = "flakeInputs";
pub const TACK_FOLLOWS: &str = "tackFollows";
/// a root pin locked as nix's `file` type, which an older resolver refuses
/// as an unknown lock type
pub const FILE_TYPE: &str = "fileType";

/// lock features an older resolver can safely ignore
const OPTIONAL: [&str; 4] = [PATCHED_DIFF, ARCHIVE, PUBLIC, TACK_FOLLOWS];

fn declared(resolver: &str) -> Vec<&str> {
    resolver
        .lines()
        .filter_map(|line| line.strip_prefix(FEATURES_PREFIX))
        .flat_map(str::split_whitespace)
        .collect()
}

/// any follows path may walk into an upstream's tack pins, so this names the
/// one that most surely does: a `tack:` segment, then any scoped one, which
/// older resolvers can't read, then a bare path
fn walking_follow<'a>(
    follows: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Option<&'a str> {
    let surety = |target: &str| {
        let scoped = |side: &str| target.split('/').skip(1).any(|seg| seg.starts_with(side));
        if scoped("tack:") {
            0_u8
        } else if scoped("flake:") {
            1
        } else {
            2
        }
    };
    follows
        .into_iter()
        .filter(|&(_, target)| target.contains('/'))
        .min_by_key(|&(_, target)| surety(target))
        .map(|(name, _)| name.as_str())
}

/// [`ensure`] the features `pins` and `lock` use, as they will be saved, so
/// a command checks before it writes either
pub fn ensure_lock(project: &Project, pins: &PinsDoc, lock: &LockFile) -> Result<()> {
    let groups = pins.groups()?;
    let inputs = pins.inputs()?;
    let top_follows = pins.top_follows()?;
    let all_follows = pins.all_follows()?;
    let walks = walking_follow(
        top_follows
            .iter()
            .chain(inputs.iter().flat_map(|input| {
                input
                    .follows
                    .values()
                    .map(move |target| (&input.name, target))
            }))
            .chain(&all_follows),
    )
    .map(|name| (name, TACK_FOLLOWS));
    let grouped = inputs
        .iter()
        .filter(|input| {
            input
                .group
                .as_deref()
                .is_some_and(|group| groups.contains_key(group))
        })
        .map(|input| (input.name.as_str(), GROUPS));
    let needs = lock
        .keys()
        .flat_map(|name| {
            let patched = lock.patched(name);
            [
                (patched.is_some(), PATCHED),
                (
                    patched.is_some_and(|tree| tree.diff.is_some()),
                    PATCHED_DIFF,
                ),
                (lock.tag(name).is_some(), TAG),
                (lock.version(name).is_some(), VERSION),
                (lock.signed_by(name).is_some(), SIGNED),
                (
                    lock.get(name).and_then(LockedNode::archive).is_some(),
                    ARCHIVE,
                ),
                (lock.get(name).is_some_and(LockedNode::is_public), PUBLIC),
                (
                    matches!(lock.get(name), Some(&LockedNode::File { .. })),
                    FILE_TYPE,
                ),
            ]
            .into_iter()
            .filter(|&(used, _)| used)
            .map(move |(_, feature)| (name.as_str(), feature))
        })
        .chain(grouped)
        .chain((pins.default_type()? != PinType::Flake).then_some(("[tack] type", DEFAULT_TYPE)))
        .chain(pins.nested_pin().map(|pin| (pin, NESTED_GROUPS)))
        .chain(
            top_follows
                .keys()
                .next()
                .map(|name| (name.as_str(), TOP_FOLLOWS)),
        )
        .chain(flake_wires_inputs(project).then_some(("flake.nix", FLAKE_INPUTS)))
        .chain(walks)
        .collect::<Vec<_>>();
    ensure(project, &needs)
}

fn flake_wires_inputs(project: &Project) -> bool {
    let dir = project.dir();
    let root = if dir.file_name() == Some(OsStr::new(".tack")) {
        let Some(parent) = dir.parent() else {
            return false;
        };
        parent
    } else {
        dir
    };
    fs::read_to_string(root.join("flake.nix")).is_ok_and(|text| {
        text.lines().any(|line| {
            line.split_once('#')
                .map_or(line, |(code, _)| code)
                .contains("flakeInputs")
        })
    })
}

/// refuses, naming them, the features in `needs` the project's resolver
/// lacks, but for those it can ignore. tack never rewrites the resolver
/// itself, as a managed one may be pinned by a flake or reviewed: only
/// `tack init` writes it
pub fn ensure(project: &Project, needs: &[(&str, &'static str)]) -> Result<()> {
    if needs.is_empty() {
        return Ok(());
    }
    let path = project.resolver_path();
    let Ok(current) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let known = declared(&current);
    let mut required = Vec::new();
    for &(pin, feature) in needs {
        let said = format!("'{pin}' uses {feature}");
        if !known.contains(&feature) && !OPTIONAL.contains(&feature) && !required.contains(&said) {
            required.push(said);
        }
    }
    if required.is_empty() {
        return Ok(());
    }
    let features = required.join(", ");
    if current.contains(MARKER) {
        user_bail!(
            "resolver at {} predates features this needs ({features}); run `tack init --resolver` \
             to update it, then run this again",
            path.display()
        );
    }
    user_bail!(
        "resolver at {} does not support features this needs ({features}); update it to support \
         them and list them on its `{FEATURES_PREFIX}` line, or replace it with `tack init \
         --resolver --force`, then run this again",
        path.display()
    );
}

const OUT_LINKS: [&str; 2] = ["/patched", "/patched-*"];

/// keeps the links `nix-build .tack -A _patched -o .tack/patched` leaves out
/// of git, leaving any other ignore rules alone
pub fn ignore_out_links(dir: &Path) -> Result<()> {
    let path = dir.join(".gitignore");
    let current = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("read {}", path.display()))
                .erase();
        },
    };
    let missing = OUT_LINKS
        .into_iter()
        .filter(|rule| !current.lines().any(|line| line.trim() == *rule))
        .flat_map(|rule| [rule, "\n"])
        .collect::<String>();
    if missing.is_empty() {
        return Ok(());
    }
    let separator = if current.is_empty() || current.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    project::write_atomic(&path, format!("{current}{separator}{missing}"))
}

#[cfg(test)]
#[path = "resolver_tests.rs"]
mod tests;
