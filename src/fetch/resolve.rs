// SPDX-License-Identifier: EUPL-1.2

use std::{
    borrow::Cow,
    collections::BTreeMap,
    ffi::OsStr,
    fs::{
        self,
        File,
    },
    io::{
        self,
        ErrorKind,
        Read as _,
        Write as _,
    },
    os::unix::fs::MetadataExt as _,
    path::{
        Path,
        PathBuf,
    },
    slice::from_ref,
    time::Duration,
};

use etcetera::BaseStrategy as _;
use misstep::{
    OptionExt as _,
    Result,
    ResultExt as _,
    bail,
};
use pound::ArgValue as _;
use serde::de::IgnoredAny;
use tempfile::TempDir;
use ureq::{
    Body,
    ResponseExt as _,
    http as ureq_http,
};

use super::{
    CommitObject,
    CommitRange,
    FetchError,
    FetchResult,
    RemoteTag,
    archive::{
        Unpacked,
        detect_tar_format,
        newest_mtime,
        sniff_reader,
        unpack_hashed,
        unpack_tar_stream,
    },
    auth::{
        record_fetch_warning,
        record_token_hint,
        token_for_host,
    },
    error::{
        one_line,
        report_line,
    },
    forge,
    git,
    github,
    github_commits,
    gitlab,
    http::HttpClient,
    nix::{
        self,
        NixTree,
        TreeAttrs,
    },
    time::epoch_from_http_date,
};
use crate::{
    error::user_bail,
    lock::{
        Archive,
        LockedNode,
    },
    nar::{
        self,
        HashingReader,
    },
    patched::store::StorePath,
    pins::Unpack,
    render::printable,
    source::{
        Source,
        clone_url,
        forge::Forge,
        split_query_fragment,
    },
};

#[derive(Debug)]
pub struct FetchedPin {
    node:     LockedNode,
    identity: FetchIdentity,
    tree:     Option<FetchedTree>,
    download: Option<Download>,
}

#[derive(Debug)]
pub(super) struct Download {
    sha256:     String,
    out_hash:   String,
    single_dir: bool,
}

impl Download {
    pub(super) const fn new(sha256: String, single_dir: bool, out_hash: String) -> Self {
        Self {
            sha256,
            out_hash,
            single_dir,
        }
    }
}

/// the unpacked tree a pin was hashed from, kept so patching can reuse it
/// instead of downloading the same rev again
#[derive(Debug)]
pub struct FetchedTree {
    _dir: TempDir,
    root: PathBuf,
}

