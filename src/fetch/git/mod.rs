// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::BTreeSet,
    fs::{
        self,
        OpenOptions,
        Permissions,
    },
    io::Write as _,
    num::NonZeroU32,
    os::unix::fs::{
        PermissionsExt as _,
        symlink,
    },
    path::{
        Path,
        PathBuf,
    },
    sync::atomic::AtomicBool,
};

use gix::{
    bstr::{
        BStr,
        ByteSlice as _,
    },
    objs::{
        self,
        Write as _,
        tree::EntryKind,
    },
    path::from_bstr,
    progress::Discard,
    refs::{
        store::WriteReflog,
        transaction::PreviousValue,
    },
    remote::{
        Direction,
        fetch::{
            Shallow,
            Tags,
        },
        ref_map::Options as RefMapOptions,
    },
    submodule::config::Update as SubmoduleUpdate,
    url::Scheme,
    validate::path::{
        component,
        component::{
            Mode as ComponentMode,
            Options as ComponentOptions,
        },
    },
};
use misstep::{
    OptionExt as _,
    Result,
    ResultExt as _,
};
use tempfile::TempDir;

use super::{
    CommitObject,
    CommitRange,
    CompareStatus,
    FetchResult,
    RemoteTag,
    git_http,
    git_ssh,
};
use crate::nar;

mod dag;

#[cfg(test)] mod test_remote;

pub(super) struct PinCheckout {
    pub dir:           TempDir,
    pub rev:           String,
    pub nar_hash:      String,
    pub last_modified: i64,
    pub refname:       String,
}

pub(super) fn current_rev(url: &str, reff: Option<&str>, pinned: Option<&str>) -> Result<String> {
    pinned.map_or_else(
        || Ok(dag::resolve_tip(url, reff)?),
        |rev| Ok(rev.to_owned()),
    )
}

/// the tip of a network remote and the full ref name it was found under
pub(super) fn resolve_tip_ref(url: &str, reff: Option<&str>) -> FetchResult<(String, String)> {
    dag::resolve_remote_tip(url, reff)
}

pub(super) fn list_tags(url: &str) -> FetchResult<Vec<RemoteTag>> {
    dag::list_tags(url)
}

pub(super) fn commit_times(url: &str, revs: &[&str]) -> FetchResult<Vec<i64>> {
    dag::commit_times(url, revs)
}

pub(super) fn compare_status(
    url: &str,
    base: &str,
    head: &str,
) -> FetchResult<Option<CompareStatus>> {
    dag::compare_status(url, base, head)
}

pub(super) fn commit_object(url: &str, rev: &str) -> FetchResult<CommitObject> {
    dag::commit_object(url, rev)
}

pub(super) fn commit_range(url: &str, base: &str, head: &str) -> FetchResult<CommitRange> {
    dag::commit_range(url, base, head)
}

pub(super) fn fetch_scan_files(
    url: &str,
    rev: &str,
    paths: &[&str],
) -> FetchResult<Vec<Option<String>>> {
    dag::fetch_scan_files(url, rev, paths)
}

pub(super) fn fetch_tree_into(
    url: &str,
    reff: Option<&str>,
    rev: Option<&str>,
    submodules: bool,
    dir: &Path,
) -> Result<PathBuf> {
    checkout(url, reff, rev, submodules, dir)?;
    remove_root_git_dir(dir);
    Ok(dir.to_owned())
}

pub(super) fn fetch_pin_checkout(
    url: &str,
    reff: Option<&str>,
    rev_arg: Option<&str>,
    submodules: bool,
) -> Result<PinCheckout> {
    let dir = tempfile::tempdir()?;
    let (rev, last_modified, refname) = checkout(url, reff, rev_arg, submodules, dir.path())?;
    remove_root_git_dir(dir.path());
    let nar_hash = nar::hash_path(dir.path())?;
    Ok(PinCheckout {
        dir,
        rev,
        nar_hash,
        last_modified,
        refname,
    })
}

