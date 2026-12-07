// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::BTreeMap,
    path::Path,
};

use misstep::Result;
use serde::{
    Deserialize,
    Deserializer,
    Serialize,
};
use serde_json::Value;

use crate::{
    patched::store::StorePath,
    project::write_atomic,
    source::{
        gitlab,
        normalize_host,
    },
};

pub const DECLARED_KEY: &str = "$declared";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockFile {
    entries:     BTreeMap<String, Entry>,
    declared:    BTreeMap<String, String>,
    /// unknown nodes survive saves
    passthrough: BTreeMap<String, Value>,
}

/// tack's own fields sit beside the node, and the resolver strips them before
/// fetchTree sees it
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Entry {
    #[serde(flatten)]
    node:      LockedNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patched:   Option<PatchedTree>,
    /// who signed the locked rev, which makes it the anchor later updates
    /// verify from
    #[serde(rename = "signedBy", default, skip_serializing_if = "Option::is_none")]
    signed_by: Option<SignedByRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tag:       Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version:   Option<String>,
}

/// a record that doesn't parse reads as unsigned, so the node stays typed and
/// the next update of that pin verifies from scratch; until then it is written
/// back as it was, so a newer tack's anchor survives updates of other pins
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
enum SignedByRecord {
    Read(SignedBy),
    Kept(Value),
}

impl SignedByRecord {
    const fn read(&self) -> Option<&SignedBy> {
        match *self {
            Self::Read(ref signed_by) => Some(signed_by),
            Self::Kept(_) => None,
        }
    }
}

/// the signer behind a pin's anchor, and what to check before trusting it again
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SignedBy {
    pub signer: String,
    /// digest of the signer's keys when the anchor was verified
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys:   Option<String>,
    /// the first rev verified under this anchor chain, so rollbacks to anything
    /// after it are known to be checked
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since:  Option<String>,
    /// fields a newer tack wrote, kept as they are
    #[serde(flatten)]
    pub extra:  ExtraFields,
}

/// a followed tag and the version it carries, set together so they never drift
pub struct LockedTag {
    pub tag:     String,
    pub version: String,
}

impl From<LockedNode> for Entry {
    fn from(node: LockedNode) -> Self {
        Self {
            node,
            patched: None,
            signed_by: None,
            tag: None,
            version: None,
        }
    }
}

impl LockFile {
    pub const fn new() -> Self {
        Self {
            entries:     BTreeMap::new(),
            declared:    BTreeMap::new(),
            passthrough: BTreeMap::new(),
        }
    }

    pub fn parse(raw: &str) -> Result<Self, serde_json::Error> {
        let values = serde_json::from_str::<BTreeMap<String, Value>>(raw)?;
        let mut lock = Self::new();
        for (name, value) in values {
            if name == DECLARED_KEY
                && let Ok(declared) = serde_json::from_value(value.clone())
            {
                lock.declared = declared;
            } else if let Ok(entry) = Entry::deserialize(&value) {
                lock.entries.insert(name, entry);
            } else {
                lock.passthrough.insert(name, value);
            }
        }
        Ok(lock)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut json = serde_json::to_string_pretty(&self.merged())?;
        json.push('\n');
        write_atomic(path, &json)
    }