impl FetchedTree {
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl FetchedPin {
    pub(super) const fn rev(node: LockedNode, rev: String) -> Self {
        Self {
            node,
            identity: FetchIdentity::Rev(rev),
            tree: None,
            download: None,
        }
    }

    const fn content_hash(node: LockedNode, hash: String) -> Self {
        Self {
            node,
            identity: FetchIdentity::ContentHash(hash),
            tree: None,
            download: None,
        }
    }

    const fn immutable_url(node: LockedNode, url: String) -> Self {
        Self {
            node,
            identity: FetchIdentity::ImmutableUrl(url),
            tree: None,
            download: None,
        }
    }

    const fn path(node: LockedNode, path: String) -> Self {
        Self {
            node,
            identity: FetchIdentity::Path(path),
            tree: None,
            download: None,
        }
    }

    pub(super) fn with_tree(self, dir: TempDir, root: PathBuf) -> Self {
        Self {
            tree: Some(FetchedTree { _dir: dir, root }),
            ..self
        }
    }

    pub(super) fn with_download(self, download: Download) -> Self {
        Self {
            download: Some(download),
            ..self
        }
    }

    /// lets `nix build` skip the download when the resolver's fetcher checks
    /// the store first
    pub fn add_to_store(&self, name: &str) {
        let Some(ref tree) = self.tree else {
            return;
        };
        if !nix::seeds_store() {
            return;
        }
        if let Err(err) = StorePath::add_source(&tree.root) {
            record_fetch_warning(format!(
                "could not add {name} to the nix store, the build will download it again: {}",
                report_line(&err)
            ));
        }
    }

    /// `dir` is where the pin's tree is read from, as pins.toml has it
    pub fn offer_archive(mut self, dir: Option<&str>) -> Self {
        let anonymous = matches!(self.node, LockedNode::Tarball { .. }) || self.node.is_public();
        let fit = self.download.take().filter(|download| {
            download.single_dir
                && anonymous
                && self
                    .tree
                    .as_ref()
                    .is_some_and(|tree| !has_tack(&tree.root, dir))
        });
        self.node.set_archive(fit.map(|download| {
            Archive {
                hash:     download.sha256,
                out_hash: download.out_hash,
                extra:    BTreeMap::new(),
            }
        }));
        self
    }

    pub const fn take_tree(&mut self) -> Option<FetchedTree> {
        self.tree.take()
    }

    pub const fn tree(&self) -> Option<&FetchedTree> {
        self.tree.as_ref()
    }

    pub const fn node(&self) -> &LockedNode {
        &self.node
    }

    pub fn into_parts(self) -> (LockedNode, FetchIdentity) {
        (self.node, self.identity)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchIdentity {
    Rev(String),
    ContentHash(String),
    ImmutableUrl(String),
    Path(String),
}

impl FetchIdentity {
    pub fn as_str(&self) -> &str {
        match *self {
            Self::Rev(ref value)
            | Self::ContentHash(ref value)
            | Self::ImmutableUrl(ref value)
            | Self::Path(ref value) => value,
        }
    }
}

impl AsRef<str> for FetchIdentity {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<FetchIdentity> for String {
    fn from(identity: FetchIdentity) -> Self {
        match identity {
            FetchIdentity::Rev(value)
            | FetchIdentity::ContentHash(value)
            | FetchIdentity::ImmutableUrl(value)
            | FetchIdentity::Path(value) => value,
        }
    }
}

pub(super) fn current_rev(source: &Source) -> Result<String> {
    match *source {
        Source::Github {
            ref owner,
            ref repo,
            ref reff,
            rev: ref pinned,
        } => github::current_rev(owner, repo, reff.as_deref(), pinned.as_deref()),
        Source::Gitlab {
            ref host,
            ref owner,
            ref repo,
            ref reff,
            rev: ref pinned,
        } => gitlab::current_rev(host, owner, repo, reff.as_deref(), pinned.as_deref()),
        Source::Git { .. } => {
            let target = source
                .git_target()
                .context("git-backed source missing git target")?;
            if target.rev.is_none()
                && let Some(rev) = forge_resolve_ref(target.url.as_ref(), target.reff)
            {
                return Ok(rev);
            }
            git::current_rev(target.url.as_ref(), target.reff, target.rev)
        },
        Source::Tarball { ref url } => {
            let http = HttpClient::global();
            let (resp, immutable) = http
                .through_redirects(url, true)
                .or_else(|_| http.through_redirects(url, false))
                .with_context(|| format!("probe {url}"))?;
            Ok(immutable_url_of(&resp, immutable, url))
        },
        // a file is its url, fetched again only when that changes
        Source::File { ref url } | Source::Path { path: ref url } => Ok(url.clone()),
    }
}

/// whether `url` is a `file://` git remote, which has no tags to list over the
/// wire
pub fn is_local_url(url: &str) -> bool {
    git::is_local_url(url)
}

pub fn list_tags(source: &Source) -> Result<Vec<RemoteTag>> {
    Ok(git::list_tags(&tag_remote(source)?)?)
}

/// the committer times of commits in a tag-following source, in seconds, or
/// [`None`] with a warning when they can't be read
pub fn commit_times(source: &Source, revs: &[&str]) -> Option<Vec<i64>> {
    let times = tag_remote(source).and_then(|url| Ok(git::commit_times(&url, revs)?));
    times
        .inspect_err(|err| {
            record_fetch_warning(format!(
                "can't date the tags that tie on version, ranking them by name: {}",
                report_line(err)
            ));
        })
        .ok()
}

fn tag_remote(source: &Source) -> Result<String> {
    Ok(match *source {
        Source::Github {
            ref owner,
            ref repo,
            ..
        } => clone_url("github.com", owner, repo),
        Source::Git { .. } | Source::Gitlab { .. } => {
            source
                .git_target()
                .context("git-backed source missing git target")?
                .url
                .into_owned()
        },
        Source::Tarball { .. } | Source::File { .. } | Source::Path { .. } => {
            user_bail!("tag following needs a github, gitlab, or git source")
        },
    })
}

fn forge_resolve_ref(url: &str, reff: Option<&str>) -> Option<String> {
    let repo = forge::detect_git_url(url)?;
    forge::resolve_ref(repo.kind, &repo.host, &repo.owner, &repo.repo, reff)
        .ok()
        .flatten()
}

pub fn fetch_fixed_pin(name: &str, url: &str, unpack: Option<Unpack>) -> Result<FetchedPin> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        user_bail!("fixed pins require a plain http(s) URL, got: {url}");
    }
    let (mut resp, immutable) = HttpClient::global()
        .through_redirects(url, false)
        .with_context(|| format!("GET {url}"))?;
    let immutable_url = immutable_url_of(&resp, immutable, url);
    let mut staged = staging_dir().and_then(|dir| {
        let file = dir.path().join(name);
        File::create(&file)
            .map(|out| (dir, file.clone(), out))
            .map_err(|err| format!("create {}: {err}", file.display()))
    });
    let mut body = HashingReader::new(resp.body_mut().as_reader());
    let mut chunk = vec![0_u8; 1 << 16];
    loop {
        let read = body
            .read(&mut chunk)
            .with_context(|| format!("read body of {url}"))?;
        if read == 0 {
            break;
        }
        if let Ok((_, ref file, ref mut out)) = staged
            && let Err(err) = out.write_all(chunk.get(..read).unwrap_or_default())
        {
            staged = Err(format!("write {}: {err}", file.display()));
        }
    }

    // the resolver's builtin:fetchurl derivation is named after the pin, so
    // adding the file under that name fills its output and nix skips the
    // download, until a gc collects the unrooted path
    let stored = staged
        .and_then(|(_dir, file, _)| StorePath::add_flat(&file).map_err(|err| report_line(&err)));
    if let Err(err) = stored {
        record_fetch_warning(format!(
            "could not add {name} to the nix store, the build will download it again: {err}"
        ));
    }

    // redirected immutable urls may lose the archive extension
    let kind = unpack.unwrap_or_else(|| {
        if Unpack::detect(url) == Unpack::Tarball
            || Unpack::detect(&immutable_url) == Unpack::Tarball
        {
            Unpack::Tarball
        } else {
            Unpack::File
        }
    });

    let sha256 = body.finish()?;
    let node = LockedNode::new_fixed(immutable_url, sha256.clone(), kind.as_str());
    Ok(FetchedPin::content_hash(node, sha256))
}

/// an interrupted update never drops its [`TempDir`], so sweep staging dirs
/// nothing has written to for an hour
fn staging_dir() -> Result<TempDir, String> {
    const PREFIX: &str = "fixed-";
    const STALE: Duration = Duration::from_hours(1);

    let base = etcetera::choose_base_strategy()
        .map_err(|err| err.to_string())?
        .cache_dir()
        .join("tack");
    fs::create_dir_all(&base).map_err(|err| format!("create {}: {err}", base.display()))?;

    let modified = |path: &Path| fs::metadata(path).and_then(|meta| meta.modified()).ok();
    for entry in fs::read_dir(&base).into_iter().flatten().flatten() {
        let dir = entry.path();
        if !entry.file_name().to_string_lossy().starts_with(PREFIX) {
            continue;
        }
        let newest = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|file| modified(&file.path()))
            .chain(modified(&dir))
            .max();
        if newest.is_some_and(|at| at.elapsed().is_ok_and(|age| age > STALE)) {
            drop(fs::remove_dir_all(&dir));
        }
    }

    tempfile::Builder::new()
        .prefix(PREFIX)
        .tempdir_in(&base)
        .map_err(|err| format!("create a staging dir: {err}"))
}

pub fn fetch_verified_tree_into(node: &LockedNode, dir: &Path) -> Result<PathBuf> {
    let root = fetch_locked_tree_into(node, dir)?;
    if let Some(expected) = node.hash() {
        let actual = nar::hash_path(&root)?;
        if actual != expected {
            bail!("the fetched source hashes to {actual}, but the lock has {expected}");
        }
    }
    Ok(root)
}

pub fn fetch_locked_tree_into(node: &LockedNode, dir: &Path) -> Result<PathBuf> {
    match *node {
        LockedNode::Github {
            ref owner,
            ref repo,
            rev: ref locked_rev,
            ..
        } => {
            let resolved_rev = locked_rev.as_deref().context("github node missing rev")?;
            github::fetch_locked_tree_into(owner, repo, resolved_rev, dir)
        },
        LockedNode::Git {
            ref url,
            ref reff,
            ref rev,
            submodules,
            ..
        } => git::fetch_tree_into(url, reff.as_deref(), rev.as_deref(), submodules, dir),
        LockedNode::Tarball { ref url, .. } => {
            let mut resp = HttpClient::global()
                .call_netrc(url)
                .with_context(|| format!("GET {url}"))?;
            // the lock keeps the immutable url, which often drops the extension
            let (sniffed, body) = sniff_reader(resp.body_mut().as_reader())?;
            let Some(format) = sniffed.or_else(|| detect_tar_format(url).ok()) else {
                user_bail!("{url} doesn't serve a gzip, xz, zstd or tar archive");
            };
            unpack_tar_stream(body, format, dir)
        },
        LockedNode::Gitlab {
            ref host,
            ref owner,
            ref repo,
            rev: ref locked_rev,
            ..
        } => {
            let resolved_rev = locked_rev.as_deref().context("gitlab node missing rev")?;
            gitlab::download_archive(host, owner, repo, resolved_rev, dir)
        },
        LockedNode::File { .. }
        | LockedNode::Fixed { .. }
        | LockedNode::Indirect { .. }
        | LockedNode::Path { .. } => {
            bail!("cannot inspect tree for lock type '{}'", node.kind())
        },
    }
}

/// [`None`] when `node` has no git remote to read from
pub fn fetch_locked_scan_files(
    node: &LockedNode,
    paths: &[&str],
) -> FetchResult<Option<Vec<Option<String>>>> {
    let Some((url, rev)) = commit_url(node) else {
        return Ok(None);
    };
    git::fetch_scan_files(&url, rev, paths).map(Some)
}

pub fn fetch_tree_into(source: &Source, submodules: bool, dir: &Path) -> Result<PathBuf> {
    let resolved = downgrade_forge_for_submodules(source, submodules);
    match *resolved {
        Source::Github {
            ref owner,
            ref repo,
            ref reff,
            rev: ref pinned,
        } => github::fetch_tree_into(owner, repo, reff.as_deref(), pinned.as_deref(), dir),
        Source::Gitlab {
            ref host,
            ref owner,
            ref repo,
            ..
        } => {
            let rev = current_rev(resolved.as_ref())
                .with_context(|| format!("resolve gitlab ref for {host}/{owner}/{repo}"))?;
            gitlab::download_archive(host, owner, repo, &rev, dir)
        },
        Source::Git { .. } => {
            let target = resolved
                .git_target()
                .context("git-backed source missing git target")?;
            git::fetch_tree_into(
                target.url.as_ref(),
                target.reff,
                target.rev,
                submodules,
                dir,
            )
        },
        Source::Tarball { ref url } => {
            let mut resp = HttpClient::global()
                .call_netrc(url.as_str())
                .with_context(|| format!("GET {url}"))?;
            let format = detect_tar_format(url).with_context(|| format!("tarball {url}"))?;
            unpack_tar_stream(resp.body_mut().as_reader(), format, dir)
        },
        Source::Path { .. } => bail!("cannot fetch a tree for a local path pin"),
        Source::File { .. } => bail!("cannot fetch a tree for a file pin"),
    }
}

/// on nix, an unpatched private github pin and every gitlab and network git
/// pin are fetched by nix itself, since its fetchTree reads only nix's cache
pub fn fetch_pin(source: &Source, submodules: bool, patched: bool) -> Result<FetchedPin> {
    let resolved = downgrade_forge_for_submodules(source, submodules);
    match *resolved {
        Source::Github {
            ref owner,
            ref repo,
            ref reff,
            rev: ref pinned,
        } => github::fetch_pin(owner, repo, reff.as_deref(), pinned.clone(), patched),
        Source::Gitlab {
            ref host,
            ref owner,
            ref repo,
            ..
        } => fetch_gitlab_archive_pin(resolved.as_ref(), host, owner, repo, patched),
        Source::Git { .. } => {
            let target = resolved
                .git_target()
                .context("git-backed source missing git target")?;
            if !patched
                && !is_local_url(target.url.as_ref())
                && nix::fetches_past_store()
                && let Some(pin) =
                    fetch_git_by_nix(&target.url, target.reff, target.rev, submodules)
            {
                return Ok(pin);
            }
            let checkout =
                git::fetch_pin_checkout(target.url.as_ref(), target.reff, target.rev, submodules)?;
            git_pin_from_checkout(resolved.as_ref(), checkout, submodules)
        },
        Source::Tarball { ref url } => {
            let (mut resp, immutable) = HttpClient::global()
                .through_redirects(url.as_str(), false)
                .with_context(|| format!("GET {url}"))?;
            let immutable_url = immutable_url_of(&resp, immutable, url);
            let link_modified = immutable_last_modified(&immutable_url);
            let last_modified = link_modified
                .or_else(|| {
                    resp.headers()
                        .get("Last-Modified")
                        .and_then(|header| header.to_str().ok())
                        .and_then(|header| epoch_from_http_date(header).ok())
                })
                .unwrap_or(0);
            let format = detect_tar_format(&immutable_url)
                .or_else(|_| detect_tar_format(url))
                .with_context(|| format!("tarball {url}"))?;

            let served_directly = with_sorted_query(&resp.get_uri().to_string()) == immutable_url;
            let dir = tempfile::tempdir()?;
            let Unpacked {
                root,
                sha256,
                single_dir,
            } = unpack_hashed(resp.body_mut().as_reader(), format, dir.path())?;
            let (nar_hash, out_hash) = nar::hash_path_and_wrapped(&root, "source")?;
            // record a shipped rev so fetchTree exposes rev/shortRev
            let node = git_revision_of(&root).map_or_else(
                || LockedNode::new_tarball(immutable_url.clone(), nar_hash.clone(), last_modified),
                |rev| {
                    let newest = link_modified.or_else(|| i64::try_from(newest_mtime(&root)?).ok());
                    LockedNode::new_tarball_with_rev(
                        immutable_url.clone(),
                        rev,
                        nar_hash.clone(),
                        newest,
                    )
                },
            );
            let pin = FetchedPin::immutable_url(node, immutable_url);
            let downloaded = if served_directly {
                pin.with_download(Download::new(sha256, single_dir, out_hash))
            } else {
                pin
            };
            Ok(downloaded.with_tree(dir, root))
        },
        Source::File { ref url } => fetch_file_pin(url),
        // a path is locked as where it is, with one stat to see it's there
        // and never a walk of its tree, which on a big checkout cost a stat
        // of every file and failed on any unreadable dir in it
        Source::Path { ref path } => {
            let target = Path::new(path);
            let node = if target.is_absolute() {
                let meta = fs::metadata(target).with_context(|| format!("stat path pin {path}"))?;
                LockedNode::new_path_modified(path.clone(), meta.mtime())
            } else {
                LockedNode::new_path(path.clone(), None)
            };
            Ok(FetchedPin::path(node, path.clone()))
        },
    }
}

/// nix locks a file as it fetches one, so it locks it here too
fn fetch_file_pin(url: &str) -> Result<FetchedPin> {
    let tree = nix::fetch_tree(&TreeAttrs::File { url })
        .with_context(|| format!("fetch the file {url} with nix"))?;
    let node = LockedNode::File {
        url:           url.to_owned(),
        nar_hash:      Some(tree.nar_hash),
        // nix gives a local file none, as flake.lock then has it
        last_modified: (tree.last_modified != 0).then_some(tree.last_modified),
        extra:         BTreeMap::new(),
    };
    Ok(FetchedPin::immutable_url(node, url.to_owned()))
}

/// whether a pin's tree has a tack project where the resolver looks for
/// one: at its root, or under its `dir`; never a search of the tree
fn has_tack(root: &Path, dir: Option<&str>) -> bool {
    let at_root = root.join(".tack/pins.toml").exists();
    let in_dir = dir
        .filter(|sub| !sub.is_empty())
        .is_some_and(|sub| root.join(sub).join(".tack/pins.toml").exists());
    at_root || in_dir
}

/// forge archives cannot represent submodules
fn downgrade_forge_for_submodules(source: &Source, submodules: bool) -> Cow<'_, Source> {
    if !submodules {
        return Cow::Borrowed(source);
    }
    match *source {
        Source::Github {
            ref owner,
            ref repo,
            ref reff,
            ref rev,
        } => {
            Cow::Owned(Source::Git {
                url:  clone_url("github.com", owner, repo),
                reff: reff.clone(),
                rev:  rev.clone(),
            })
        },
        Source::Gitlab {
            ref host,
            ref owner,
            ref repo,
            ref reff,
            ref rev,
        } => {
            Cow::Owned(Source::Git {
                url:  clone_url(host, owner, repo),
                reff: reff.clone(),
                rev:  rev.clone(),
            })
        },
        Source::Git { .. } | Source::Tarball { .. } | Source::File { .. } | Source::Path { .. } => {
            Cow::Borrowed(source)
        },
    }
}

