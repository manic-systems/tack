// SPDX-License-Identifier: EUPL-1.2

use std::{
    env,
    fs,
    io,
    path::Path,
};

use misstep::{
    Result,
    ResultExt as _,
};

use super::{
    InitRequest,
    MARKER,
    RESOLVER_NIX,
    SCAFFOLD_FLAKE,
    STARTER_TOML,
};
use crate::{
    error::user_bail,
    project::{
        self,
        Project,
    },
    resolver::ignore_out_links,
};

pub fn init(project: &Project, request: InitRequest) -> Result<()> {
    init_in(project, request, &env::current_dir()?)
}

/// init with `cwd` as the directory whose flake.nix it converts or wires
fn init_in(project: &Project, request: InitRequest, cwd: &Path) -> Result<()> {
    let InitRequest {
        force,
        resolver: resolver_only,
        flake,
        convert,
    } = request;
    let (pt, lp, rp) = (
        project.pins_path(),
        project.lock_path(),
        project.resolver_path(),
    );

    if resolver_only {
        if convert {
            user_bail!("--convert cannot be combined with --resolver");
        }
        return write_resolver(project.dir(), &rp, force);
    }

    let flake_path = cwd.join("flake.nix");
    if convert && !flake_path.exists() {
        user_bail!("no flake.nix to convert in {}", cwd.display());
    }

    if !force {
        let clash = [&pt, &rp]
            .into_iter()
            .filter_map(|path| path.exists().then_some(path.display().to_string()))
            .collect::<Vec<String>>();
        if !clash.is_empty() {
            user_bail!("{} already exists (use --force)", clash.join(", "));
        }
    }
    // a convert is done before any file is written, so one that fails leaves
    // nothing behind
    let converted = if convert {
        Some(super::convert::convert(STARTER_TOML, &flake_path)?)
    } else {
        None
    };
    fs::create_dir_all(project.dir())?;
    match converted {
        Some((ref doc, _)) => project.save_pins(doc)?,
        None => project::write_atomic(&pt, STARTER_TOML)?,
    }
    if !lp.exists() {
        project::write_atomic(&lp, "{}\n")?;
    }
    project::write_atomic(&rp, RESOLVER_NIX)?;
    ignore_out_links(project.dir())?;

    println!("initialized tack in {}", project.dir().display());
    println!("  pins.toml       edit shorturls and inputs here");
    println!("  pins.lock.json  written by `tack update`");
    println!("  default.nix     `import ./.tack` from your flake/config");

    if let Some((_, added)) = converted {
        match added {
            0 => println!("  flake.nix       no inputs to import"),
            1 => println!("  pins.toml       imported 1 input from flake.nix"),
            n => println!("  pins.toml       imported {n} inputs from flake.nix"),
        }
    }

    flake_awareness(flake, project, cwd)?;
    Ok(())
}

fn write_resolver(dir: &Path, path: &Path, force: bool) -> Result<()> {
    let existing = match fs::read_to_string(path) {
        Ok(current) => Some(current),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(err)
                .with_context(|| format!("read {}", path.display()))
                .erase();
        },
    };
    if let Some(current) = existing {
        if current == RESOLVER_NIX {
            ignore_out_links(dir)?;
            println!("resolver already up to date at {}", path.display());
            return Ok(());
        }
        if !current.contains(MARKER) && !force {
            user_bail!(
                "{} has no tack marker, refusing to overwrite (use --force)",
                path.display()
            );
        }
    }
    fs::create_dir_all(dir)?;
    project::write_atomic(path, RESOLVER_NIX)?;
    ignore_out_links(dir)?;
    println!("updated resolver at {}", path.display());
    Ok(())
}

fn flake_awareness(scaffold: bool, project: &Project, cwd: &Path) -> Result<()> {
    let path = cwd.join("flake.nix");

    if !path.exists() {
        if scaffold {
            project::write_atomic(&path, SCAFFOLD_FLAKE)?;
            mark_recomposable(project)?;
            if project.dir() != cwd.join(".tack") {
                eprintln!(
                    "tack: scaffolded flake.nix imports ./.tack but the resolver is at {} (adjust \
                     the import)",
                    project.dir().display()
                );
            }
            println!("  flake.nix       wired resolver entry; edit its outputs");
            println!("  pins.toml       marked recomposable for downstream follows");
        } else {
            println!("  hint: `tack init --flake` scaffolds a recomposable flake.nix");
        }
        return Ok(());
    }

    if scaffold {
        eprintln!("tack: flake.nix exists; left untouched (tack won't overwrite your flake)");
    }
    if fs::read_to_string(&path).is_ok_and(|text| wires_overrides(&text)) {
        mark_recomposable(project)?;
        println!("  pins.toml       marked recomposable (flake.nix already wired)");
    } else {
        print_wiring_blurb();
    }
    Ok(())
}

fn wires_overrides(flake: &str) -> bool {
    flake.lines().any(|line| {
        line.split_once('#')
            .map_or(line, |(code, _)| code)
            .contains("tackOverrides")
    })
}

fn mark_recomposable(project: &Project) -> Result<()> {
    let mut doc = project.load_pins()?;
    doc.mark_recomposable();
    project.save_pins(&doc)
}

fn print_wiring_blurb() {
    println!(
        "
flake.nix is not marked recomposable. to let downstream tack projects and
regular flakes override your pins, thread both through outputs:

  outputs =
    {{ self, ... }}@args:
    let
      inputs = (import ./.tack) {{
        overrides = args.tackOverrides or {{ }};
        flakeInputs = args;
      }};
    in
    {{ }};

then set `[tack] recomposable = true` in .tack/pins.toml."
    );
}

#[cfg(test)]
#[path = "init_tests.rs"]
mod tests;