fn checkout(
    url: &str,
    reff: Option<&str>,
    requested_rev: Option<&str>,
    submodules: bool,
    into: &Path,
) -> Result<(String, i64, String)> {
    if let Some(rev) = requested_rev {
        let repo = fetch_pinned(url, reff, rev, into)?;
        let (id, time) = checkout_existing_commit(&repo, rev)
            .with_context(|| format!("checkout rev '{rev}' from {url}"))?;
        if submodules {
            update_submodules(&repo, url, 0)?;
        }
        let refname = reff.map_or_else(|| "HEAD".to_owned(), str::to_owned);
        Ok((id, time, refname))
    } else {
        let (repo, refname, fetched_ref) = clone_fetch(url, reff, true, into, true)?;
        let commit = fetched_commit(&repo, &fetched_ref)
            .with_context(|| format!("resolve fetched head from {url}"))?;
        let id = commit.id().detach().to_string();
        let time = commit.time()?.seconds;
        if submodules {
            update_submodules(&repo, url, 0)?;
        }
        Ok((id, time, refname))
    }
}

fn clone_fetch(
    url: &str,
    reff: Option<&str>,
    shallow: bool,
    into: &Path,
    checkout: bool,
) -> Result<(gix::Repository, String, String)> {
    let candidates = ref_candidates(reff);
    let mut last_err = None;

    for candidate in candidates {
        match clone_fetch_candidate(url, candidate.as_deref(), shallow, into, checkout) {
            Ok((repo, fetched_ref)) => {
                let refname = candidate.unwrap_or_else(|| "HEAD".to_owned());
                return Ok((repo, refname, fetched_ref));
            },
            Err(err) => {
                last_err = Some(err);
                let _ = fs::remove_dir_all(into);
                let _ = fs::create_dir_all(into);
            },
        }
    }

    Err(last_err.unwrap_or_else(|| misstep::report!("no ref candidates for {url}")))
}

fn clone_fetch_candidate(
    url: &str,
    reff: Option<&str>,
    shallow: bool,
    into: &Path,
    write_worktree: bool,
) -> Result<(gix::Repository, String)> {
    let repo = init_scratch_repo(into)?;
    let (refspecs, fetched_ref) = fetch_refspecs(reff);
    fetch_refspecs_into(&repo, url, &refspecs, shallow)?;

    if write_worktree {
        let commit = fetched_commit(&repo, &fetched_ref)
            .with_context(|| format!("resolve {fetched_ref}"))?;
        checkout_commit(&repo, &commit).with_context(|| format!("checkout {url}"))?;
    }

    Ok((repo, fetched_ref))
}

/// try the exact commit shallowly before widening refspecs
fn fetch_pinned(
    url: &str,
    reff: Option<&str>,
    pinned: &str,
    into: &Path,
) -> Result<gix::Repository> {
    let shallow_repo = init_scratch_repo(into)?;
    let exact = [format!("+{pinned}:refs/tack/fetched")];
    if fetch_refspecs_into(&shallow_repo, url, &exact, true).is_ok()
        && commit_present(&shallow_repo, pinned)
    {
        return Ok(shallow_repo);
    }

    // a leftover .git/shallow would keep the full fetch shallow
    drop(shallow_repo);
    fs::remove_dir_all(into.join(".git"))?;

    let repo = init_scratch_repo(into)?;
    let primary = match reff {
        Some(target) if target.starts_with("refs/") => target.to_owned(),
        Some(target) => format!("refs/heads/{target}"),
        None => "HEAD".to_owned(),
    };
    let rungs = [
        vec![format!("+{primary}:refs/tack/fetched")],
        vec!["+refs/heads/*:refs/remotes/origin/*".to_owned()],
        vec!["+refs/tags/*:refs/tags/*".to_owned()],
    ];

    let mut last_err = None;
    for rung in rungs {
        if let Err(err) = fetch_refspecs_into(&repo, url, &rung, false) {
            last_err = Some(err);
            continue;
        }
        if commit_present(&repo, pinned) {
            return Ok(repo);
        }
    }
    Err(last_err.map_or_else(
        || misstep::report!("rev '{pinned}' not reachable from refs on {url}"),
        |err| err.context(format!("rev '{pinned}' not reachable from refs on {url}")),
    ))
}