fn fetch_gitlab_archive_pin(
    source: &Source,
    host: &str,
    owner: &str,
    repo: &str,
    patched: bool,
) -> Result<FetchedPin> {
    let rev = current_rev(source)
        .with_context(|| format!("resolve gitlab ref for {host}/{owner}/{repo}"))?;
    if !patched && nix::fetches_past_store() {
        let attrs = TreeAttrs::Gitlab {
            host,
            owner,
            repo,
            rev: &rev,
        };
        if let Some(tree) = fetch_by_nix(&attrs, &format!("{host}/{owner}/{repo}")) {
            let node = LockedNode::new_gitlab(
                host,
                owner,
                repo,
                rev.clone(),
                tree.nar_hash,
                tree.last_modified,
            );
            return Ok(FetchedPin::rev(node, rev));
        }
    }
    let dir = tempfile::tempdir()?;
    let root = gitlab::download_archive(host, owner, repo, &rev, dir.path())?;
    let nar_hash = nar::hash_path(&root)?;
    let last_modified =
        gitlab::commit_last_modified(host, owner, repo, &rev).unwrap_or_else(|| {
            record_fetch_warning(format!(
                "could not fetch lastModified for gitlab {host}/{owner}/{repo}@{rev}; using 0"
            ));
            0
        });
    let node = LockedNode::new_gitlab(host, owner, repo, rev.clone(), nar_hash, last_modified);
    Ok(FetchedPin::rev(node, rev).with_tree(dir, root))
}