    fn merged(&self) -> BTreeMap<&str, NodeRepr<'_>> {
        let typed = self
            .entries
            .iter()
            .map(|(name, entry)| (name.as_str(), NodeRepr::Typed(entry)));
        let kept = self
            .passthrough
            .iter()
            .map(|(name, value)| (name.as_str(), NodeRepr::Kept(value)));
        let declared = (!self.declared.is_empty())
            .then_some((DECLARED_KEY, NodeRepr::Declared(&self.declared)));
        typed.chain(kept).chain(declared).collect()
    }

    pub fn declared(&self, name: &str) -> Option<&str> {
        self.declared.get(name).map(String::as_str)
    }

    pub fn set_declared(&mut self, name: &str, url: &str) -> bool {
        if self.declared.get(name).is_some_and(|prev| prev == url) {
            return false;
        }
        self.declared.insert(name.to_owned(), url.to_owned());
        true
    }

    pub fn retain_declared<Keep>(&mut self, mut keep: Keep) -> bool
    where
        Keep: FnMut(&str) -> bool,
    {
        let before = self.declared.len();
        self.declared.retain(|name, _| keep(name));
        self.declared.len() != before
    }

    pub fn get(&self, name: &str) -> Option<&LockedNode> {
        self.entries.get(name).map(|entry| &entry.node)
    }

    /// a new node drops the signer, patched tree, tag and version, since none
    /// of them cover it
    pub fn insert(&mut self, name: String, node: LockedNode) -> Option<LockedNode> {
        self.passthrough.remove(&name);
        self.entries
            .insert(name, Entry::from(node))
            .map(|entry| entry.node)
    }

    pub fn signed_by(&self, name: &str) -> Option<&SignedBy> {
        self.entries.get(name)?.signed_by.as_ref()?.read()
    }

    pub fn set_signed_by(&mut self, name: &str, signer: Option<SignedBy>) -> bool {
        let Some(entry) = self.entries.get_mut(name) else {
            return false;
        };
        let record = signer.map(SignedByRecord::Read);
        let changed = entry.signed_by != record;
        entry.signed_by = record;
        changed
    }

    pub fn patched(&self, name: &str) -> Option<&PatchedTree> {
        self.entries.get(name)?.patched.as_ref()
    }

    pub fn set_patched(&mut self, name: &str, tree: Option<PatchedTree>) -> bool {
        let Some(entry) = self.entries.get_mut(name) else {
            return false;
        };
        let changed = entry.patched != tree;
        entry.patched = tree;
        changed
    }

    pub fn tag(&self, name: &str) -> Option<&str> {
        self.entries.get(name)?.tag.as_deref()
    }

    pub fn set_tag(&mut self, name: &str, locked: Option<LockedTag>) -> bool {
        let Some(entry) = self.entries.get_mut(name) else {
            return false;
        };
        let (tag, version) = locked.map_or((None, None), |chosen| {
            (Some(chosen.tag), Some(chosen.version))
        });
        let changed = entry.tag != tag || entry.version != version;
        entry.tag = tag;
        entry.version = version;
        changed
    }

    pub fn version(&self, name: &str) -> Option<&str> {
        self.entries.get(name)?.version.as_deref()
    }

    pub fn remove(&mut self, name: &str) -> bool {
        self.declared.remove(name);
        let typed = self.entries.remove(name).is_some();
        let kept = self.passthrough.remove(name).is_some();
        typed || kept
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &LockedNode)> {
        self.entries.iter().map(|(name, entry)| (name, &entry.node))
    }

    pub fn unknown_nodes(&self) -> impl Iterator<Item = &str> {
        self.passthrough.keys().map(String::as_str)
    }

    pub fn unknown_type(&self, name: &str) -> Option<&str> {
        self.passthrough.get(name).map(lock_type)
    }

    pub fn unknown_nodes_with_values(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.passthrough
            .iter()
            .map(|(name, value)| (name.as_str(), value))
    }
}

