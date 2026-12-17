// SPDX-License-Identifier: EUPL-1.2

mod apply;
pub mod source;
pub mod store;

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{
        Component,
        Path,
        PathBuf,
    },
};

use apply::SourceTree;
use data_encoding::HEXLOWER;
use hmac_sha256::Hash as Sha256;
use misstep::{
    OptionExt as _,
    Result,
    ResultExt as _,
    bail,
};
use source::PatchSource;
use store::StorePath;
use thiserror::Error;

use crate::{
    error::user_bail,
    fetch::{
        self,
        FetchedTree,
        newest_mtime,
    },
    history::HistoryStore,
    lock::{
        LockFile,
        LockedNode,
        PatchDigest,
        PatchedTree,
    },
    nar,
    project::{
        Project,
        write_atomic,
    },
    render::shell_word,
    report::{
        PullPatch,
        PullStatus,
    },
};

/// a patch that doesn't apply to the new tree, which a newer version of a
/// downloaded one might
#[derive(Debug, Error)]
#[error("apply {patch}{rejects}: {cause}")]
pub struct NotApplied {
    patch:   String,
    rejects: String,
    cause:   String,
}

impl NotApplied {
    pub fn patch(&self) -> &str {
        &self.patch
    }
}

struct PatchFile {
    source:     String,
    url:        Option<String>,
    file:       String,
    bytes:      Vec<u8>,
    head:       Option<String>,
    downloaded: bool,
}

impl PatchFile {
    fn read(project: &Project, source: &str, file: &str, head: Option<String>) -> Result<Self> {
        let path = project.dir().join(file);
        match fs::read(&path) {
            Ok(bytes) => {
                Ok(Self {
                    source: source.to_owned(),
                    url: None,
                    file: file.to_owned(),
                    bytes,
                    head,
                    downloaded: false,
                })
            },
            Err(err) => user_bail!("read patch {}: {err}", path.display()),
        }
    }
}

impl From<&PatchFile> for PatchDigest {
    fn from(patch: &PatchFile) -> Self {
        Self {
            source: patch.source.clone(),
            url:    patch.url.clone(),
            file:   patch.file.clone(),
            sha256: HEXLOWER.encode(&Sha256::hash(&patch.bytes)),
            head:   patch.head.clone(),
            extra:  BTreeMap::new(),
        }
    }
}

/// what a caller lets [`PatchedPin::settle`] do
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// reuse every vendored patch the lock knows and rebuild when anything
    /// changed, so a force-pushed pull request can't slip in
    Update,
    /// download remote patches again
    Refresh,
    /// rebuild exactly the locked tree and refuse anything else
    Restore,
}

pub enum Settled {
    Current,
    Restored,
    Rebuilt {
        tree:    PatchedTree,
        /// the sources of patches the new node already has, left out of `tree`
        dropped: Vec<String>,
    },
    /// the new node already has every patch, so the pin has no patched tree
    Dropped(Vec<String>),
    /// the same patches on the same node built a tree the lock hashes
    /// differently, as when patch application itself changed
    Rehashed(PatchedTree),
    /// the same tree, with its generated diff written again because the lock
    /// had none or the file no longer matched
    Rediffed(PatchedTree),
    Unpatched,
}

impl Settled {
    pub fn record_into(self, lock: &mut LockFile, pin: &str) -> bool {
        match self {
            Self::Current | Self::Restored => false,
            Self::Rebuilt { tree, .. } | Self::Rehashed(tree) | Self::Rediffed(tree) => {
                lock.set_patched(pin, Some(tree))
            },
            Self::Unpatched | Self::Dropped(_) => lock.set_patched(pin, None),
        }
    }

    pub fn dropped(&self) -> &[String] {
        match *self {
            Self::Rebuilt { ref dropped, .. } | Self::Dropped(ref dropped) => dropped,
            Self::Current
            | Self::Restored
            | Self::Rehashed(_)
            | Self::Rediffed(_)
            | Self::Unpatched => &[],
        }
    }
}

pub struct PatchedPin<'a> {
    project:  &'a Project,
    name:     &'a str,
    node:     &'a LockedNode,
    upstream: Option<FetchedTree>,
}

impl<'a> PatchedPin<'a> {
    pub const fn new(project: &'a Project, name: &'a str, node: &'a LockedNode) -> Self {
        Self {
            project,
            name,
            node,
            upstream: None,
        }
    }

