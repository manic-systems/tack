// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::BTreeMap,
    path::Path,
    process::Command,
    result::Result as StdResult,
};

use misstep::{
    Result,
    ResultExt as _,
    bail,
};
use serde::Deserialize;

use crate::{
    fetch,
    pins::{
        self,
        AddInputOpts,
        PinType,
        PinsDoc,
    },
    render,
    source::{
        FlakeQuery,
        Source,
    },
};

/// `starter` with the inputs of the flake at `flake_path` imported, and how
/// many it imported; it writes nothing, so a convert that fails part way
/// leaves no file behind
pub(super) fn convert(starter: &str, flake_path: &Path) -> Result<(PinsDoc, usize)> {
    import(starter, eval_inputs(flake_path)?)
}

fn import(starter: &str, inputs: BTreeMap<String, FlakeInput>) -> Result<(PinsDoc, usize)> {
    let mut doc = PinsDoc::parse(starter)?;
    let mut added = 0;
    let mut pending = Vec::new();
    for (name, input) in inputs {
        if pins::is_reserved(&name) {
            note(&format!("input '{name}' is reserved by tack, skipped"));
            continue;
        }
        if !pins::is_plain_name(&name) {
            note(&format!("input '{name}' can't be a pin name, skipped"));
            continue;
        }
        if doc.has_input(&name) {
            note(&format!("input '{name}' already in pins.toml, skipped"));
            continue;
        }
        let Some(written) = input.url.as_deref() else {
            match input.follows {
                Some(target) if !target.is_empty() => pending.push((name, target)),
                _ => note(&format!("input '{name}' has no url, skipped")),
            }
            continue;
        };
        let Some(url) = pinnable(&name, written) else {
            continue;
        };
        let query = FlakeQuery::of(&url);
        if input.pin_type() == PinType::Flake
            && matches!(Source::parse_unchecked(&query.url), Ok(Source::File { .. }))
        {
            note(&format!(
                "input '{name}' is one file, which has no flake.nix, skipped: set `flake = false` \
                 on it in flake.nix"
            ));
            continue;
        }
        let follows = input.follows();
        doc.add_input(&name, &query.url, &AddInputOpts {
            pin_type:   input.pin_type(),
            unpack:     None,
            dir:        query.dir_with(&name, input.dir.as_deref())?,
            submodules: query.submodules_with(&name, input.submodules)?,
            follows:    &follows,
            tag:        None,
            tags_from:  None,
        })?;
        // a load's own checks, such as a `dir` that leaves its source, so
        // convert writes no pins.toml tack can't load
        if let Err(err) = doc.inputs() {
            doc.remove_input(&name);
            note(&format!("{}, skipped", fetch::report_line(&err)));
            continue;
        }
        added += 1;
    }
    added += add_top_follows(&mut doc, pending)?;
    Ok((doc, added))
}

/// the url tack pins for input `name`, written as `written` in flake.nix: a
/// registry name as the url the registry resolves it to, which tack can
/// update; [`None`], saying why, for one tack can't pin, rather than a pin
/// no update can lock
fn pinnable(name: &str, written: &str) -> Option<String> {
    let indirect = is_indirect(written);
    let url = if indirect {
        match resolve_indirect(written) {
            Ok(url) => url,
            Err(why) => {
                note(&format!(
                    "input '{name}' names the registry's '{written}', which {why}, skipped: write \
                     the url it stands for in flake.nix"
                ));
                return None;
            },
        }
    } else {
        written.to_owned()
    };
    let what = if indirect {
        format!("the registry's '{written}', {url}")
    } else {
        url.clone()
    };
    if Source::parse_unchecked(&FlakeQuery::of(&url).url).is_err() {
        note(&format!(
            "input '{name}' is {what}, which tack can't pin, skipped: drop it, or write it \
             as a url tack can pin, such as a git+https:// one"
        ));
        return None;
    }
    if indirect {
        note(&format!("input '{name}' is {what}, pinned as that url"));
    }
    Some(url)
}

/// a flake reference to the registry, as Nix parses one: `flake:` and an
/// id, or a bare id, maybe with a ref and rev, which no path starts with
fn is_indirect(url: &str) -> bool {
    url.starts_with("flake:")
        || (!url.contains(':') && url.starts_with(|first: char| first.is_ascii_alphabetic()))
}

/// the url the registry resolves a registry name to, as Nix resolves it, or
/// why it can't
fn resolve_indirect(url: &str) -> StdResult<String, String> {
    let mut command = Command::new("nix");
    command.args([
        "--extra-experimental-features",
        "nix-command flakes",
        "registry",
        "resolve",
    ]);
    #[cfg(test)]
    if let Some(registry) = tests::REGISTRY.with_borrow(Clone::clone) {
        command.arg("--flake-registry").arg(registry);
    }
    let Ok(out) = command.arg(url).output() else {
        return Err("can't be resolved, as `nix` doesn't run".to_owned());
    };
    let resolved = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || resolved.is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let why = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map_or_else(String::new, |line| format!(" ({})", line.trim()));
        return Err(format!("`nix registry resolve` can't resolve{why}"));
    }
    Ok(resolved)
}

/// a top-level follow can name another, so each pass keeps the ones that
/// resolve until a pass adds nothing
fn add_top_follows(doc: &mut PinsDoc, mut pending: Vec<(String, String)>) -> Result<usize> {
    let mut added = 0;
    loop {
        let before = pending.len();
        let mut unresolved = Vec::new();
        for (name, target) in pending {
            doc.add_top_follow(&name, &target)?;
            if doc.top_follows().is_ok() {
                added += 1;
            } else {
                doc.remove_input(&name);
                unresolved.push((name, target));
            }
        }
        pending = unresolved;
        if pending.len() == before {
            break;
        }
    }
    for (name, target) in pending {
        note(&format!(
            "input '{name}' follows '{target}', which doesn't resolve, skipped"
        ));
    }
    Ok(added)
}

/// a note on what convert did with an input, whose name and url come from
/// the flake, and a reason maybe from nix, so it prints only what a terminal
/// shows as text
fn note(text: &str) {
    eprintln!("tack: {}", render::printable(text));
}

fn eval_inputs(flake_path: &Path) -> Result<BTreeMap<String, FlakeInput>> {
    let out = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--file",
        ])
        .arg(flake_path)
        .args(["--apply", "flake: flake.inputs or { }", "--json"])
        .output()
        .context("run `nix eval` (is nix installed?)")?;
    if !out.status.success() {
        bail!(
            "nix eval failed:\n{}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    serde_json::from_slice(&out.stdout)
        .context("parse `nix eval` json")
        .erase()
}

#[derive(Deserialize)]
struct FlakeInput {
    url:        Option<String>,
    flake:      Option<bool>,
    dir:        Option<String>,
    submodules: Option<bool>,
    follows:    Option<String>,
    #[serde(default)]
    inputs:     BTreeMap<String, Override>,
}

#[derive(Deserialize)]
struct Override {
    follows: Option<String>,
}

impl FlakeInput {
    fn pin_type(&self) -> PinType {
        if self.flake == Some(false) {
            PinType::Fetch
        } else {
            PinType::Flake
        }
    }

    fn follows(&self) -> Vec<(String, String)> {
        self.inputs
            .iter()
            .filter_map(|(child, over)| Some((child.clone(), over.follows.clone()?)))
            .collect::<Vec<_>>()
    }
}

#[cfg(test)]
#[path = "convert_tests.rs"]
mod tests;