enum NodeRepr<'a> {
    Typed(&'a Entry),
    Kept(&'a Value),
    Declared(&'a BTreeMap<String, String>),
}

impl Serialize for NodeRepr<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match *self {
            Self::Typed(entry) => entry.serialize(serializer),
            Self::Kept(value) => value.serialize(serializer),
            Self::Declared(declared) => declared.serialize(serializer),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct PatchedTree {
    pub path:          StorePath,
    #[serde(rename = "narHash")]
    pub nar_hash:      String,
    #[serde(rename = "lastModified", skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<u64>,
    pub patches:       Vec<PatchDigest>,
    /// sha256 of the diff nix applies to rebuild this tree without tack
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff:          Option<String>,
    /// fields a newer tack wrote, kept as they are
    #[serde(flatten)]
    pub extra:         ExtraFields,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct PatchDigest {
    pub source: String,
    /// where a remote patch was downloaded from, so repointing a shorturl
    /// alias downloads it again
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url:    Option<String>,
    pub file:   String,
    pub sha256: String,
    /// the pull request's head commit when it was vendored
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head:   Option<String>,
    /// fields a newer tack wrote, kept as they are
    #[serde(flatten)]
    pub extra:  ExtraFields,
}

#[derive(Debug, Deserialize)]
pub struct FlakeLock {
    #[serde(default = "default_root")]
    root:  String,
    #[serde(default)]
    nodes: BTreeMap<String, FlakeNode>,
}

/// recursive NAR hash of an empty file (`file:///dev/null`), used for
/// placeholder flake inputs
pub const EMPTY_FILE_HASH: &str = "sha256-d6xi4mKdjkX2JFicDIv5niSzpyI0m/Hnm8GGAIU04kY=";

impl FlakeLock {
    pub fn parse(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn locked(&self, node: &str) -> Option<&LockedNode> {
        self.nodes.get(node)?.locked.known()
    }

    pub fn unknown_type(&self, node: &str) -> Option<&str> {
        match self.nodes.get(node)?.locked {
            LockedEntry::Unknown { ref kind, .. } => Some(kind),
            LockedEntry::Absent | LockedEntry::Known(_) => None,
        }
    }

    pub fn is_placeholder(&self, node: &str) -> bool {
        matches!(
            self.nodes.get(node).map(|entry| &entry.locked),
            Some(LockedEntry::Unknown {
                nar_hash: Some(hash),
                ..
            }) if hash == EMPTY_FILE_HASH
        )
    }

    pub fn ref_is_placeholder(&self, input: &FlakeInputRef) -> bool {
        let mut visited = Vec::new();
        self.resolve_ref(input, &mut visited)
            .is_some_and(|node| self.is_placeholder(node))
    }

    fn resolve_ref<'a>(
        &'a self,
        input: &'a FlakeInputRef,
        visited: &mut Vec<(&'a str, &'a str)>,
    ) -> Option<&'a str> {
        match *input {
            FlakeInputRef::Node(ref name) => Some(name.as_str()),
            FlakeInputRef::Follows(ref path) => {
                let mut current = self.root.as_str();
                for step in path {
                    let edge = (current, step.as_str());
                    if visited.contains(&edge) {
                        return None;
                    }
                    visited.push(edge);
                    let target = self.nodes.get(current)?.inputs.get(step)?;
                    let next = self.resolve_ref(target, visited);
                    visited.pop();
                    current = next?;
                }
                Some(current)
            },
        }
    }

    pub fn inputs(&self, node: &str) -> impl Iterator<Item = (&str, &FlakeInputRef)> {
        self.nodes
            .get(node)
            .into_iter()
            .flat_map(|flake_node| &flake_node.inputs)
            .map(|(name, input)| (name.as_str(), input))
    }

    pub fn root_node(&self) -> Option<&FlakeNode> {
        self.nodes.get(&self.root)
    }

    pub fn node(&self, name: &str) -> Option<(&str, &FlakeNode)> {
        self.nodes
            .get_key_value(name)
            .map(|(stored, node)| (stored.as_str(), node))
    }

    /// where a relative `path` node is, as nix and the resolver have it: a
    /// path in the flake its `parent` names, the flake owning the lock by
    /// default, in that flake's source, where the owning flake is at
    /// `owner_dir`. [`None`] for any other node
    pub fn relative_place(&self, node: &str, owner_dir: &str) -> Option<RelativePlace<'_>> {
        self.place(node, owner_dir, 0)
    }

    fn place(&self, node: &str, owner_dir: &str, hops: usize) -> Option<RelativePlace<'_>> {
        let flake_node = self.nodes.get(node)?;
        let LockedNode::Path {
            ref path,
            ref extra,
            ..
        } = *flake_node.locked.known()?
        else {
            return None;
        };
        if path.starts_with('/') {
            return None;
        }
        let dir = extra.get("dir").and_then(Value::as_str).unwrap_or_default();
        let mut visited = Vec::new();
        let spec = FlakeInputRef::Follows(flake_node.parent.clone());
        let parent = self
            .resolve_ref(&spec, &mut visited)
            .and_then(|name| self.nodes.get_key_value(name))
            .map(|(name, _)| name.as_str());
        let (base, mut parts) = match parent {
            Some(name) if name == self.root => (PlaceBase::Owner, Some(tree_parts(owner_dir))),
            // a parent that is itself a relative path is a path in its own
            Some(name) if hops < MAX_PARENT_HOPS => {
                self.place(name, owner_dir, hops + 1).map_or_else(
                    || {
                        let subdir = self.locked(name).and_then(LockedNode::dir);
                        (
                            PlaceBase::Node(name),
                            Some(tree_parts(subdir.unwrap_or_default())),
                        )
                    },
                    |place| (place.base, place.parts),
                )
            },
            Some(_) | None => return None,
        };
        for part in format!("{path}/{dir}").split('/') {
            parts = parts.and_then(|mut inside| {
                match part {
                    "" | "." => {},
                    ".." => {
                        inside.pop()?;
                    },
                    _ => inside.push(part.to_owned()),
                }
                Some(inside)
            });
        }
        Some(RelativePlace { base, parts })
    }
}

/// how far a chain of relative `path` nodes is followed to its parents
const MAX_PARENT_HOPS: usize = 64;

fn tree_parts(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_owned)
        .collect()
}