    /// `upstream` must be the tree `node` was hashed from
    pub fn with_upstream(self, upstream: Option<FetchedTree>) -> Self {
        Self { upstream, ..self }
    }

    /// brings the patched tree of `node` in line with `sources`, where `locked`
    /// is the tree the lock holds for this pin and `moved` says it was built on
    /// another node, and vendors downloads only once they apply
    pub fn settle(
        mut self,
        sources: &[PatchSource],
        locked: Option<&PatchedTree>,
        moved: bool,
        droppable: &[String],
        mode: Mode,
    ) -> Result<Settled> {
        let name = self.name;
        if sources.is_empty() {
            unroot(self.project, name)?;
            remove_diff(self.project, name)?;
            return Ok(Settled::Unpatched);
        }
        if matches!(
            *self.node,
            LockedNode::Path { .. } | LockedNode::Indirect { .. }
        ) {
            user_bail!("patches need a github, gitlab, git or tarball pin");
        }
        let mut patches = self.collect(sources, locked, mode)?;
        let digests = patches.iter().map(PatchDigest::from).collect::<Vec<_>>();
        let current = locked.filter(|tree| !moved && tree.patches == digests);
        // a hand-edited or badly merged lock can name a hash the path doesn't
        // have
        let recorded = current
            .filter(|tree| tree.path.exists())
            .map(|tree| tree.path.recorded_nar_hash());
        let diff_path = self.project.dir().join(diff_file(name));
        let diffed = current.is_some_and(|tree| recorded_diff(&diff_path, tree));
        let hashed =
            current.is_some_and(|tree| recorded.flatten().is_none_or(|hash| hash == tree.nar_hash));
        let mut generated = None;
        let settled = match (current, mode) {
            (Some(tree), _)
                if tree.path.exists()
                    && hashed
                    && (diffed || mode == Mode::Restore && tree.diff.is_none()) =>
            {
                tree.path.root_at(&gcroot(self.project, name))?;
                Settled::Current
            },
            (Some(tree), Mode::Restore) if tree.path.exists() && !hashed => {
                user_bail!(
                    "the lock's narHash {} is not the patched tree's, run `tack update {name}`",
                    tree.nar_hash
                )
            },
            (Some(tree), Mode::Restore) => {
                let (rebuilt, diff) = self.build(&patches, digests, Some(&tree.nar_hash))?;
                if rebuilt.diff == tree.diff {
                    generated = Some(diff);
                } else {
                    eprintln!(
                        "tack: {name}: the lock has no diff this tack writes, run `tack update \
                         {name}` so nix can build the tree without tack"
                    );
                }
                Settled::Restored
            },
            (Some(tree), Mode::Update | Mode::Refresh) => {
                let (rebuilt, diff) = self.build(&patches, digests, None)?;
                generated = Some(diff);
                if rebuilt.nar_hash != tree.nar_hash {
                    Settled::Rehashed(rebuilt)
                } else if rebuilt.diff != tree.diff || !diffed {
                    Settled::Rediffed(PatchedTree {
                        last_modified: tree.last_modified,
                        extra: tree.extra.clone(),
                        ..rebuilt
                    })
                } else {
                    Settled::Restored
                }
            },
            (None, Mode::Restore) => {
                user_bail!("the patches no longer match the lock, run `tack update {name}`")
            },
            (None, Mode::Update | Mode::Refresh) => {
                let own = moved.then_some(droppable);
                let (rebuilt, diff) = self.rebuild(&mut patches, digests, sources, own)?;
                generated = diff;
                rebuilt
            },
        };
        if let Some(diff) = generated {
            write_diff(&diff_path, &diff)?;
        }
        // a vendored file whose source now vendors elsewhere, as when a
        // shorturl alias was repointed, is left over
        let orphans = locked
            .into_iter()
            .flat_map(|tree| &tree.patches)
            .filter(|digest| digest.url.is_some())
            .filter(|digest| patches.iter().all(|patch| patch.file != digest.file));
        for digest in orphans {
            remove_stale(&self.project.dir().join(&digest.file))?;
        }
        for patch in &patches {
            if patch.downloaded {
                let target = self.project.dir().join(&patch.file);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_atomic(&target, &patch.bytes)?;
            }
            remove_stale(&self.project.dir().join(format!("{}.rej", patch.file)))?;
        }
        if !settled.dropped().is_empty() {
            let _ = fs::remove_dir(self.project.patches_dir().join(name));
        }
        Ok(settled)
    }