/// [`None`] with a warning when nix can't fetch it, so tack downloads it
/// instead
pub(super) fn fetch_by_nix(attrs: &TreeAttrs<'_>, what: &str) -> Option<NixTree> {
    nix::fetch_tree(attrs)
        .inspect_err(|err| {
            record_fetch_warning(format!(
                "nix could not fetch {what}, so `nix build` will likely fail on it too: {}",
                report_line(err)
            ));
        })
        .ok()
}

fn fetch_git_by_nix(
    url: &str,
    reff: Option<&str>,
    pinned: Option<&str>,
    submodules: bool,
) -> Option<FetchedPin> {
    let (rev, refname) = match pinned {
        Some(rev) => (rev.to_owned(), reff.unwrap_or("HEAD").to_owned()),
        None => git::resolve_tip_ref(url, reff).ok()?,
    };
    let attrs = TreeAttrs::Git {
        url,
        reff: &refname,
        rev: &rev,
        submodules,
        shallow: true,
    };
    let tree = fetch_by_nix(&attrs, url)?;
    let node = LockedNode::new_git(
        url,
        refname,
        rev.clone(),
        tree.nar_hash,
        tree.last_modified,
        submodules,
    );
    Some(FetchedPin::rev(node, rev))
}

fn git_pin_from_checkout(
    source: &Source,
    checkout: git::PinCheckout,
    submodules: bool,
) -> Result<FetchedPin> {
    let node = match *source {
        Source::Git { ref url, .. } => {
            LockedNode::new_git(
                url,
                checkout.refname,
                checkout.rev.clone(),
                checkout.nar_hash,
                checkout.last_modified,
                submodules,
            )
        },
        Source::Github { .. }
        | Source::Gitlab { .. }
        | Source::Tarball { .. }
        | Source::File { .. }
        | Source::Path { .. } => {
            bail!("non-git source cannot be locked from git checkout")
        },
    };

    let root = checkout.dir.path().to_path_buf();
    Ok(FetchedPin::rev(node, checkout.rev).with_tree(checkout.dir, root))
}

