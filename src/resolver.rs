// SPDX-License-Identifier: EUPL-1.2

use std::{
    cmp::Ordering,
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
    pins::PinType,
    project::{
        self,
        Project,
    },
};

pub const RESOLVER_NIX: &str = include_str!("../.tack/default.nix");
pub const MARKER: &str = "# tack-managed resolver.";
pub const TACK_VERSION: &str = env!("CARGO_PKG_VERSION");
const VERSION_LINE: &str = "# tack-version:";
const FEATURES_PREFIX: &str = "# tack-resolver:";

pub fn current_resolver() -> String {
    let versioned = format!("{VERSION_LINE} {TACK_VERSION}\n");
    let mut out = String::with_capacity(RESOLVER_NIX.len());
    let mut replaced = false;
    for line in RESOLVER_NIX.lines() {
        if !replaced && line.starts_with(VERSION_LINE) {
            out.push_str(&versioned);
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub fn resolver_version(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|line| line.strip_prefix(VERSION_LINE))
        .map(str::trim)
        .filter(|version| !version.is_empty())
}

pub fn compare_versions(left: &str, right: &str) -> Ordering {
    let numeric = |text: &str| {
        text.split(['.', '-', '+'])
            .map(|part| {
                part.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect::<Vec<_>>()
    };
    let (lhs, rhs) = (numeric(left), numeric(right));
    for index in 0..lhs.len().max(rhs.len()) {
        let ordering = lhs
            .get(index)
            .unwrap_or(&0)
            .cmp(rhs.get(index).unwrap_or(&0));
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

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

/// lock features an older resolver can safely ignore
const OPTIONAL: [&str; 3] = [PATCHED_DIFF, ARCHIVE, PUBLIC];

fn declared(resolver: &str) -> Vec<&str> {
    resolver
        .lines()
        .filter_map(|line| line.strip_prefix(FEATURES_PREFIX))
        .flat_map(str::split_whitespace)
        .collect()
}

pub fn ensure_lock(project: &Project, lock: &LockFile) -> Result<()> {
    let pins = project.load_pins()?;
    let groups = pins.groups()?;
    let inputs = pins.inputs()?;
    let top_follows = pins.top_follows()?;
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

pub fn ensure(project: &Project, needs: &[(&str, &'static str)]) -> Result<()> {
    if needs.is_empty() {
        return Ok(());
    }
    let path = project.resolver_path();
    let Ok(current) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let known = declared(&current);
    let missing = needs
        .iter()
        .filter(|&&(_, feature)| !known.contains(&feature))
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(());
    }
    let describe = |features: &[&(&str, &str)]| {
        features
            .iter()
            .map(|&&(pin, feature)| format!("'{pin}' uses {feature}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if current.contains(MARKER) {
        project::write_atomic(&path, current_resolver())?;
        ignore_out_links(project.dir())?;
        eprintln!(
            "tack: refreshed resolver at {} to support {}",
            path.display(),
            describe(&missing)
        );
        return Ok(());
    }
    let required = missing
        .into_iter()
        .filter(|&&(_, feature)| !OPTIONAL.contains(&feature))
        .collect::<Vec<_>>();
    if required.is_empty() {
        return Ok(());
    }
    user_bail!(
        "resolver at {} does not support features ({}). update it to support them, then list them \
         on its `{FEATURES_PREFIX}` line",
        path.display(),
        describe(&required)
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