    fn collect(
        &self,
        sources: &[PatchSource],
        locked: Option<&PatchedTree>,
        mode: Mode,
    ) -> Result<Vec<PatchFile>> {
        let name = self.name;
        let mut patches = Vec::<PatchFile>::with_capacity(sources.len());
        for entry in sources {
            let source = entry.to_string();
            if patches.iter().any(|patch| patch.source == source) {
                user_bail!("patch {source} is listed twice");
            }
            let patch = match *entry {
                PatchSource::Local(ref file)
                    if Path::new(file)
                        .components()
                        .find(|part| *part != Component::CurDir)
                        == Some(Component::Normal(DIFFS_DIR.as_ref())) =>
                {
                    user_bail!("{file} is where tack writes its generated diffs, move that patch")
                },
                PatchSource::Local(ref file) => PatchFile::read(self.project, &source, file, None)?,
                PatchSource::Remote(ref remote) => {
                    let file = remote.vendored_file(name);
                    if patches.iter().any(|patch| patch.file == file) {
                        user_bail!(
                            "{source} vendors to {file} like another patch does, which looks like \
                             the same patch"
                        );
                    }
                    // a vendored file the lock doesn't know is left over from
                    // an undo
                    let url = remote.url();
                    let known = locked
                        .into_iter()
                        .flat_map(|tree| &tree.patches)
                        .find(|digest| {
                            digest.source == source && digest.url.as_deref() == Some(url)
                        });
                    if mode != Mode::Refresh
                        && let Some(digest) = known
                        && self.project.dir().join(&file).exists()
                    {
                        PatchFile {
                            url: Some(url.to_owned()),
                            ..PatchFile::read(self.project, &source, &file, digest.head.clone())?
                        }
                    } else {
                        let (bytes, head) = remote.download()?;
                        if bytes.trim_ascii().is_empty() {
                            user_bail!("{source}: the patch is empty");
                        }
                        PatchFile {
                            source,
                            url: Some(url.to_owned()),
                            file,
                            bytes,
                            head,
                            downloaded: true,
                        }
                    }
                },
            };
            patches.push(patch);
        }
        Ok(patches)
    }

    fn build(
        &mut self,
        patches: &[PatchFile],
        digests: Vec<PatchDigest>,
        locked: Option<&str>,
    ) -> Result<(PatchedTree, Vec<u8>)> {
        self.materialize(patches, digests, locked, None)?
            .built
            .context("build a patched tree with no patches")
    }

    /// drops from `patches` each one the moved node already has, and the
    /// patched tree too once none are left
    fn rebuild(
        &mut self,
        patches: &mut Vec<PatchFile>,
        digests: Vec<PatchDigest>,
        sources: &[PatchSource],
        droppable: Option<&[String]>,
    ) -> Result<(Settled, Option<Vec<u8>>)> {
        let candidates = droppable.map(|own| {
            sources
                .iter()
                .filter(|source| own.contains(&source.to_string()))
                .collect::<Vec<_>>()
        });
        let Materialized { built, dropped } =
            self.materialize(patches, digests, None, candidates.as_deref())?;
        // a dropped patch's .rej is stale, and settle's orphan sweep removes
        // its vendored file
        for patch in patches
            .iter()
            .filter(|patch| dropped.contains(&patch.source))
        {
            remove_stale(&self.project.dir().join(format!("{}.rej", patch.file)))?;
        }
        patches.retain(|patch| !dropped.contains(&patch.source));
        let Some((tree, diff)) = built else {
            unroot(self.project, self.name)?;
            remove_diff(self.project, self.name)?;
            return Ok((Settled::Dropped(dropped), None));
        };
        Ok((Settled::Rebuilt { tree, dropped }, Some(diff)))
    }