fn init_scratch_repo(into: &Path) -> Result<gix::Repository> {
    let mut repo =
        gix::init(into).with_context(|| format!("init repository at {}", into.display()))?;
    repo.refs.write_reflog = WriteReflog::Disable;
    Ok(repo)
}

fn fetch_refspecs_into(
    repo: &gix::Repository,
    url: &str,
    refspecs: &[String],
    shallow: bool,
) -> Result<()> {
    if let Some(source) = local_file_repo(url)? {
        return fetch_local_refspecs_into(repo, &source, refspecs, shallow);
    }

    let mut remote = repo
        .remote_at(url)
        .with_context(|| format!("prepare remote {url}"))?;
    remote.replace_refspecs(
        refspecs.iter().map(|refspec| BStr::new(refspec.as_str())),
        Direction::Fetch,
    )?;
    remote = remote.with_fetch_tags(Tags::None);
    fetch_into_repo(&remote, url, shallow).with_context(|| format!("fetch {url}"))
}

fn local_file_repo(url: &str) -> Result<Option<gix::Repository>> {
    let parsed_url = gix::Url::try_from(url)?;
    let Some(path) = local_file_url_path(&parsed_url) else {
        return Ok(None);
    };
    Ok(Some(gix::open(&path).with_context(|| {
        format!("open local git repository {}", path.display())
    })?))
}

fn local_file_url_path(parsed_url: &gix::Url) -> Option<PathBuf> {
    if parsed_url.scheme != Scheme::File
        || parsed_url
            .host
            .as_deref()
            .is_some_and(|host| host != "localhost")
    {
        return None;
    }
    // gix leaves the path of a file url encoded, and a plain path is literal
    let path = if parsed_url.serialize_alternative_form {
        parsed_url.path.to_str_lossy()
    } else {
        percent_encoding::percent_decode(&parsed_url.path).decode_utf8_lossy()
    };
    Some(PathBuf::from(path.into_owned()))
}

fn fetch_local_refspecs_into(
    repo: &gix::Repository,
    source: &gix::Repository,
    refspecs: &[String],
    shallow: bool,
) -> Result<()> {
    for refspec in refspecs {
        fetch_local_refspec(repo, source, refspec, shallow)?;
    }
    Ok(())
}

fn fetch_local_refspec(
    repo: &gix::Repository,
    source: &gix::Repository,
    refspec: &str,
    shallow: bool,
) -> Result<()> {
    let spec = refspec.strip_prefix('+').unwrap_or(refspec);
    let (source_spec, dest_spec) = spec
        .split_once(':')
        .with_context(|| format!("local fetch refspec '{refspec}' is missing destination"))?;
    if let (Some(source_prefix), Some(dest_prefix)) =
        (source_spec.strip_suffix('*'), dest_spec.strip_suffix('*'))
    {
        return fetch_local_wildcard_refspec(repo, source, source_prefix, dest_prefix, shallow);
    }

    let id = local_ref_id(source, source_spec)?;
    let mut seen = BTreeSet::new();
    copy_reachable_object(source, repo, id, &mut seen, !shallow)?;
    repo.reference(dest_spec, id, PreviousValue::Any, "local fetch")?;
    Ok(())
}

