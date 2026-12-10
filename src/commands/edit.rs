// SPDX-License-Identifier: EUPL-1.2

use std::{
    fs,
    io::ErrorKind,
    path::Path,
};

use misstep::{
    Result,
    ResultExt as _,
};

use super::{
    Selection,
    select,
    update,
};
use crate::{
    cli::AddArgs,
    error::user_bail,
    fetch,
    lock::LockedNode,
    patched::{
        remove_diff,
        unroot,
    },
    pins::{
        self,
        Frozen,
        PinType,
    },
    project::Project,
    render,
    report::Dates,
    resolver,
    source::{
        self,
        Source,
    },
    tag,
};

pub fn add(project: &Project, args: &AddArgs) -> Result<()> {
    let AddArgs {
        ref name,
        url: ref given_url,
        pin_type: asked_type,
        unpack,
        ref follows,
        ref template,
        ref tags_from,
        // dir and submodules come with the url's own, from url_fields
        ..
    } = *args;
    let Some(written) = given_url.as_deref() else {
        return add_top_follow(project, args);
    };
    pins::check_name(name)?;
    let mut doc = project.load_pins()?;
    let pin_type = asked_type.map_or_else(|| doc.default_type(), Ok)?;
    check_free(&doc, name)?;
    let (url, dir, submodules) = url_fields(args, pin_type, written)?;
    let expanded = doc.shorturls().expand(&url)?;
    check_source(name, pin_type, &expanded)?;
    if pin_type == PinType::Fixed && (template.is_some() || tag::names_asset(&expanded)) {
        if template.is_none() {
            user_bail!("placeholders like {{tag}} in a fixed pin's url need --tag to fill them");
        }
        if tags_from.is_none() {
            tag::asset_repo(name, &expanded)?;
        }
    }
    if template.is_some() {
        if pin_type != PinType::Fixed {
            tag::followable(name, &expanded)?;
        }
        resolver::ensure(project, &[(name, resolver::TAG), (name, resolver::VERSION)])?;
    }
    doc.add_input(name, &url, &pins::AddInputOpts {
        pin_type,
        unpack,
        dir: dir.as_deref(),
        submodules,
        follows,
        tag: template.as_ref(),
        tags_from: tags_from.as_deref(),
    })?;
    // a load's own checks, so no flag combination saves an unloadable pins.toml
    let follow = doc
        .inputs()?
        .into_iter()
        .find(|input| input.name == *name)
        .and_then(|input| input.tag);

    let localized = source::localize_path_url_with_warning(&expanded, project.dir());
    if let Some(warning) = localized.warning {
        eprintln!("tack: {warning}");
    }
    let fetched = tag::follow(name, follow.as_ref(), &localized.url).and_then(|followed| {
        let fetch_as = update::FetchAs {
            submodules,
            patched: false,
            dir: dir.as_deref(),
        };
        update::fetch_input(name, pin_type, unpack, fetch_as, &followed.url)
            .map(|pin| (pin, followed.tag))
    });
    // pins.toml is saved only with the lock entry, so a pin that can't be
    // locked isn't kept
    match fetched {
        Ok((fetched_pin, chosen)) => {
            let (node, identity) = fetched_pin.into_parts();
            let date = Dates::between(None, &node).new.map(render::date);
            let shown = chosen.as_deref().map_or_else(
                || render::added_identity(&node, identity.as_str()),
                |tag| format!("NEW -> {tag}"),
            );
            let mut lk = project.load_lock()?;
            lk.insert(name.to_owned(), node);
            lk.set_declared(name, &expanded);
            let locked = follow
                .as_ref()
                .zip(chosen)
                .map(|(tagged, tag)| tagged.locked(tag));
            lk.set_tag(name, locked);
            project.save_pins_and_lock(&doc, &lk)?;
            match date {
                Some(day) if !day.is_empty() => println!("added {name}  {shown} ({day})"),
                Some(_) | None => println!("added {name}  {shown}"),
            }
        },
        Err(err) => {
            print_fetch_warnings();
            let why = fetch::report_line(&err);
            user_bail!(
                "can't lock {name}, so it wasn't added; fix the url and add it again: {why}"
            );
        },
    }
    print_fetch_warnings();
    Ok(())
}

/// prints, once each, what fetching warned about
fn print_fetch_warnings() {
    for warning in fetch::drain_fetch_warnings() {
        eprintln!("tack: {warning}");
    }
}

/// the url a pin keeps, and its `dir` and `submodules`: in a flake url they
/// are the pin's own fields, as Nix reads them out of its query, while a
/// fixed pin's url is a plain download, so it keeps its query
fn url_fields(
    args: &AddArgs,
    pin_type: PinType,
    written: &str,
) -> Result<(String, Option<String>, bool)> {
    if pin_type == PinType::Fixed {
        return Ok((written.to_owned(), args.dir.clone(), args.submodules));
    }
    let query = source::FlakeQuery::of(written);
    let dir = query
        .dir_with(&args.name, args.dir.as_deref())?
        .map(ToOwned::to_owned);
    let submodules = query.submodules_with(&args.name, args.submodules.then_some(true))?;
    Ok((query.url, dir, submodules))
}