    /// on a moved pin, leaves out each `droppable` patch the unpatched tree
    /// already has, so one only an earlier patch covers still fails
    fn materialize(
        &mut self,
        patches: &[PatchFile],
        mut digests: Vec<PatchDigest>,
        locked: Option<&str>,
        droppable: Option<&[&PatchSource]>,
    ) -> Result<Materialized> {
        let name = self.name;
        let scratch = tempfile::tempdir()?;
        // nix-store names the path after the directory, and fetchTree only
        // reuses a tree named `source` instead of copying it again
        let tree = scratch.path().join("source");
        if let Some(upstream) = self.upstream.take() {
            fs::rename(upstream.root(), &tree)?;
        } else {
            let upstream_dir = scratch.path().join("upstream");
            fs::create_dir_all(&upstream_dir)?;
            let upstream = fetch::fetch_verified_tree_into(self.node, &upstream_dir)
                .context("fetch the locked source")?;
            fs::rename(&upstream, &tree)?;
        }

        let newest = newest_mtime(&tree);
        let mut source_tree = SourceTree::new(&tree)?;
        let (dropped, held) = self.upstream_has(&source_tree, patches, droppable);
        if dropped.len() == patches.len() {
            return Ok(Materialized {
                built: None,
                dropped,
            });
        }
        for patch in patches
            .iter()
            .filter(|patch| !dropped.contains(&patch.source))
        {
            if let Err(err) = source_tree.apply(&patch.bytes) {
                let source = &patch.source;
                let inherited = droppable
                    .is_some_and(|own| own.iter().all(|listed| listed.to_string() != *source));
                if source_tree.already_applied(&patch.bytes) && inherited {
                    user_bail!(
                        "{source} is already applied, remove it from the patches of {name}'s group"
                    );
                }
                if source_tree.already_applied(&patch.bytes) {
                    let reason = held.iter().find(|&&(ref kept, _)| kept == source).map_or(
                        "upstream has it or an earlier patch does",
                        |&(_, ref why)| why,
                    );
                    user_bail!(
                        "{source} is already applied, {reason}, `tack patch rm {name} {}` drops it",
                        shell_word(source)
                    );
                }
                let rejects = source_tree.rejects(&patch.bytes);
                let reject_note = if rejects.is_empty() {
                    String::new()
                } else {
                    let reject_file = format!("{}.rej", patch.file);
                    let target = self.project.dir().join(&reject_file);
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    write_atomic(&target, &rejects)?;
                    format!(", the hunks that failed are in {reject_file}")
                };
                return Err(NotApplied {
                    patch:   source.clone(),
                    rejects: reject_note,
                    cause:   fetch::report_line(&err),
                }
                .into());
            }
        }

        let diff = source_tree.diff()?;
        let nar_hash = nar::hash_path(&tree)?;
        if let Some(expected) = locked
            && nar_hash != expected
        {
            bail!("rebuilt patched tree hashes to {nar_hash}, but the lock says {expected}");
        }
        let path = StorePath::add(&tree)?;
        path.root_at(&gcroot(self.project, name))?;
        digests.retain(|digest| !dropped.contains(&digest.source));
        let built = PatchedTree {
            path,
            nar_hash,
            last_modified: self
                .node
                .last_modified()
                .filter(|&modified| modified > 0)
                .or(newest),
            patches: digests,
            diff: Some(HEXLOWER.encode(&Sha256::hash(&diff))),
            extra: BTreeMap::new(),
        };
        Ok(Materialized {
            built: Some((built, diff)),
            dropped,
        })
    }

    /// the `droppable` patches the unpatched tree already has, split into
    /// those to drop and those held back with the reason why
    fn upstream_has(
        &self,
        source_tree: &SourceTree,
        patches: &[PatchFile],
        droppable: Option<&[&PatchSource]>,
    ) -> (Vec<String>, Vec<(String, String)>) {
        let mut dropped = Vec::new();
        let mut held = Vec::new();
        for patch in patches {
            let listed = droppable
                .into_iter()
                .flatten()
                .find(|source| source.to_string() == patch.source);
            if let Some(source) = listed
                && source_tree.already_applied(&patch.bytes)
            {
                match self.landed(source, patch) {
                    Ok(()) => dropped.push(patch.source.clone()),
                    Err(reason) => held.push((patch.source.clone(), reason)),
                }
            }
        }
        (dropped, held)
    }

    /// a pull request patch only counts as upstream once its forge says it
    /// merged, since a matching tree alone could be a coincidence
    fn landed(&self, source: &PatchSource, patch: &PatchFile) -> Result<(), String> {
        let PatchSource::Remote(ref remote) = *source else {
            return Ok(());
        };
        if !remote.is_pull() {
            return Ok(());
        }
        match remote.pull_status(patch.head.as_deref(), self.node, self.node.forge_rev()) {
            Ok(Some(PullPatch {
                status: PullStatus::Landed | PullStatus::Merged { .. },
                ..
            })) => Ok(()),
            Ok(Some(PullPatch {
                status: PullStatus::Closed,
                ..
            })) => Err("but its pull request was closed without merging".to_owned()),
            Ok(
                Some(PullPatch {
                    status: PullStatus::Changed,
                    ..
                })
                | None,
            ) => Err("but its pull request is still open".to_owned()),
            Err(err) => {
                Err(format!(
                    "but tack couldn't ask its forge whether it merged ({})",
                    fetch::report_line(&err)
                ))
            },
        }
    }
}