fn fetch_local_wildcard_refspec(
    repo: &gix::Repository,
    source: &gix::Repository,
    source_prefix: &str,
    dest_prefix: &str,
    shallow: bool,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    let reference_platform = source.references()?;
    let references = reference_platform.prefixed(source_prefix)?;
    for reference_result in references {
        let mut reference = reference_result.map_err(|err| misstep::report!("{err}"))?;
        let id = reference.try_id().map_or_else(
            || reference.peel_to_id().map(gix::Id::detach),
            |id| Ok(id.detach()),
        )?;
        let full_name = reference.name().as_bstr().to_str_lossy();
        let suffix = full_name
            .strip_prefix(source_prefix)
            .with_context(|| format!("reference {full_name} did not match {source_prefix}"))?
            .to_owned();
        copy_reachable_object(source, repo, id, &mut seen, !shallow)?;
        repo.reference(
            format!("{dest_prefix}{suffix}"),
            id,
            PreviousValue::Any,
            "local fetch",
        )?;
    }
    Ok(())
}

fn local_ref_id(repo: &gix::Repository, name: &str) -> Result<gix::ObjectId> {
    if let Ok(id) = gix::ObjectId::from_hex(name.as_bytes()) {
        return Ok(id);
    }
    if name == "HEAD" {
        return Ok(repo.head_id()?.detach());
    }
    let mut reference = repo.find_reference(name)?;
    reference
        .try_id()
        .map_or_else(
            || reference.peel_to_id().map(gix::Id::detach),
            |id| Ok(id.detach()),
        )
        .with_context(|| format!("resolve local ref {name}"))
        .erase()
}

fn copy_reachable_object(
    source: &gix::Repository,
    dest: &gix::Repository,
    id: gix::ObjectId,
    seen: &mut BTreeSet<gix::ObjectId>,
    copy_parents: bool,
) -> Result<()> {
    if !seen.insert(id) {
        return Ok(());
    }

    let object = source
        .find_object(id)
        .with_context(|| format!("read local git object {id}"))?;
    let kind = object.kind;
    dest.objects
        .write_buf(kind, &object.data)
        .map_err(|err| misstep::report!("{err}"))?;

    match kind {
        objs::Kind::Commit => {
            let commit = object.try_into_commit().map_err(|_| {
                misstep::report!("local git object {id} changed kind while copying")
            })?;
            copy_reachable_object(source, dest, commit.tree_id()?.detach(), seen, copy_parents)?;
            if copy_parents {
                for parent in commit.parent_ids() {
                    copy_reachable_object(source, dest, parent.detach(), seen, copy_parents)?;
                }
            }
        },
        objs::Kind::Tree => {
            let tree = object.try_into_tree().map_err(|_| {
                misstep::report!("local git object {id} changed kind while copying")
            })?;
            for entry_result in tree.iter() {
                let entry = entry_result?;
                if entry.kind() != EntryKind::Commit {
                    copy_reachable_object(source, dest, entry.id().detach(), seen, copy_parents)?;
                }
            }
        },
        objs::Kind::Tag => {
            let tag = object.try_into_tag().map_err(|_| {
                misstep::report!("local git object {id} changed kind while copying")
            })?;
            copy_reachable_object(source, dest, tag.target_id()?.detach(), seen, copy_parents)?;
        },
        objs::Kind::Blob => {},
    }

    Ok(())
}

fn commit_present(repo: &gix::Repository, rev: &str) -> bool {
    gix::ObjectId::from_hex(rev.as_bytes())
        .ok()
        .and_then(|id| repo.find_object(id).ok())
        .and_then(|object| object.peel_to_commit().ok())
        .is_some()
}