fn immutable_url_of(
    resp: &ureq_http::Response<Body>,
    immutable: Option<String>,
    fallback: &str,
) -> String {
    let url = immutable.unwrap_or_else(|| {
        let uri = resp.get_uri().to_string();
        // a redirect to another host is usually a signed download link that
        // expires
        if uri.is_empty() || host_of(&uri) != host_of(fallback) {
            fallback.to_owned()
        } else {
            uri
        }
    });
    with_sorted_query(&url)
}

/// nix stores tarball cache entries key-sorted but looks them up as supplied
/// so channels with `?rev=..&lastModified=..` always miss
/// waiting on <https://github.com/NixOS/nix/pull/16639> for a fix
fn with_sorted_query(url: &str) -> String {
    let (base, Some(query)) = split_query_fragment(url) else {
        return url.to_owned();
    };
    let fragment = url.find('#').and_then(|at| url.get(at..)).unwrap_or("");
    let mut pairs: Vec<&str> = query.split('&').collect();
    pairs.sort_by_key(|pair| pair.split_once('=').map_or(*pair, |(key, _)| key));
    format!("{base}?{}{fragment}", pairs.join("&"))
}

/// channel tarballs stamp every mtime 1980
fn immutable_last_modified(url: &str) -> Option<i64> {
    split_query_fragment(url)
        .1?
        .split('&')
        .find_map(|pair| pair.strip_prefix("lastModified="))?
        .parse()
        .ok()
}