struct Materialized {
    /// [`None`] when the unpatched tree already has every patch
    built:   Option<(PatchedTree, Vec<u8>)>,
    dropped: Vec<String>,
}

/// asks each forge what became of the pull requests among `sources`, with
/// `upstream` the newest rev of the pin `node` locks, and names each source
/// it couldn't ask with the reason
pub fn pull_patches(
    sources: &[PatchSource],
    tree: &PatchedTree,
    node: &LockedNode,
    upstream: Option<&str>,
) -> (Vec<PullPatch>, Vec<String>) {
    let mut pulls = Vec::new();
    let mut unchecked = Vec::new();
    for source in sources {
        let PatchSource::Remote(ref remote) = *source else {
            continue;
        };
        let written = source.to_string();
        let head = tree
            .patches
            .iter()
            .find(|digest| digest.source == written)
            .and_then(|digest| digest.head.as_deref());
        match remote.pull_status(head, node, upstream) {
            Ok(found) => pulls.extend(found),
            Err(err) => unchecked.push(format!("{written}: {}", fetch::report_line(&err))),
        }
    }
    (pulls, unchecked)
}

/// whether the patches pins.toml lists, or the files they read, no longer
/// match the ones the locked tree was built from, which eval refuses
pub fn drifted(project: &Project, sources: &[PatchSource], tree: &PatchedTree) -> bool {
    let listed = sources.iter().map(ToString::to_string);
    !listed.eq(tree.patches.iter().map(|digest| digest.source.clone()))
        || tree.patches.iter().any(|digest| {
            fs::read(project.dir().join(&digest.file))
                .is_ok_and(|bytes| HEXLOWER.encode(&Sha256::hash(&bytes)) != digest.sha256)
        })
}

const DIFFS_DIR: &str = "diffs";

pub fn diff_file(name: &str) -> String {
    format!("{DIFFS_DIR}/{name}.diff")
}

/// drops a pin's generated diff
pub fn remove_diff(project: &Project, name: &str) -> Result<()> {
    remove_stale(&project.dir().join(diff_file(name)))
}

fn gcroot(project: &Project, name: &str) -> PathBuf {
    HistoryStore::for_project(project)
        .state_dir()
        .join("gcroots")
        .join(name)
}

/// points every gcroot at the tree the lock holds now, since undo and redo swap
/// the lock without touching the roots
pub fn reroot(project: &Project) -> Result<()> {
    let lock = project.load_lock()?;
    for (name, _) in lock.iter() {
        match lock.patched(name) {
            Some(tree) if tree.path.exists() => tree.path.root_at(&gcroot(project, name))?,
            Some(_) => {},
            None => unroot(project, name)?,
        }
    }
    Ok(())
}

/// drops the gcroot of a pin that no longer has a patched tree
pub fn unroot(project: &Project, name: &str) -> Result<()> {
    remove_stale(&gcroot(project, name))
}

/// drops the gcroots of pins that left pins.toml without `tack rm`, and the
/// generated diffs of the `departed` ones
pub fn prune_roots(project: &Project, names: &[&str], departed: &[&str]) -> Result<()> {
    for name in departed {
        remove_diff(project, name)?;
    }
    let _ = fs::remove_dir(project.dir().join(DIFFS_DIR));

    let dir = gcroot(project, "");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("read {}", dir.display()))
                .erase();
        },
    };
    for listed in entries {
        let entry = listed?;
        if !names.iter().any(|name| entry.file_name() == **name) {
            remove_stale(&entry.path())?;
        }
    }
    Ok(())
}

fn remove_stale(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            Err(err)
                .with_context(|| format!("remove {}", path.display()))
                .erase()
        },
        _ => Ok(()),
    }
}

/// whether the generated diff on disk is the one `tree` records
fn recorded_diff(path: &Path, tree: &PatchedTree) -> bool {
    tree.diff.as_deref().is_some_and(|sha256| {
        fs::read(path).is_ok_and(|bytes| HEXLOWER.encode(&Sha256::hash(&bytes)) == sha256)
    })
}

fn write_diff(path: &Path, diff: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(path, diff)
}