/// where a relative `path` node of a flake.lock is
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelativePlace<'a> {
    /// the source it is a path in
    pub base:  PlaceBase<'a>,
    /// its path from that source's top, the base's own dir included; [`None`]
    /// when its `..` leaves the source, which the resolver refuses
    pub parts: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceBase<'a> {
    /// the source of the flake owning the lock, from that flake's own dir
    Owner,
    /// the source of another node of the lock, by its name
    Node(&'a str),
}

#[derive(Debug, Deserialize)]
pub struct FlakeNode {
    #[serde(default, deserialize_with = "deserialize_locked_node")]
    locked: LockedEntry,
    #[serde(default)]
    inputs: BTreeMap<String, FlakeInputRef>,
    /// the input path of the flake a relative `path` node is a path in;
    /// the flake owning the lock when it's absent or `[]`
    #[serde(default)]
    parent: Vec<String>,
}

impl FlakeNode {
    pub const fn locked(&self) -> Option<&LockedNode> {
        self.locked.known()
    }

    pub fn inputs(&self) -> impl Iterator<Item = (&str, &FlakeInputRef)> {
        self.inputs
            .iter()
            .map(|(name, input_ref)| (name.as_str(), input_ref))
    }
}

/// a lock node's input names either another node or, as a list, the input
/// path it follows from the root
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum FlakeInputRef {
    Node(String),
    Follows(Vec<String>),
}

type ExtraFields = BTreeMap<String, Value>;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Archive {
    pub hash:     String,
    #[serde(rename = "outHash")]
    pub out_hash: String,
    /// fields a newer tack wrote, kept as they are
    #[serde(flatten)]
    pub extra:    ExtraFields,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Archived {
    Fetchable(Box<Archive>),
    Unfit(()),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "type")]