fn host_of(url: &str) -> Option<&str> {
    url.split_once("://")?.1.split(['/', '?', '#']).next()
}

/// embedded `.git-revision`, if present and a plausible git object id
fn git_revision_of(root: &Path) -> Option<String> {
    let contents = fs::read_to_string(root.join(".git-revision")).ok()?;
    let rev = contents.trim();
    let looks_like_rev =
        (7..=64).contains(&rev.len()) && rev.bytes().all(|byte| byte.is_ascii_hexdigit());
    looks_like_rev.then(|| rev.to_owned())
}

/// [`None`] when the node isn't a git commit, so it has nothing to be signed
pub fn commit_object(node: &LockedNode) -> Result<Option<CommitObject>> {
    if let LockedNode::Github {
        ref owner,
        ref repo,
        rev: Some(ref rev),
        ..
    } = *node
        && token_for_host("github.com").is_some()
        && let Some(commit) =
            api_commits(owner, repo, from_ref(rev))?.and_then(|mut commits| commits.pop())
    {
        return Ok(Some(commit));
    }
    let Some((url, rev)) = commit_url(node) else {
        return Ok(None);
    };
    Ok(Some(git::commit_object(&url, rev)?))
}

/// [`None`] when the node isn't a git commit
pub fn commit_range(anchor: &str, node: &LockedNode) -> Result<Option<CommitRange>> {
    if let LockedNode::Github {
        ref owner,
        ref repo,
        rev: Some(ref rev),
        ..
    } = *node
        && let Some(range) = api_range(owner, repo, anchor, rev)?
    {
        return Ok(Some(range));
    }
    let Some((url, rev)) = commit_url(node) else {
        return Ok(None);
    };
    let range = git::commit_range(&url, anchor, rev)?;
    if matches!(range, CommitRange::TooLarge)
        && matches!(*node, LockedNode::Github { .. })
        && token_for_host("github.com").is_none()
    {
        record_token_hint("github.com");
    }
    Ok(Some(range))
}

fn api_unavailable(owner: &str, repo: &str, err: &FetchError) {
    record_fetch_warning(format!(
        "github api could not list or read commits of {owner}/{repo} ({}); falling back to git",
        printable(&err.to_string())
    ));
}