/// what the url's source can't be, checked before anything is fetched
fn check_source(name: &str, pin_type: PinType, expanded: &str) -> Result<()> {
    if let Ok(parsed) = Source::parse_unchecked(expanded) {
        parsed.full_rev(expanded)?;
        if pin_type == PinType::Flake && matches!(parsed, Source::File { .. }) {
            user_bail!("'{name}' is one file, which has no flake.nix: add it with --fetch");
        }
    }
    Ok(())
}

fn check_free(doc: &pins::PinsDoc, name: &str) -> Result<()> {
    if doc.has_input(name) {
        user_bail!("input '{name}' already exists");
    }
    if doc
        .inputs()?
        .iter()
        .any(|input| input.group.as_deref() == Some(name))
    {
        user_bail!("'{name}' is already a group name");
    }
    Ok(())
}

fn add_top_follow(project: &Project, args: &AddArgs) -> Result<()> {
    let name = args.name.as_str();
    let target = match *args.follows.as_slice() {
        [(ref child, ref parent)] if child == parent => parent.as_str(),
        _ => user_bail!("`tack add {name}` needs a url, or one --follows pin/input to follow"),
    };
    if args.pin_type.is_some()
        || args.unpack.is_some()
        || args.dir.is_some()
        || args.submodules
        || args.template.is_some()
        || args.tags_from.is_some()
    {
        user_bail!("'{name}' follows '{target}', so it takes no other flags");
    }
    pins::check_name(name)?;
    let mut doc = project.load_pins()?;
    check_free(&doc, name)?;
    doc.add_top_follow(name, target)?;
    doc.inputs()?;
    let mut needs = vec![(name, resolver::TOP_FOLLOWS)];
    // a path may walk into the followed pin's tack pins
    if target.contains('/') {
        needs.push((name, resolver::TACK_FOLLOWS));
    }
    resolver::ensure(project, &needs)?;
    project.save_pins(&doc)?;
    println!("added {name} -> {target}");
    Ok(())
}

pub fn rm(project: &Project, name: &str) -> Result<()> {
    let (removed_pin, removed_lock) = rm_in_dir(project.dir(), name)?;
    if removed_pin {
        println!("removed {name}");
    } else if removed_lock {
        println!("removed stale lock entry {name}");
    }
    Ok(())
}

fn rm_in_dir(dir: &Path, name: &str) -> Result<(bool, bool)> {
    let project = Project::at(dir.to_owned());
    let mut doc = project.load_pins()?;
    if let Some(follower) = doc.top_follows_into(name).first() {
        user_bail!("input '{follower}' follows into '{name}', remove it first");
    }
    let removed_pin = doc.remove_input(name);

    let mut lk = project.load_lock()?;
    let removed_lock = lk.remove(name);

    if !removed_pin && !removed_lock {
        user_bail!("no input '{name}'");
    }

    match (removed_pin, removed_lock) {
        (true, true) => project.save_pins_and_lock(&doc, &lk)?,
        (true, false) => project.save_pins(&doc)?,
        (false, _) => project.save_lock(&lk)?,
    }
    unroot(&project, name)?;
    match fs::remove_dir_all(project.patches_dir().join(name)) {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            return Err(err)
                .with_context(|| format!("remove patches/{name}"))
                .erase();
        },
        _ => {},
    }
    remove_diff(&project, name)?;
    Ok((removed_pin, removed_lock))
}

pub fn alias(project: &Project, name: &str, template: Option<&str>, remove: bool) -> Result<()> {
    let mut doc = project.load_pins()?;
    if remove {
        if !doc.remove_alias(name) {
            user_bail!("no alias '{name}'");
        }
        project.save_pins(&doc)?;
        println!("removed alias {name}");
    } else {
        let Some(tpl) = template else {
            user_bail!("alias {name} needs a template, or --rm to remove it");
        };
        if !tpl.contains("{path}") {
            user_bail!("alias template must contain '{{path}}'");
        }
        doc.set_alias(name, tpl);
        project.save_pins(&doc)?;
        println!("alias {name} = {tpl}");
    }
    Ok(())
}

pub fn set_frozen(project: &Project, names: &[String], frozen: bool) -> Result<()> {
    if names.is_empty() {
        user_bail!("name at least one pin or group");
    }
    let mut doc = project.load_pins()?;
    let lock = project.load_lock()?;
    let all = doc.inputs()?;
    let targets = select(&doc, &all, Selection::new(names, &[]))?;
    let mut changed = false;
    for input in targets {
        // an unlocked pin keeps the rev it was frozen at
        let wanted = frozen.then(|| {
            lock.get(&input.name)
                .and_then(LockedNode::forge_rev)
                .map(|rev| Frozen::At(rev.to_owned()))
                .or_else(|| input.frozen.clone())
                .unwrap_or(Frozen::Held)
        });
        if input.frozen == wanted {
            let unchanged = if frozen {
                "is already frozen"
            } else {
                "isn't frozen"
            };
            println!("{} {unchanged}", input.name);
            continue;
        }
        doc.set_frozen(&input.name, wanted.as_ref());
        match wanted {
            Some(Frozen::At(ref rev)) => println!("froze {} at {}", input.name, render::short(rev)),
            Some(Frozen::Held) => println!("froze {}", input.name),
            None => println!("unfroze {}", input.name),
        }
        changed = true;
    }
    if changed {
        project.save_pins(&doc)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "edit_tests.rs"]
mod tests;