pub enum LockedNode {
    #[serde(rename = "github")]
    Github {
        owner:         String,
        repo:          String,
        #[serde(skip_serializing_if = "Option::is_none")]
        rev:           Option<String>,
        #[serde(rename = "narHash", skip_serializing_if = "Option::is_none")]
        nar_hash:      Option<String>,
        #[serde(rename = "lastModified", skip_serializing_if = "Option::is_none")]
        last_modified: Option<i64>,
        #[serde(
            default,
            deserialize_with = "deserialize_present",
            skip_serializing_if = "Option::is_none"
        )]
        archive:       Option<Archived>,
        #[serde(default, skip_serializing_if = "is_false")]
        public:        bool,
        #[serde(flatten)]
        extra:         ExtraFields,
    },
    #[serde(rename = "gitlab")]
    Gitlab {
        owner:         String,
        repo:          String,
        #[serde(
            default = "default_gitlab_host",
            deserialize_with = "deserialize_host",
            skip_serializing_if = "is_default_gitlab_host"
        )]
        host:          String,
        #[serde(skip_serializing_if = "Option::is_none")]
        rev:           Option<String>,
        #[serde(rename = "narHash", skip_serializing_if = "Option::is_none")]
        nar_hash:      Option<String>,
        #[serde(rename = "lastModified", skip_serializing_if = "Option::is_none")]
        last_modified: Option<i64>,
        #[serde(flatten)]
        extra:         ExtraFields,
    },
    #[serde(rename = "git")]
    Git {
        url:           String,
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        reff:          Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rev:           Option<String>,
        #[serde(rename = "narHash", skip_serializing_if = "Option::is_none")]
        nar_hash:      Option<String>,
        #[serde(rename = "lastModified", skip_serializing_if = "Option::is_none")]
        last_modified: Option<i64>,
        #[serde(default, skip_serializing_if = "is_false")]
        submodules:    bool,
        #[serde(flatten)]
        extra:         ExtraFields,
    },
    #[serde(rename = "tarball")]
    Tarball {
        url:           String,
        #[serde(skip_serializing_if = "Option::is_none")]
        rev:           Option<String>,
        #[serde(rename = "narHash", skip_serializing_if = "Option::is_none")]
        nar_hash:      Option<String>,
        #[serde(rename = "lastModified", skip_serializing_if = "Option::is_none")]
        last_modified: Option<i64>,
        #[serde(
            default,
            deserialize_with = "deserialize_present",
            skip_serializing_if = "Option::is_none"
        )]
        archive:       Option<Archived>,
        #[serde(flatten)]
        extra:         ExtraFields,
    },
    /// one file, as nix locks a `file:` url or a non-archive download: its
    /// tree is the file itself, so it holds no flake.nix or .tack
    #[serde(rename = "file")]
    File {
        url:           String,
        #[serde(rename = "narHash", skip_serializing_if = "Option::is_none")]
        nar_hash:      Option<String>,
        #[serde(rename = "lastModified", skip_serializing_if = "Option::is_none")]
        last_modified: Option<i64>,
        #[serde(flatten)]
        extra:         ExtraFields,
    },
    #[serde(rename = "fixed")]
    Fixed {
        #[serde(skip_serializing_if = "Option::is_none")]
        url:    Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        unpack: Option<String>,
        #[serde(flatten)]
        extra:  ExtraFields,
    },
    #[serde(rename = "indirect")]
    Indirect {
        id:    String,
        #[serde(flatten)]
        extra: ExtraFields,
    },
    #[serde(rename = "path")]
    Path {
        path:          String,
        #[serde(rename = "narHash", skip_serializing_if = "Option::is_none")]
        nar_hash:      Option<String>,
        /// the path's own mtime when it was locked, for the resolver
        #[serde(rename = "lastModified", skip_serializing_if = "Option::is_none")]
        last_modified: Option<i64>,
        /// the stamp of a walk of the whole tree, which older tacks wrote to
        /// see a path change; read from their locks, never written again
        #[serde(rename = "mtimeNanos", default, skip_serializing)]
        mtime_nanos:   Option<i64>,
        #[serde(rename = "treeSize", default, skip_serializing)]
        tree_size:     Option<u64>,
        #[serde(rename = "treeEntries", default, skip_serializing)]
        tree_entries:  Option<u64>,
        #[serde(flatten)]
        extra:         ExtraFields,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockIdentity<'a> {
    Rev(&'a str),
    ContentHash(&'a str),
    ImmutableUrl(&'a str),
    SourceUrl(&'a str),
    /// a path pin, by its path: the same source wherever it's reached, and
    /// never a walk of its tree
    PathFingerprint(String),
}

impl LockIdentity<'_> {
    pub const fn as_str(&self) -> &str {
        match *self {
            Self::Rev(value)
            | Self::ContentHash(value)
            | Self::ImmutableUrl(value)
            | Self::SourceUrl(value) => value,
            Self::PathFingerprint(ref value) => value.as_str(),
        }
    }

    pub fn into_string(self) -> String {
        match self {
            Self::Rev(value)
            | Self::ContentHash(value)
            | Self::ImmutableUrl(value)
            | Self::SourceUrl(value) => value.to_owned(),
            Self::PathFingerprint(value) => value,
        }
    }
}

impl AsRef<str> for LockIdentity<'_> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

#[expect(
    clippy::pattern_type_mismatch,
    reason = "these accessors borrow fields out of an enum behind &self"
)]
impl LockedNode {
    pub fn from_value(value: Value) -> Result<Self, serde_json::Error> {
        serde_json::from_value(value)
    }

    pub fn new_github<Owner, Repo, Rev, NarHash>(
        owner: Owner,
        repo: Repo,
        rev: Rev,
        nar_hash: NarHash,
        last_modified: i64,
    ) -> Self
    where
        Owner: Into<String>,
        Repo: Into<String>,
        Rev: Into<String>,
        NarHash: Into<String>,
    {
        Self::Github {
            owner:         owner.into(),
            repo:          repo.into(),
            rev:           Some(rev.into()),
            nar_hash:      Some(nar_hash.into()),
            last_modified: Some(last_modified),
            archive:       None,
            public:        false,
            extra:         BTreeMap::new(),
        }
    }

    pub fn new_gitlab<Host, Owner, Repo, Rev, NarHash>(
        host: Host,
        owner: Owner,
        repo: Repo,
        rev: Rev,
        nar_hash: NarHash,
        last_modified: i64,
    ) -> Self
    where
        Host: Into<String>,
        Owner: Into<String>,
        Repo: Into<String>,
        Rev: Into<String>,
        NarHash: Into<String>,
    {
        let raw_host = host.into();
        let canonical_host = normalize_host(&raw_host);
        Self::Gitlab {
            host:          canonical_host,
            owner:         owner.into(),
            repo:          repo.into(),
            rev:           Some(rev.into()),
            nar_hash:      Some(nar_hash.into()),
            last_modified: Some(last_modified),
            extra:         BTreeMap::new(),
        }
    }

    pub fn new_git<Url, Ref, Rev, NarHash>(
        url: Url,
        reff: Ref,
        rev: Rev,
        nar_hash: NarHash,
        last_modified: i64,
        submodules: bool,
    ) -> Self
    where
        Url: Into<String>,
        Ref: Into<String>,
        Rev: Into<String>,
        NarHash: Into<String>,
    {
        Self::Git {
            url: url.into(),
            reff: Some(reff.into()),
            rev: Some(rev.into()),
            nar_hash: Some(nar_hash.into()),
            last_modified: Some(last_modified),
            submodules,
            extra: BTreeMap::new(),
        }
    }

    pub fn new_tarball<Url, NarHash>(url: Url, nar_hash: NarHash, last_modified: i64) -> Self
    where
        Url: Into<String>,
        NarHash: Into<String>,
    {
        Self::Tarball {
            url:           url.into(),
            rev:           None,
            nar_hash:      Some(nar_hash.into()),
            last_modified: Some(last_modified),
            archive:       None,
            extra:         BTreeMap::new(),
        }
    }

    // channel tarballs ship a rev but no date, so lastModified is the newest
    // mtime
    pub fn new_tarball_with_rev<Url, Rev, NarHash>(
        url: Url,
        rev: Rev,
        nar_hash: NarHash,
        last_modified: Option<i64>,
    ) -> Self
    where
        Url: Into<String>,
        Rev: Into<String>,
        NarHash: Into<String>,
    {
        Self::Tarball {
            url: url.into(),
            rev: Some(rev.into()),
            nar_hash: Some(nar_hash.into()),
            last_modified,
            archive: None,
            extra: BTreeMap::new(),
        }
    }

    pub fn new_path<P>(path: P, nar_hash: Option<String>) -> Self
    where
        P: Into<String>,
    {
        Self::Path {
            path: path.into(),
            nar_hash,
            last_modified: None,
            mtime_nanos: None,
            tree_size: None,
            tree_entries: None,
            extra: BTreeMap::new(),
        }
    }

    /// a path pin locked with its own mtime, the one stat taken of it
    pub fn new_path_modified<P>(path: P, last_modified: i64) -> Self
    where
        P: Into<String>,
    {
        Self::Path {
            path:          path.into(),
            nar_hash:      None,
            last_modified: Some(last_modified),
            mtime_nanos:   None,
            tree_size:     None,
            tree_entries:  None,
            extra:         BTreeMap::new(),
        }
    }

    pub fn new_fixed<Url, Sha256, Unpack>(url: Url, sha256: Sha256, unpack: Unpack) -> Self
    where
        Url: Into<String>,
        Sha256: Into<String>,
        Unpack: Into<String>,
    {
        Self::Fixed {
            url:    Some(url.into()),
            sha256: Some(sha256.into()),
            unpack: Some(unpack.into()),
            extra:  BTreeMap::new(),
        }
    }

    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Github { .. } => "github",
            Self::Gitlab { .. } => "gitlab",
            Self::Git { .. } => "git",
            Self::Tarball { .. } => "tarball",
            Self::File { .. } => "file",
            Self::Fixed { .. } => "fixed",
            Self::Indirect { .. } => "indirect",
            Self::Path { .. } => "path",
        }
    }

    pub fn resolved_identity(&self) -> Option<LockIdentity<'_>> {
        match self {
            Self::Tarball { url, .. } => Some(LockIdentity::ImmutableUrl(url)),
            Self::File { url, nar_hash, .. } => {
                nar_hash
                    .as_deref()
                    .map(LockIdentity::ContentHash)
                    .or(Some(LockIdentity::SourceUrl(url)))
            },
            Self::Fixed { sha256, .. } => sha256.as_deref().map(LockIdentity::ContentHash),
            Self::Github { rev, .. } | Self::Gitlab { rev, .. } | Self::Git { rev, .. } => {
                rev.as_deref().map(LockIdentity::Rev)
            },
            Self::Path { path, .. } => Some(LockIdentity::PathFingerprint(path.clone())),
            Self::Indirect { .. } => None,
        }
    }

    pub fn source_identity(&self) -> Option<LockIdentity<'_>> {
        match self {
            Self::Github { rev, .. } | Self::Gitlab { rev, .. } | Self::Git { rev, .. } => {
                rev.as_deref().map(LockIdentity::Rev)
            },
            Self::Tarball { url, rev, .. } => {
                rev.as_deref()
                    .map(LockIdentity::Rev)
                    .or(Some(LockIdentity::ImmutableUrl(url)))
            },
            Self::File { url, .. } => Some(LockIdentity::SourceUrl(url)),
            Self::Fixed { url, sha256, .. } => {
                url.as_deref()
                    .map(LockIdentity::SourceUrl)
                    .or_else(|| sha256.as_deref().map(LockIdentity::ContentHash))
            },
            Self::Path { path, .. } => Some(LockIdentity::PathFingerprint(path.clone())),
            Self::Indirect { .. } => None,
        }
    }

    pub fn archive(&self) -> Option<&Archive> {
        match self {
            Self::Github { archive, .. } | Self::Tarball { archive, .. } => {
                match archive.as_ref()? {
                    Archived::Fetchable(found) => Some(found),
                    Archived::Unfit(()) => None,
                }
            },
            Self::Gitlab { .. }
            | Self::Git { .. }
            | Self::File { .. }
            | Self::Fixed { .. }
            | Self::Indirect { .. }
            | Self::Path { .. } => None,
        }
    }

    /// whether the forge serves the rev's archive without credentials
    pub const fn is_public(&self) -> bool {
        matches!(self, Self::Github { public: true, .. })
    }

    pub const fn set_public(&mut self) {
        if let Self::Github { public, .. } = self {
            *public = true;
        }
    }

    pub const fn takes_archive(&self) -> bool {
        matches!(self, Self::Github { .. } | Self::Tarball { .. })
    }

    pub const fn archive_checked(&self) -> bool {
        matches!(
            self,
            Self::Github {
                archive: Some(_),
                ..
            } | Self::Tarball {
                archive: Some(_),
                ..
            }
        )
    }

    pub fn set_archive(&mut self, value: Option<Archive>) {
        match self {
            Self::Github { archive, .. } | Self::Tarball { archive, .. } => {
                *archive = Some(value.map_or(Archived::Unfit(()), |found| {
                    Archived::Fetchable(Box::new(found))
                }));
            },
            Self::Gitlab { .. }
            | Self::Git { .. }
            | Self::File { .. }
            | Self::Fixed { .. }
            | Self::Indirect { .. }
            | Self::Path { .. } => {},
        }
    }

    /// a `path` relative to the flake or project holding it, so a
    /// different directory in each: no source to compare across them
    pub fn is_relative_path(&self) -> bool {
        matches!(*self, Self::Path { ref path, .. } if !path.starts_with('/'))
    }

    pub fn forge_rev(&self) -> Option<&str> {
        match self {
            Self::Github { rev, .. } | Self::Gitlab { rev, .. } | Self::Git { rev, .. } => {
                rev.as_deref()
            },
            Self::Tarball { .. }
            | Self::File { .. }
            | Self::Fixed { .. }
            | Self::Indirect { .. }
            | Self::Path { .. } => None,
        }
    }

    pub fn hash(&self) -> Option<&str> {
        match self {
            Self::Fixed { sha256, .. } => sha256.as_deref(),
            Self::Github { nar_hash, .. }
            | Self::Gitlab { nar_hash, .. }
            | Self::Git { nar_hash, .. }
            | Self::Tarball { nar_hash, .. }
            | Self::File { nar_hash, .. }
            | Self::Path { nar_hash, .. } => nar_hash.as_deref(),
            Self::Indirect { .. } => None,
        }
    }

    pub fn last_modified(&self) -> Option<u64> {
        let value = match self {
            Self::Github { last_modified, .. }
            | Self::Gitlab { last_modified, .. }
            | Self::Git { last_modified, .. }
            | Self::Tarball { last_modified, .. }
            | Self::File { last_modified, .. }
            | Self::Path { last_modified, .. } => *last_modified,
            Self::Fixed { .. } | Self::Indirect { .. } => None,
        }?;
        u64::try_from(value).ok()
    }

    /// the subdirectory a flake.lock node's flake sits in, which nix keeps
    /// beside the locked attrs
    pub fn dir(&self) -> Option<&str> {
        match self {
            Self::Github { extra, .. }
            | Self::Gitlab { extra, .. }
            | Self::Git { extra, .. }
            | Self::Tarball { extra, .. }
            | Self::Fixed { extra, .. }
            | Self::Indirect { extra, .. }
            | Self::File { extra, .. }
            | Self::Path { extra, .. } => extra.get("dir").and_then(Value::as_str),
        }
    }
}