fn fetch_into_repo(remote: &gix::Remote<'_>, url: &str, shallow: bool) -> Result<()> {
    let parsed_url = gix::Url::try_from(url)?;
    // one boxed transport type keeps gix's fetch pipeline to a single
    // instantiation
    let connection = match parsed_url.scheme {
        Scheme::Http | Scheme::Https => {
            remote.to_connection_with_transport(git_http::boxed(parsed_url))
        },
        Scheme::Ssh => remote.to_connection_with_transport(git_ssh::boxed(parsed_url)),
        Scheme::File | Scheme::Git | Scheme::Ext | Scheme::Helper(_) | Scheme::HelperUrl(_) => {
            remote.connect(Direction::Fetch)?
        },
    };
    let interrupt = AtomicBool::new(false);
    let mut prepare = connection.prepare_fetch(Discard, RefMapOptions::default())?;
    if shallow {
        prepare = prepare.with_shallow(Shallow::DepthAtRemote(
            NonZeroU32::new(1).expect("constant is non-zero"),
        ));
    }
    prepare.receive(Discard, &interrupt)?;
    Ok(())
}

fn fetched_commit<'repo>(
    repo: &'repo gix::Repository,
    fetched_ref: &str,
) -> Result<gix::Commit<'repo>> {
    let id = repo.find_reference(fetched_ref)?.peel_to_id()?.detach();
    Ok(repo.find_object(id)?.peel_to_commit()?)
}

fn checkout_existing_commit(repo: &gix::Repository, rev: &str) -> Result<(String, i64)> {
    let oid = gix::ObjectId::from_hex(rev.as_bytes())
        .with_context(|| format!("parse '{rev}' as object id"))?;
    let commit = repo
        .find_object(oid)?
        .peel_to_commit()
        .with_context(|| format!("peel '{rev}' to commit"))?;
    let id = commit.id().detach().to_string();
    let time = commit.time()?.seconds;
    checkout_commit(repo, &commit)?;
    Ok((id, time))
}

fn checkout_commit(repo: &gix::Repository, commit: &gix::Commit<'_>) -> Result<()> {
    let workdir = repo.workdir().context("gix repository has no worktree")?;
    write_tree(repo, commit.tree_id()?.detach(), workdir)?;
    // with no index written, submodule discovery reads gitlinks from HEAD's
    // tree
    repo.reference("HEAD", commit.id, PreviousValue::Any, "checkout")?;
    Ok(())
}

/// writes blobs verbatim, since nix's git fetcher applies no `.gitattributes`
/// filters and an eol-converted file yields a NAR hash nix never reproduces
#[expect(
    clippy::create_dir,
    reason = "an existing entry must fail the checkout"
)]
fn write_tree(repo: &gix::Repository, tree_id: gix::ObjectId, dir: &Path) -> Result<()> {
    let options = ComponentOptions {
        protect_windows: false,
        protect_hfs:     cfg!(target_os = "macos"),
        protect_ntfs:    false,
    };
    for entry_result in repo.find_tree(tree_id)?.iter() {
        let entry = entry_result?;
        let kind = entry.kind();
        let name = entry.filename();
        let mode = (kind == EntryKind::Link).then_some(ComponentMode::Symlink);
        component(name, mode, options)
            .with_context(|| format!("unsafe path {name:?} in tree {tree_id}"))?;
        let path = dir.join(from_bstr(name)?);
        // exclusive, so a duplicate entry can't write through an earlier
        // symlink
        let create_file = |data: &[u8]| -> Result<()> {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?
                .write_all(data)?;
            Ok(())
        };
        match kind {
            EntryKind::Tree => {
                fs::create_dir(&path)?;
                write_tree(repo, entry.id().detach(), &path)?;
            },
            EntryKind::Blob => create_file(&repo.find_blob(entry.id())?.data)?,
            EntryKind::BlobExecutable => {
                create_file(&repo.find_blob(entry.id())?.data)?;
                fs::set_permissions(&path, Permissions::from_mode(0o755))?;
            },
            EntryKind::Link => {
                let target = repo.find_blob(entry.id())?;
                symlink(from_bstr(target.data.as_bstr())?, &path)?;
            },
            EntryKind::Commit => fs::create_dir(&path)?,
        }
    }
    Ok(())
}