/// [`None`] when the api can't answer and git should be asked instead, while
/// contents github gets wrong or leaves unsigned are errors
fn api_commits(owner: &str, repo: &str, oids: &[String]) -> Result<Option<Vec<CommitObject>>> {
    let found = match github_commits::signed_commits(HttpClient::global(), owner, repo, oids) {
        Ok(found) => found,
        Err(err) => {
            api_unavailable(owner, repo, &err);
            return Ok(None);
        },
    };
    found
        .into_iter()
        .map(|(oid, signature)| {
            let Some(signed) = signature else {
                user_bail!(
                    "commit {} is not signed",
                    printable(oid.get(..7).unwrap_or(&oid))
                );
            };
            Ok(github_commits::commit_object(&oid, &signed))
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .collect::<FetchResult<Vec<_>>>()
        .map_or_else(
            |err| {
                api_unavailable(owner, repo, &err);
                Ok(None)
            },
            |commits| Ok(Some(commits)),
        )
}

fn api_range(owner: &str, repo: &str, anchor: &str, rev: &str) -> Result<Option<CommitRange>> {
    if token_for_host("github.com").is_none() {
        return Ok(None);
    }
    let listed = match github_commits::compare_range(HttpClient::global(), owner, repo, anchor, rev)
    {
        Ok(listed) => listed,
        Err(err) => {
            api_unavailable(owner, repo, &err);
            return Ok(None);
        },
    };
    Ok(match listed {
        github_commits::ApiRange::Commits(oids) => {
            match api_commits(owner, repo, &oids)? {
                Some(commits) => Some(CommitRange::Commits(commits)),
                None => return Ok(None),
            }
        },
        github_commits::ApiRange::Ancestor => Some(CommitRange::Ancestor),
        github_commits::ApiRange::Diverged => Some(CommitRange::Diverged),
        github_commits::ApiRange::TooLarge => Some(CommitRange::TooLarge),
    })
}

fn commit_url(node: &LockedNode) -> Option<(String, &str)> {
    let (url, rev) = match *node {
        LockedNode::Github {
            ref owner,
            ref repo,
            rev: Some(ref rev),
            ..
        } => (clone_url("github.com", owner, repo), rev),
        LockedNode::Gitlab {
            ref host,
            ref owner,
            ref repo,
            rev: Some(ref rev),
            ..
        } => (clone_url(host, owner, repo), rev),
        LockedNode::Git {
            ref url,
            rev: Some(ref rev),
            ..
        } => (url.clone(), rev),
        LockedNode::Github { rev: None, .. }
        | LockedNode::Gitlab { rev: None, .. }
        | LockedNode::Git { rev: None, .. }
        | LockedNode::Tarball { .. }
        | LockedNode::File { .. }
        | LockedNode::Fixed { .. }
        | LockedNode::Indirect { .. }
        | LockedNode::Path { .. } => return None,
    };
    Some((url, rev.as_str()))
}

/// the nixpkgs repo a NixOS channel tarball was built from, [`None`] for any
/// other tarball
pub fn channel_repo(url: &str) -> Option<Source> {
    let host = url.strip_prefix("https://")?.split('/').next()?;
    ["channels.nixos.org", "releases.nixos.org"]
        .contains(&host)
        .then(|| {
            Source::Github {
                owner: "NixOS".to_owned(),
                repo:  "nixpkgs".to_owned(),
                reff:  None,
                rev:   None,
            }
        })
}

/// the nixpkgs commit behind a channel tarball, which the channel publishes as
/// `git-revision` beside it
pub fn channel_rev(url: &str) -> Option<String> {
    channel_repo(url)?;
    let (dir, _) = url.split(['?', '#']).next()?.rsplit_once('/')?;
    let text = raw(&format!("{dir}/git-revision"), None).ok()?;
    let rev = text.trim();
    (rev.len() == 40 && rev.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| rev.to_owned())
}

/// whether `url` answers a HEAD request with success, after redirects
pub fn serves(url: &str) -> bool {
    // Forgejo redirects assets to S3 urls presigned for GET
    let http = HttpClient::global();
    http.call(http.get_netrc(url).header("Range", "bytes=0-0"))
        .is_ok_and(|resp| resp.status().is_success())
}

/// whether tack holds a token for `host`, since forges answer a request for a
/// private repo without one as if it didn't exist
pub fn has_token(host: &str) -> bool {
    token_for_host(host).is_some()
}

pub fn raw(url: &str, credential_host: Option<&str>) -> FetchResult<String> {
    HttpClient::global().raw_text(url, credential_host)
}

/// anonymous 404s from an authoritative forge also mean a private repo
pub fn forge_miss_untrusted(forge: &Forge) -> bool {
    forge.authoritative()
        && forge
            .credential_host()
            .is_none_or(|host| token_for_host(host).is_none())
}

/// `url` must be on `host`, the only place its credential is sent
/// [`None`] when the locked tree has no file at `path`
pub fn locked_file(node: &LockedNode, path: &str) -> Result<Option<String>> {
    read_locked_file(node, path, true)
}

/// [`locked_file`] without the full tree download, so [`None`] also when only
/// a full download could read `path`
pub fn locked_scan_file(node: &LockedNode, path: &str) -> Result<Option<String>> {
    read_locked_file(node, path, false)
}

fn read_locked_file(node: &LockedNode, path: &str, full_tree: bool) -> Result<Option<String>> {
    let mut anonymous_miss = None;
    if let (Some(forge), Some(rev)) = (Forge::from_locked(node), node.forge_rev()) {
        match forge_raw_file(&forge, rev, path) {
            Ok(raw) if reads_as_its_kind(path, &raw) => return Ok(Some(raw)),
            // a repo that reads at this rev hides nothing, so its miss is
            // real. One where nothing reads may be private, gone, or a forge
            // whose raw files don't answer, so git asks the repo itself,
            // which settles it either way, or fails saying why
            Err(FetchError::NotFound { .. }) if repo_reads(&forge, rev, path) => return Ok(None),
            Err(FetchError::NotFound { .. }) if forge_miss_untrusted(&forge) => {
                anonymous_miss = Some(forge);
            },
            // ssh remotes and private repos have no raw file url that
            // answers, and a symlinked file reads raw as its target's path,
            // which the tree follows
            Ok(_) | Err(_) => {},
        }
    }
    let found = if full_tree {
        locked_tree_file(node, path)
    } else {
        sparse_file(node, path, anonymous_miss.is_some())
    };
    match anonymous_miss {
        Some(forge) => found.with_context(|| private_repo_hint(forge.base())),
        None => found,
    }
}

/// whether `raw` parses as the kind of file `path` names, JSON or TOML, as
/// a symlink's raw text, its target's path, doesn't
fn reads_as_its_kind(path: &str, raw: &str) -> bool {
    match Path::new(path).extension().and_then(OsStr::to_str) {
        Some("json" | "lock") => serde_json::from_str::<IgnoredAny>(raw).is_ok(),
        Some("toml") => raw.parse::<toml_edit::DocumentMut>().is_ok(),
        _ => true,
    }
}

/// whether a file most repos have, the `flake.nix` beside `path` or the
/// README, reads raw at `rev`, so a miss of `path` there is believed
fn repo_reads(forge: &Forge, rev: &str, path: &str) -> bool {
    let dir = path
        .split_once(".tack/")
        .map_or_else(|| path.trim_end_matches("flake.lock"), |(dir, _)| dir);
    let beside = format!("{dir}flake.nix");
    [beside.as_str(), "README.md"]
        .into_iter()
        .filter(|&canary| canary != path)
        .any(|canary| forge_raw_file(forge, rev, canary).is_ok())
}

pub fn private_repo_hint(base: &str) -> String {
    format!(
        "{} not readable anonymously, the repository may be private (set GITHUB_TOKEN or \
         GH_TOKEN, GITLAB_TOKEN for gitlab, or TACK_NIX_CONF_TOKENS=1)",
        printable(base)
    )
}

fn sparse_file(node: &LockedNode, path: &str, anonymous_miss: bool) -> Result<Option<String>> {
    match fetch_locked_scan_files(node, &[path]) {
        Ok(Some(files)) => Ok(files.into_iter().next().flatten()),
        Ok(None) if anonymous_miss => bail!("no git remote to read {path} from"),
        // only a full download reads ssh remotes
        Ok(None) | Err(FetchError::SparseUnsupported(_)) => Ok(None),
        Err(err) => Err(err).erase(),
    }
}

fn locked_tree_file(node: &LockedNode, path: &str) -> Result<Option<String>> {
    // why git couldn't read it, when it tried and failed rather than having
    // no way to, as that is often what says why the download fails too
    let mut sparse_failure = None;
    if !path.contains('/') {
        match fetch_locked_scan_files(node, &[path]) {
            Ok(Some(files)) => {
                if let Some(raw) = files.into_iter().next() {
                    return Ok(raw);
                }
            },
            Ok(None) | Err(FetchError::SparseUnsupported(_)) => {},
            Err(err) => sparse_failure = Some(err),
        }
    }
    let scratch = tempfile::tempdir()?;
    let root = match fetch_verified_tree_into(node, scratch.path()) {
        Ok(root) => root,
        Err(err) => {
            return Err(match sparse_failure.map(|why| one_line(&why.to_string())) {
                Some(why) if !report_line(&err).contains(&why) => {
                    err.context(format!("{why}; then downloading the tree failed too"))
                },
                Some(_) | None => err,
            });
        },
    };
    read_in_tree(&root, path)
        .with_context(|| format!("read {path}"))
        .erase()
}

/// `path` in the tree at `tree`, [`None`] when either doesn't exist; a
/// symlink is followed only while it stays inside the tree, so a source
/// can't have tack read a file of the user's
pub fn read_in_tree(tree: &Path, path: &str) -> io::Result<Option<String>> {
    let Some(root) = found(tree.canonicalize())? else {
        return Ok(None);
    };
    let Some(file) = found(root.join(path).canonicalize())? else {
        return Ok(None);
    };
    if !file.starts_with(&root) {
        return Err(io::Error::other(format!("{path} links outside its tree")));
    }
    found(fs::read_to_string(file))
}

fn found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub fn forge_raw_file(forge: &Forge, rev: &str, path: &str) -> FetchResult<String> {
    let raw_file = forge.raw_file_url(rev, path);
    let body = raw(&raw_file.url, forge.credential_host())?;
    match raw_file.decoder {
        Some(decode) => {
            decode(&body).map_err(|source| {
                FetchError::Decode {
                    what: path.to_owned(),
                    source,
                }
            })
        },
        None => Ok(body),
    }
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