fn default_gitlab_host() -> String {
    "gitlab.com".to_owned()
}

fn default_root() -> String {
    "root".to_owned()
}

#[derive(Debug, Default)]
enum LockedEntry {
    #[default]
    Absent,
    Known(LockedNode),
    /// keeps the type and narHash so a reader can name what it skipped or
    /// recognise a tack empty-file placeholder
    Unknown {
        kind:     String,
        nar_hash: Option<String>,
    },
}

impl LockedEntry {
    const fn known(&self) -> Option<&LockedNode> {
        match *self {
            Self::Known(ref node) => Some(node),
            Self::Absent | Self::Unknown { .. } => None,
        }
    }
}

fn lock_type(value: &Value) -> &str {
    value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
}

fn deserialize_locked_node<'de, D>(deserializer: D) -> Result<LockedEntry, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(value) = Option::<Value>::deserialize(deserializer)? else {
        return Ok(LockedEntry::Absent);
    };
    let kind = lock_type(&value).to_owned();
    let nar_hash = value
        .get("narHash")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(LockedNode::from_value(value)
        .map_or(LockedEntry::Unknown { kind, nar_hash }, LockedEntry::Known))
}

fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn deserialize_host<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer).map(|host| normalize_host(&host))
}

fn is_default_gitlab_host(host: &str) -> bool {
    gitlab::is_default_host(host)
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires a borrowed field"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
#[path = "lock_tests.rs"]
mod tests;