fn update_submodules(repo: &gix::Repository, parent_url: &str, depth: u8) -> Result<()> {
    const MAX_SUBMODULE_DEPTH: u8 = 16;

    if depth > MAX_SUBMODULE_DEPTH {
        misstep::bail!("submodule recursion exceeded {MAX_SUBMODULE_DEPTH} levels at {parent_url}");
    }
    let Some(submodules) = repo.submodules()? else {
        return Ok(());
    };

    for submodule in submodules {
        if matches!(submodule.update()?, Some(SubmoduleUpdate::None)) {
            continue;
        }
        // fresh checkouts lack `submodule.<name>.active`
        let Some(expected) = submodule.head_id().ok().flatten().or(submodule.index_id()?) else {
            continue;
        };
        let url = resolve_submodule_url(parent_url, &submodule.url()?.to_bstring().to_string())?;
        // git refuses these too since 2.38.1 (CVE-2022-39253)
        if is_local_url(&url) && !is_local_url(parent_url) {
            misstep::bail!(
                "submodule {} of {parent_url} points at local {url}",
                submodule.name()
            );
        }
        let work_dir = submodule.work_dir()?;
        let _ = fs::create_dir_all(&work_dir);
        let sub_repo = fetch_pinned(&url, None, &expected.to_string(), &work_dir)
            .with_context(|| format!("clone submodule {url}"))?;
        checkout_existing_commit(&sub_repo, &expected.to_string())
            .with_context(|| format!("checkout submodule {} at {expected}", submodule.name()))?;
        update_submodules(&sub_repo, &url, depth + 1)?;
        remove_root_git_dir(&work_dir);
    }

    Ok(())
}

pub(super) fn is_local_url(url: &str) -> bool {
    gix::Url::try_from(url).is_ok_and(|parsed| parsed.scheme == Scheme::File)
}

fn resolve_submodule_url(parent_url: &str, sub_url: &str) -> Result<String> {
    if !(sub_url.starts_with("../") || sub_url.starts_with("./")) {
        return Ok(sub_url.to_owned());
    }
    let trimmed = parent_url.strip_suffix('/').unwrap_or(parent_url);
    let path_start = match trimmed.split_once("://") {
        Some((scheme, after)) => scheme.len() + 3 + after.find('/').unwrap_or(after.len()),
        // scp-style `host:path` remote
        None => trimmed.find(':').map_or(0, |colon| colon + 1),
    };
    let (root, path) = trimmed.split_at(path_start);
    let mut segments = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    let mut rest = sub_url;
    loop {
        if let Some(tail) = rest.strip_prefix("../") {
            if segments.pop().is_none() {
                misstep::bail!("submodule url {sub_url} climbs above {parent_url}");
            }
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("./") {
            rest = tail;
        } else {
            break;
        }
    }
    let separator = if root.ends_with(':') { "" } else { "/" };
    segments.push(rest);
    Ok(format!("{root}{separator}{}", segments.join("/")))
}

fn ref_candidates(reff: Option<&str>) -> Vec<Option<String>> {
    match reff {
        None => vec![None],
        Some(target) if target.starts_with("refs/") => vec![Some(target.to_owned())],
        Some(target) => {
            vec![
                Some(format!("refs/heads/{target}")),
                Some(format!("refs/tags/{target}")),
                Some(target.to_owned()),
            ]
        },
    }
}

fn fetch_refspecs(reff: Option<&str>) -> (Vec<String>, String) {
    reff.map_or_else(
        || {
            let fetched_ref = "refs/remotes/origin/HEAD".to_owned();
            (vec![format!("+HEAD:{fetched_ref}")], fetched_ref)
        },
        |source| {
            let fetched_ref = "refs/tack/fetched".to_owned();
            (vec![format!("+{source}:{fetched_ref}")], fetched_ref)
        },
    )
}

fn remove_root_git_dir(dir: &Path) {
    let _ = fs::remove_dir_all(dir.join(".git"));
}

#[cfg(test)] mod tests;
