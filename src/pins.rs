// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::{
        BTreeMap,
        BTreeSet,
    },
    fmt::{
        Display,
        Formatter,
        Result as FmtResult,
    },
    mem,
    path::{
        Component,
        Path,
    },
    str::FromStr,
    sync::OnceLock,
};

use misstep::{
    OptionExt as _,
    Result,
    ResultExt as _,
};
use pound::{
    ArgValue as _,
    ValueEnum,
};
use toml_edit::{
    Array,
    DocumentMut,
    Item,
    Table,
    TableLike,
    value,
};

use crate::{
    error::user_bail,
    lock::DECLARED_KEY,
    patched::source::PatchSource,
    project::write_atomic,
    shorturl::ShortUrls,
    signers::{
        Keyring,
        SignerKey,
        SignerName,
        key_file,
    },
    tag::{
        self,
        TagFollow,
        TagSource,
        TagTemplate,
    },
};

/// the resolver exposes pin metadata under this root attr
const META_KEY: &str = "_meta";
const PATCHED_KEY: &str = "_patched";
const NESTED_KEY: &str = "_nested";

/// names the lock and the resolver keep for themselves
pub fn is_reserved(name: &str) -> bool {
    [DECLARED_KEY, META_KEY, PATCHED_KEY, NESTED_KEY].contains(&name)
}

/// tack keeps per-pin files and gcroots under the name, so it has to be one
/// plain path component
pub fn is_plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(part)), None) if part == name
    )
}

pub fn check_name(name: &str) -> Result<()> {
    if is_reserved(name) {
        user_bail!("'{name}' is reserved by tack, rename that input");
    }
    if !is_plain_name(name) {
        user_bail!("'{name}' can't be a pin name, which has to be a plain file name");
    }
    Ok(())
}

/// each segment of a `/`-separated group path must be a plain, unreserved
/// name, and subgroups can't take the name of an input key
pub fn check_group(path: &str) -> Result<()> {
    for (depth, segment) in path.split('/').enumerate() {
        if segment.is_empty() {
            user_bail!("group '{path}' has an empty segment, join names with a single '/'");
        }
        if is_reserved(segment) {
            user_bail!("group '{path}': '{segment}' is reserved by tack");
        }
        if !is_plain_name(segment) {
            user_bail!("group '{path}': '{segment}' has to be a plain file name");
        }
        if depth > 0 && Input::KEYS.contains(&segment) {
            user_bail!("group '{path}': a subgroup can't be named '{segment}', a key groups set");
        }
    }
    Ok(())
}

/// `a`, `a/b`, `a/b/c` for the group `a/b/c`
pub fn group_ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/')
        .filter_map(|(end, _)| path.get(..end))
        .chain([path])
}

/// whether `group` is `name` or one of its subgroups
pub fn in_group(group: &str, name: &str) -> bool {
    group
        .strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PinType {
    Flake,
    Fetch,
    Fixed,
}

impl PinType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Flake => "flake",
            Self::Fetch => "fetch",
            Self::Fixed => "fixed",
        }
    }
}

impl Display for PinType {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str(self.as_str())
    }
}

impl FromStr for PinType {
    type Err = misstep::Report;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "flake" => Ok(Self::Flake),
            "fetch" => Ok(Self::Fetch),
            "fixed" => Ok(Self::Fixed),
            other => user_bail!("unknown pin type '{other}' (expected flake|fetch|fixed)"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum Unpack {
    /// extract the download as an archive
    Tarball,
    /// keep the download as a single file
    File,
}

impl Unpack {
    pub fn detect(url: &str) -> Self {
        let no_query = url.split('?').next().unwrap_or(url);
        let path = no_query.split('#').next().unwrap_or(no_query);
        let lower = path.to_ascii_lowercase();
        let tarballish = [
            ".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz", ".tbz2", ".tar.xz", ".txz", ".tar.zst",
            ".tzst",
        ];
        if tarballish.iter().any(|ending| lower.ends_with(ending)) {
            Self::Tarball
        } else {
            Self::File
        }
    }
}

impl Display for Unpack {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str(self.as_str())
    }
}

impl FromStr for Unpack {
    type Err = misstep::Report;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "tarball" => Ok(Self::Tarball),
            "file" => Ok(Self::File),
            other => user_bail!("unknown unpack '{other}' (expected tarball|file)"),
        }
    }
}

/// how a frozen pin holds, at the commit `tack freeze` recorded when it has one
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frozen {
    Held,
    At(String),
}

impl Frozen {
    pub fn rev(&self) -> Option<&str> {
        match *self {
            Self::Held => None,
            Self::At(ref rev) => Some(rev),
        }
    }
}

#[derive(Debug)]
pub struct Input {
    pub name:        String,
    pub url:         String,
    pub submodules:  bool,
    pub pin_type:    PinType,
    pub unpack:      Option<Unpack>,
    pub dir:         Option<String>,
    pub follows:     BTreeMap<String, String>,
    pub excludes:    BTreeSet<String>,
    pub omit_inputs: BTreeSet<String>,
    pub keep_inputs: BTreeSet<String>,
    pub signers:     Vec<SignerName>,
    pub patches:     Vec<PatchSource>,
    pub tag:         Option<TagFollow>,
    pub group:       Option<String>,
    pub frozen:      Option<Frozen>,
    pub build_fetch: Option<BuildFetch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildFetch {
    Pinned,
    Global,
}

impl Input {
    const KEYS: [&str; 17] = [
        "dir",
        "exclude_follow",
        "fetch_mode",
        "flake",
        "follows",
        "frozen",
        "group",
        "keep_inputs",
        "omit_inputs",
        "patches",
        "signers",
        "submodules",
        "tag",
        "tags_from",
        "type",
        "unpack",
        "url",
    ];

    fn from_item(
        name: &str,
        input_item: &Item,
        defaults: &[&dyn TableLike],
        shorturls: &ShortUrls<'_>,
        global_build: bool,
        default_type: PinType,
    ) -> Result<Self> {
        check_name(name)?;

        let entry = input_item
            .as_table_like()
            .with_context(|| format!("input '{name}' is not a table"))?;
        let get = |key: &str| {
            entry
                .get(key)
                .or_else(|| defaults.iter().rev().find_map(|group| group.get(key)))
        };
        let context = format!("input '{name}'");
        let url = entry
            .get("url")
            .and_then(Item::as_str)
            .with_context(|| format!("input '{name}' has no url"))?;
        let str_field = |key: &str| {
            get(key)
                .map(|item| {
                    item.as_str()
                        .with_context(|| format!("input '{name}': {key} must be a string"))
                })
                .transpose()
        };
        let bool_field = |key: &str| {
            get(key)
                .map(|item| {
                    item.as_bool()
                        .with_context(|| format!("input '{name}': {key} must be a bool"))
                })
                .transpose()
        };
        let pin_type = type_field(name, str_field("type")?, bool_field("flake")?, default_type)?;
        let unpack = str_field("unpack")?
            .map(|unpack| {
                unpack
                    .parse::<Unpack>()
                    .with_context(|| format!("input '{name}'"))
            })
            .transpose()?;
        if pin_type != PinType::Fixed && unpack.is_some() {
            user_bail!("input '{name}': unpack is only valid for type = \"fixed\"");
        }
        let follows = follows_table(name, get("follows"))?;
        reject_scoped_duplicates(&follows, &format!("inputs.{name}.follows"))?;
        let name_set = |key: &str| {
            string_array(&context, key, get(key)).map(|names| {
                names
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<BTreeSet<_>>()
            })
        };
        let excludes = name_set("exclude_follow")?;
        let omit_inputs = name_set("omit_inputs")?;
        let keep_inputs = name_set("keep_inputs")?;
        let dir = str_field("dir")?;
        let signers = string_array(&context, "signers", get("signers"))?
            .into_iter()
            .map(str::parse::<SignerName>)
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("input '{name}'"))?;
        if pin_type == PinType::Fixed && !signers.is_empty() {
            user_bail!("input '{name}': signers are not valid for type = \"fixed\"");
        }
        let patches = string_array(&context, "patches", get("patches"))?
            .into_iter()
            .map(|raw| {
                PatchSource::parse(raw, shorturls).with_context(|| format!("input '{name}'"))
            })
            .collect::<Result<Vec<_>>>()?;
        if pin_type == PinType::Fixed && !patches.is_empty() {
            user_bail!("input '{name}': patches are not valid for type = \"fixed\"");
        }
        let tags_from = str_field("tags_from")?;
        let tag = tag_field(name, str_field("tag")?, tags_from, pin_type, url, shorturls)?;
        let group = str_field("group")?;
        let submodules = bool_field("submodules")?.unwrap_or(false);
        Ok(Self {
            name: name.to_owned(),
            url: url.to_owned(),
            submodules,
            pin_type,
            unpack,
            dir: dir.map(str::to_owned),
            follows,
            excludes,
            omit_inputs,
            keep_inputs,
            signers,
            build_fetch: fetch_mode_field(
                name,
                str_field("fetch_mode")?,
                global_build,
                pin_type,
                &patches,
            )?,
            patches,
            tag,
            group: group.map(str::to_owned),
            frozen: frozen_field(name, entry.get("frozen"))?,
        })
    }
}

fn type_field(
    name: &str,
    raw: Option<&str>,
    flake: Option<bool>,
    default_type: PinType,
) -> Result<PinType> {
    Ok(match (raw, flake) {
        (Some(typ), _) => {
            typ.parse::<PinType>()
                .with_context(|| format!("input '{name}'"))?
        },
        (None, Some(true)) => PinType::Flake,
        (None, Some(false)) => PinType::Fetch,
        (None, None) => default_type,
    })
}

fn fetch_mode_field(
    name: &str,
    raw: Option<&str>,
    global_build: bool,
    pin_type: PinType,
    patches: &[PatchSource],
) -> Result<Option<BuildFetch>> {
    Ok(match raw {
        None => {
            (global_build && pin_type == PinType::Fetch && patches.is_empty())
                .then_some(BuildFetch::Global)
        },
        Some("eval") => None,
        Some("build") if pin_type != PinType::Fetch => {
            user_bail!("input '{name}': fetch_mode = \"build\" is only valid for type = \"fetch\"")
        },
        Some("build") if !patches.is_empty() => {
            user_bail!("input '{name}': fetch_mode = \"build\" is not valid with patches")
        },
        Some("build") => Some(BuildFetch::Pinned),
        Some(other) => {
            user_bail!("input '{name}': fetch_mode must be \"eval\" or \"build\", got {other:?}")
        },
    })
}

fn frozen_field(name: &str, field: Option<&Item>) -> Result<Option<Frozen>> {
    let Some(item) = field else {
        return Ok(None);
    };
    match (item.as_bool(), item.as_str()) {
        (Some(true), _) => Ok(Some(Frozen::Held)),
        (Some(false), _) => Ok(None),
        (_, Some(rev))
            if matches!(rev.len(), 40 | 64) && rev.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            Ok(Some(Frozen::At(rev.to_owned())))
        },
        _ => user_bail!("input '{name}': frozen must be true or a full commit hash"),
    }
}

/// a pin's tag template and where its tags come from, checked against the
/// url it follows
fn tag_field(
    name: &str,
    raw: Option<&str>,
    raw_from: Option<&str>,
    pin_type: PinType,
    url: &str,
    shorturls: &ShortUrls<'_>,
) -> Result<Option<TagFollow>> {
    let Some(template) = raw else {
        if pin_type == PinType::Fixed && tag::names_asset(url) {
            user_bail!(
                "input '{name}': placeholders like {{tag}} in a fixed pin's url need a `tag` \
                 template"
            );
        }
        if raw_from.is_some() {
            user_bail!("input '{name}': tags_from needs a `tag` template");
        }
        return Ok(None);
    };
    let parsed = template
        .parse::<TagTemplate>()
        .with_context(|| format!("input '{name}'"))?;
    let expanded = shorturls.expand(url)?;
    if let Some(unknown) = parsed.unknown_placeholder(&expanded) {
        user_bail!("input '{name}': tag template '{parsed}' has no {{{unknown}}} placeholder");
    }
    let from = match (pin_type, raw_from) {
        (PinType::Fixed, Some(from)) => {
            if !tag::names_asset(&expanded) {
                user_bail!("input '{name}': tags_from needs {{tag}} or {{version}} in the url");
            }
            Some(TagSource::parse(name, &shorturls.expand(from)?)?)
        },
        (PinType::Fixed, None) => {
            tag::asset_repo(name, &expanded)?;
            None
        },
        (PinType::Flake | PinType::Fetch, Some(_)) => {
            user_bail!("input '{name}': tags_from is only valid for type = \"fixed\"")
        },
        (PinType::Flake | PinType::Fetch, None) => {
            tag::followable(name, &expanded)?;
            None
        },
    };
    TagFollow::new(name, parsed, from).map(Some)
}

fn follows_table(name: &str, item: Option<&Item>) -> Result<BTreeMap<String, String>> {
    let Some(follows_item) = item else {
        return Ok(BTreeMap::new());
    };
    let tbl = follows_item
        .as_table_like()
        .with_context(|| format!("input '{name}': follows must be a table"))?;
    tbl.iter()
        .map(|(child, target_item)| {
            let target = target_item
                .as_str()
                .with_context(|| format!("input '{name}': follows.{child} must be a string"))?;
            Ok((child.to_owned(), target.to_owned()))
        })
        .collect()
}

fn top_follow_target(item: &Item) -> Option<&str> {
    item.get("follows").and_then(Item::as_str)
}

fn split_target(target: &str) -> (&str, Option<&str>) {
    target
        .split_once('/')
        .map_or((target, None), |(first, tail)| (first, Some(tail)))
}

fn rejoin(head: &str, rest: Option<&str>) -> String {
    rest.map_or_else(|| head.to_owned(), |tail| format!("{head}/{tail}"))
}

fn through_top_follows(top: &BTreeMap<String, String>, target: &str) -> String {
    let (head, rest) = split_target(target);
    top.get(head)
        .map_or_else(|| target.to_owned(), |flat| rejoin(flat, rest))
}

fn string_array<'item>(
    context: &str,
    key: &str,
    item: Option<&'item Item>,
) -> Result<Vec<&'item str>> {
    let Some(array_item) = item else {
        return Ok(Vec::new());
    };
    let arr = array_item
        .as_array()
        .with_context(|| format!("{context}: {key} must be an array of strings"))?;
    arr.iter()
        .enumerate()
        .map(|(index, member)| {
            member
                .as_str()
                .with_context(|| format!("{context}: {key}[{index}] must be a string"))
        })
        .collect::<Result<Vec<_>>>()
}

fn signer_values(item: &Item) -> Option<Vec<&str>> {
    if let Some(value) = item.as_str() {
        return Some(vec![value]);
    }
    item.as_array()?
        .iter()
        .map(toml_edit::Value::as_str)
        .collect()
}

fn has_url(table: &dyn TableLike) -> bool {
    table.get("url").is_some_and(|item| !item.is_table_like())
}

fn is_pin_group(table: &dyn TableLike) -> bool {
    !has_url(table)
        && table.iter().all(|(_, item)| item.is_table_like())
        && table.iter().any(|(_, item)| {
            item.as_table_like()
                .is_some_and(|child| has_url(child) || is_pin_group(child))
        })
}

#[derive(Debug)]
pub struct PinsDoc {
    doc:         DocumentMut,
    top_follows: OnceLock<BTreeMap<String, String>>,
}

impl PinsDoc {
    const TOP_KEYS: [&str; 7] = [
        "all_follow",
        "groups",
        "inputs",
        "omit_inputs",
        "shorturls",
        "signers",
        "tack",
    ];

    pub fn parse(raw: &str) -> Result<Self, toml_edit::TomlError> {
        raw.parse().map(|doc| {
            Self {
                doc,
                top_follows: OnceLock::new(),
            }
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, self.doc.to_string())
    }

    pub fn shorturls(&self) -> ShortUrls<'_> {
        let mut templates = BTreeMap::new();
        if let Some(table) = self.doc.get("shorturls").and_then(Item::as_table_like) {
            for (key, value) in table.iter() {
                if let Some(val) = value.as_str() {
                    templates.insert(key, val);
                }
            }
        }
        ShortUrls::new(templates)
    }

    pub fn all_follows(&self) -> Result<BTreeMap<String, String>> {
        let top = self.top_follows()?;
        let mut rules = AllFollowTable::from_doc(&self.doc).aliases()?;
        for target in rules.values_mut() {
            *target = through_top_follows(top, target);
        }
        Ok(rules)
    }

    pub fn is_recomposable(&self) -> Result<bool> {
        let Some(item) = self
            .doc
            .get("tack")
            .and_then(Item::as_table_like)
            .and_then(|table| table.get("recomposable"))
        else {
            return Ok(false);
        };
        item.as_bool()
            .with_context(|| "tack.recomposable must be a bool")
    }

    pub fn omit_inputs(&self) -> Result<BTreeSet<String>> {
        let Some(item) = self.doc.get("omit_inputs") else {
            return Ok(BTreeSet::new());
        };
        let table = item
            .as_table_like()
            .with_context(|| "omit_inputs must be a table")?;
        Ok(string_array("omit_inputs", "names", table.get("names"))?
            .into_iter()
            .map(str::to_owned)
            .collect())
    }

    /// keys tack doesn't know at the top level and in each input and group
    pub fn unknown_keys(&self) -> Vec<String> {
        let mut tables = vec![(
            "pins.toml".to_owned(),
            self.doc.as_table() as &dyn TableLike,
            &Self::TOP_KEYS[..],
        )];
        tables.extend(self.input_entries().filter_map(|(_, name, item)| {
            Some((
                format!("input '{name}'"),
                item.as_table_like()?,
                &Input::KEYS[..],
            ))
        }));
        if let Ok(groups) = self.groups() {
            tables.extend(
                groups
                    .into_iter()
                    .map(|(name, table)| (format!("group '{name}'"), table, &Input::KEYS[..])),
            );
        }
        tables
            .into_iter()
            .flat_map(|(context, table, known)| {
                let is_group = context.starts_with("group ");
                table
                    .iter()
                    .filter(move |&(key, item)| {
                        !(known.contains(&key) || (is_group && item.is_table_like()))
                    })
                    .map(move |(key, _)| format!("{context}: unknown key '{key}'"))
            })
            .collect()
    }

    pub fn inputs(&self) -> Result<Vec<Input>> {
        let mut out = Vec::new();
        let mut names = BTreeSet::new();
        let groups = self.groups()?;
        let shorturls = self.shorturls();
        let global_build = self.global_build_fetch()?;
        let default_type = self.default_type()?;
        for (keys, name, item) in self.input_entries() {
            if !names.insert(name) {
                user_bail!("input '{name}' is defined twice");
            }
            if top_follow_target(item).is_some() {
                continue;
            }
            let nest = (!keys.is_empty()).then(|| keys.join("/"));
            let in_group = nest
                .as_deref()
                .or_else(|| item.get("group").and_then(Item::as_str));
            if let Some(path) = in_group {
                check_group(path).with_context(|| format!("input '{name}'"))?;
            }
            let defaults = in_group
                .into_iter()
                .flat_map(group_ancestors)
                .filter_map(|path| groups.get(path).copied())
                .collect::<Vec<_>>();
            let parsed = Input::from_item(
                name,
                item,
                &defaults,
                &shorturls,
                global_build,
                default_type,
            );
            let input = match nest {
                Some(outer) => {
                    let mut input = parsed.with_context(|| format!("group '{outer}'"))?;
                    if input.group.is_some() {
                        user_bail!(
                            "input '{name}' sits in group '{outer}', so it can't also set group"
                        );
                    }
                    input.group = Some(outer);
                    input
                },
                None => parsed?,
            };
            out.push(input);
        }

        if let Some(group) = groups
            .keys()
            .flat_map(|group| group_ancestors(group))
            .find(|&group| names.contains(group))
        {
            user_bail!("group '{group}' is also an input name");
        }

        self.signers()?;
        let declared = self.doc.get("signers").and_then(Item::as_table_like);

        for input in &out {
            if let Some(signer) = input.signers.iter().find(|signer| {
                !declared.is_some_and(|signers| signers.contains_key(signer.as_str()))
            }) {
                user_bail!("input '{}': no signer '{signer}' in [signers]", input.name);
            }

            if let Some(ref group) = input.group
                && let Some(taken) = group_ancestors(group).find(|&outer| names.contains(outer))
            {
                user_bail!(
                    "input '{}' is in group '{group}', but '{taken}' is also an input name",
                    input.name
                );
            }
        }

        let top = self.top_follows()?;
        for input in &mut out {
            let mut kept = BTreeMap::new();
            for (child, written) in mem::take(&mut input.follows) {
                let target = through_top_follows(top, &written);
                let bare = rule_name(&child, Side::Flake)
                    .or_else(|| rule_name(&child, Side::Tack))
                    .unwrap_or(&child);
                let own = format!("{}/{bare}", input.name);
                if target == own {
                    continue;
                }
                if target.starts_with(&format!("{own}/")) {
                    user_bail!(
                        "input '{}': follows.{child} leads to '{target}', inside that same input",
                        input.name
                    );
                }
                kept.insert(child, target);
            }
            input.follows = kept;
        }

        Ok(out)
    }

    /// each `[inputs.<name>] follows = "pin/input"` entry walked
    /// through until it starts at a real pin
    pub fn top_follows(&self) -> Result<&BTreeMap<String, String>> {
        if let Some(top) = self.top_follows.get() {
            return Ok(top);
        }
        let built = self.build_top_follows()?;
        Ok(self.top_follows.get_or_init(|| built))
    }

    fn build_top_follows(&self) -> Result<BTreeMap<String, String>> {
        let mut declared = BTreeMap::new();
        let mut pins = BTreeSet::new();
        for (nest, name, item) in self.input_entries() {
            let Some(target) = top_follow_target(item) else {
                pins.insert(name);
                continue;
            };
            if !nest.is_empty() {
                let outer = nest.join("/");
                user_bail!("input '{name}' follows '{target}', so it can't sit in group '{outer}'");
            }
            if let Some(key) = item.as_table_like().and_then(|entry| {
                entry
                    .iter()
                    .map(|(key, _)| key)
                    .find(|&key| key != "follows")
            }) {
                user_bail!("input '{name}' follows '{target}', so it can't also set {key}");
            }
            check_name(name)?;
            if target.split('/').any(str::is_empty) {
                user_bail!(
                    "input '{name}': follows '{target}' must be a pin name, then its inputs, \
                     joined by '/'"
                );
            }
            declared.insert(name, target);
        }

        declared
            .iter()
            .map(|(&name, &written)| {
                let mut seen = vec![name];
                let mut target = written.to_owned();
                loop {
                    let (head, rest) = split_target(&target);
                    if pins.contains(head) {
                        return Ok((name.to_owned(), target));
                    }
                    let Some((&next_name, &next)) = declared.get_key_value(head) else {
                        user_bail!(
                            "input '{name}' follows '{written}', but there is no pin '{head}'"
                        );
                    };
                    if seen.contains(&next_name) {
                        seen.push(next_name);
                        user_bail!("top-level follows loop through {}", seen.join(" -> "));
                    }
                    seen.push(next_name);
                    target = rejoin(next, rest);
                }
            })
            .collect()
    }

    /// top-level follows whose target starts at `pin`, as written
    pub fn top_follows_into(&self, pin: &str) -> Vec<&str> {
        self.input_entries()
            .filter(|&(_, _, item)| {
                top_follow_target(item).and_then(|target| target.split('/').next()) == Some(pin)
            })
            .map(|(_, name, _)| name)
            .collect()
    }

    fn input_entries(&self) -> impl Iterator<Item = (Vec<&str>, &str, &Item)> + '_ {
        fn collect<'doc>(
            table: &'doc dyn TableLike,
            path: &mut Vec<&'doc str>,
            out: &mut Vec<(Vec<&'doc str>, &'doc str, &'doc Item)>,
        ) {
            for (key, item) in table.iter() {
                match item.as_table_like().filter(|&nested| is_pin_group(nested)) {
                    Some(nested) => {
                        path.push(key);
                        collect(nested, path, out);
                        path.pop();
                    },
                    None => out.push((path.clone(), key, item)),
                }
            }
        }
        let mut out = Vec::new();
        if let Some(inputs) = self.doc.get("inputs").and_then(Item::as_table_like) {
            collect(inputs, &mut Vec::new(), &mut out);
        }
        out.into_iter()
    }

    /// the patches `name` lists itself, leaving out those its group gives it
    pub fn own_patches(&self, name: &str) -> Vec<String> {
        self.input_entries()
            .find(|&(_, pin, _)| pin == name)
            .and_then(|(_, _, item)| item.as_table_like()?.get("patches")?.as_array())
            .into_iter()
            .flat_map(|patches| patches.iter().filter_map(|listed| listed.as_str()))
            .map(str::to_owned)
            .collect()
    }

    pub fn nested_pin(&self) -> Option<&str> {
        self.input_entries()
            .find(|&(ref nest, ..)| !nest.is_empty())
            .map(|(_, pin, _)| pin)
    }

    /// each `[groups.<path>]` table by its full path, subgroups nested as
    /// `[groups.a.b]` or written `[groups."a/b"]`, rejecting keys a group
    /// can't set
    pub fn groups(&self) -> Result<BTreeMap<String, &dyn TableLike>> {
        fn collect<'doc>(
            path: &str,
            item: &'doc Item,
            out: &mut BTreeMap<String, &'doc dyn TableLike>,
        ) -> Result<()> {
            let settings = item
                .as_table_like()
                .with_context(|| format!("group '{path}' is not a table"))?;
            check_group(path)?;
            if let Some(key) = ["url", "group", "frozen"]
                .into_iter()
                .find(|&key| settings.contains_key(key))
            {
                user_bail!("group '{path}': {key} can only be set on an input");
            }
            for (key, child) in settings
                .iter()
                .filter(|&(key, child)| !Input::KEYS.contains(&key) && child.is_table_like())
            {
                collect(&format!("{path}/{key}"), child, out)?;
            }
            if out.insert(path.to_owned(), settings).is_some() {
                user_bail!("group '{path}' is declared twice, once nested and once with '/'");
            }
            Ok(())
        }
        let mut out = BTreeMap::new();
        if let Some(table) = self.doc.get("groups").and_then(Item::as_table_like) {
            for (group, item) in table.iter() {
                collect(group, item, &mut out)?;
            }
        }
        Ok(out)
    }

    /// the keys of every signer that one of `inputs` lists
    pub fn keyring(&self, inputs: &[&Input], dir: &Path) -> Result<Keyring> {
        let listed = self
            .signers()?
            .into_iter()
            .filter(|&(ref name, _)| inputs.iter().any(|input| input.signers.contains(name)))
            .collect();
        Keyring::load(listed, dir)
    }

    /// each signer's values, every one a key or a path under `.tack` to one
    pub fn signers(&self) -> Result<Vec<(SignerName, Vec<&str>)>> {
        let Some(table) = self.doc.get("signers").and_then(Item::as_table_like) else {
            return Ok(Vec::new());
        };
        table
            .iter()
            .map(|(name, item)| {
                let signer = name.parse::<SignerName>()?;
                let values = signer_values(item).with_context(|| {
                    format!("signer '{signer}' must be a string or an array of strings")
                })?;
                for value in &values {
                    if value.parse::<SignerKey>().is_err() {
                        key_file(value).with_context(|| format!("signer '{signer}'"))?;
                    }
                }
                Ok((signer, values))
            })
            .collect::<Result<Vec<_>>>()
    }

    pub fn has_signer(&self, name: &SignerName) -> bool {
        self.doc
            .get("signers")
            .and_then(Item::as_table_like)
            .is_some_and(|signers| signers.contains_key(name.as_str()))
    }

    /// files under `.tack` that the signer's value names
    pub fn signer_files(&self, name: &SignerName) -> Vec<String> {
        self.doc
            .get("signers")
            .and_then(Item::as_table_like)
            .and_then(|signers| signers.get(name.as_str()))
            .and_then(signer_values)
            .unwrap_or_default()
            .into_iter()
            .filter(|value| value.parse::<SignerKey>().is_err())
            .map(str::to_owned)
            .collect()
    }

    pub fn add_signer(&mut self, name: &SignerName, values: &[&str]) {
        let item = match *values {
            [single] => value(single),
            _ => value(values.iter().copied().collect::<Array>()),
        };
        self.ensure_table("signers").insert(name.as_str(), item);
    }

    pub fn remove_signer(&mut self, name: &SignerName) -> bool {
        self.doc_mut()
            .get_mut("signers")
            .and_then(Item::as_table_like_mut)
            .and_then(|signers| signers.remove(name.as_str()))
            .is_some()
    }

    pub fn has_input(&self, name: &str) -> bool {
        self.input_entries().any(|(_, pin, _)| pin == name)
    }

    pub fn add_input(&mut self, name: &str, url: &str, opts: &AddInputOpts<'_>) -> Result<()> {
        let table = opts.to_table(url, self.default_type()?);
        self.insert_input(name, table)
    }

    pub fn add_top_follow(&mut self, name: &str, target: &str) -> Result<()> {
        let mut entry = Table::new();
        entry.insert("follows", value(target));
        self.insert_input(name, entry)
    }

    fn insert_input(&mut self, name: &str, entry: Table) -> Result<()> {
        if self
            .doc
            .get("inputs")
            .and_then(|inputs| inputs.get(name))
            .is_some()
        {
            user_bail!("'{name}' is already taken under [inputs]");
        }
        self.ensure_table("inputs").insert(name, Item::Table(entry));
        Ok(())
    }

    pub fn remove_input(&mut self, name: &str) -> bool {
        self.take_input(name).is_some()
    }

    fn take_input(&mut self, name: &str) -> Option<Item> {
        /// removes `name` at `keys` and prunes any group tables left empty
        fn take(table: &mut dyn TableLike, keys: &[String], name: &str) -> Option<Item> {
            let Some((outer, rest)) = keys.split_first() else {
                return table.remove(name);
            };
            let group = table.get_mut(outer)?.as_table_like_mut()?;
            let removed = take(group, rest, name);
            if group.is_empty() {
                table.remove(outer);
            }
            removed
        }

        let slot = self.input_slot(name)?;
        let inputs = self.doc_mut().get_mut("inputs")?.as_table_like_mut()?;
        take(inputs, &slot, name)
    }

    /// the keys of the groups `name` nests in under `[inputs]`
    fn input_slot(&self, name: &str) -> Option<Vec<String>> {
        let (nest, ..) = self.input_entries().find(|&(_, pin, _)| pin == name)?;
        Some(nest.into_iter().map(str::to_owned).collect())
    }

    /// # Panics
    ///
    /// if `name` isn't an input table, so pass names from `inputs`
    pub fn set_frozen(&mut self, name: &str, frozen: Option<&Frozen>) {
        let entry = self
            .input_item_mut(name)
            .ok()
            .and_then(Item::as_table_like_mut)
            .expect("input listed by inputs()");
        match frozen {
            Some(&Frozen::Held) => {
                entry.insert("frozen", value(true));
            },
            Some(&Frozen::At(ref rev)) => {
                entry.insert("frozen", value(rev.as_str()));
            },
            None => {
                entry.remove("frozen");
            },
        }
    }

    pub fn add_patch(&mut self, name: &str, patch: &str) -> Result<()> {
        let item = self.input_item_mut(name)?;
        let entry = item
            .as_table_like_mut()
            .with_context(|| format!("input '{name}' is not a table"))?;
        match entry.get_mut("patches").and_then(Item::as_array_mut) {
            Some(patches) => {
                let multiline = patches.iter().any(|listed| {
                    listed
                        .decor()
                        .prefix()
                        .and_then(|prefix| prefix.as_str())
                        .is_some_and(|prefix| prefix.contains('\n'))
                });
                // a multiline array keeps its layout when the new entry takes
                // the indent of the last one, without the
                // comments above it
                let indent = patches
                    .iter()
                    .last()
                    .and_then(|last| last.decor().prefix()?.as_str())
                    .and_then(|prefix| prefix.rsplit_once('\n'))
                    .map(|(_, indent)| format!("\n{indent}"));
                patches.push(patch);
                match (multiline, indent, patches.iter_mut().last()) {
                    (true, Some(prefix), Some(added)) => added.decor_mut().set_prefix(prefix),
                    (false, ..) => patches.fmt(),
                    (true, ..) => {},
                }
            },
            None => {
                entry.insert("patches", value(Array::from_iter([patch])));
            },
        }
        if let Some(inline) = item.as_inline_table_mut() {
            inline.fmt();
        }
        Ok(())
    }

    /// whether `name` listed `patch` itself, since one its group gives it
    /// stays
    pub fn remove_patch(&mut self, name: &str, patch: &str) -> Result<bool> {
        let item = self.input_item_mut(name)?;
        let entry = item
            .as_table_like_mut()
            .with_context(|| format!("input '{name}' is not a table"))?;
        let Some(patches) = entry.get_mut("patches").and_then(Item::as_array_mut) else {
            return Ok(false);
        };
        let Some(index) = patches
            .iter()
            .position(|listed| listed.as_str() == Some(patch))
        else {
            return Ok(false);
        };
        let removed = patches.remove(index);
        if patches.is_empty() {
            entry.remove("patches");
        } else if index == 0
            && let Some(first) = patches.get_mut(0)
        {
            let prefix = removed.decor().prefix().cloned().unwrap_or_default();
            first.decor_mut().set_prefix(prefix);
        }
        if let Some(inline) = item.as_inline_table_mut() {
            inline.fmt();
        }
        Ok(true)
    }

    fn input_item_mut(&mut self, name: &str) -> Result<&mut Item> {
        let slot = self
            .input_slot(name)
            .with_context(|| format!("no input '{name}'"))?;
        let mut parent = self
            .doc_mut()
            .get_mut("inputs")
            .and_then(Item::as_table_like_mut)
            .with_context(|| format!("no input '{name}'"))?;
        for outer in slot {
            parent = parent
                .get_mut(&outer)
                .and_then(Item::as_table_like_mut)
                .with_context(|| format!("no input '{name}'"))?;
        }
        parent
            .get_mut(name)
            .with_context(|| format!("no input '{name}'"))
    }

    pub fn set_alias(&mut self, name: &str, template: &str) {
        self.ensure_table("shorturls").insert(name, value(template));
    }

    pub fn remove_alias(&mut self, name: &str) -> bool {
        self.doc_mut()
            .get_mut("shorturls")
            .and_then(Item::as_table_mut)
            .and_then(|tbl| tbl.remove(name))
            .is_some()
    }

    fn global_build_fetch(&self) -> Result<bool> {
        let Some(item) = self.doc.get("tack").and_then(|tack| tack.get("fetch_mode")) else {
            return Ok(false);
        };
        match item.as_str() {
            Some("eval") => Ok(false),
            Some("build") => Ok(true),
            _ => user_bail!("[tack] fetch_mode must be \"eval\" or \"build\""),
        }
    }

    pub fn default_type(&self) -> Result<PinType> {
        self.doc
            .get("tack")
            .and_then(|tack| tack.get("type"))
            .map_or(Ok(PinType::Flake), |item| {
                item.as_str()
                    .context("[tack] type must be a string")?
                    .parse::<PinType>()
                    .context("[tack] type")
            })
    }

    pub fn mark_recomposable(&mut self) {
        self.ensure_table("tack")
            .insert("recomposable", value(true));
    }

    /// every write goes through here so the memoized `top_follows` can't go
    /// stale
    fn doc_mut(&mut self) -> &mut DocumentMut {
        self.top_follows.take();
        &mut self.doc
    }

    fn ensure_table(&mut self, name: &str) -> &mut Table {
        let doc = self.doc_mut();
        let table = doc
            .remove(name)
            .and_then(|item| item.into_table().ok())
            .unwrap_or_default();
        doc.entry(name)
            .or_insert(Item::Table(table))
            .as_table_mut()
            .expect("table was just inserted")
    }
}

/// `[all_follow]` flattened to child -> target
struct AllFollowTable<'a> {
    item: Option<&'a Item>,
}

impl<'a> AllFollowTable<'a> {
    fn from_doc(doc: &'a DocumentMut) -> Self {
        Self {
            item: doc.get("all_follow"),
        }
    }

    fn aliases(&self) -> Result<BTreeMap<String, String>> {
        let Some(item) = self.item else {
            return Ok(BTreeMap::new());
        };
        let table = item
            .as_table_like()
            .with_context(|| "all_follow must be a table")?;
        // the resolver keeps a doubled alias's first row in sorted key order
        let mut rows = table.iter().collect::<Vec<_>>();
        rows.sort_by_key(|&(key, _)| key);
        let mut out = BTreeMap::new();
        for (key, value) in rows {
            if let Some(target) = value.as_str() {
                out.entry(key.to_owned())
                    .or_insert_with(|| target.to_owned());
            } else if let Some(arr) = value.as_array() {
                // array form uses the key as the target
                out.entry(key.to_owned()).or_insert_with(|| key.to_owned());
                for (index, el) in arr.iter().enumerate() {
                    let alias = el
                        .as_str()
                        .with_context(|| format!("all_follow.{key}[{index}] must be a string"))?;
                    out.entry(alias.to_owned())
                        .or_insert_with(|| key.to_owned());
                }
            } else {
                user_bail!("all_follow.{key} must be a string or array of strings");
            }
        }
        reject_scoped_duplicates(&out, "all_follow")?;
        Ok(out)
    }
}

/// the resolver rejects the same pair, since lookup order would otherwise
/// decide which rule wins
fn reject_scoped_duplicates(follows: &BTreeMap<String, String>, location: &str) -> Result<()> {
    for key in follows.keys() {
        if let Some((side @ ("flake" | "tack"), name)) = key.split_once(':')
            && follows.contains_key(name)
        {
            user_bail!("{location} has both '{name}' and '{side}:{name}', keep only one");
        }
    }
    Ok(())
}

/// an upstream's flake.nix inputs or its tack pins
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    Flake,
    Tack,
}

impl Display for Side {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str(match *self {
            Self::Flake => "flake",
            Self::Tack => "tack",
        })
    }
}

/// the name a `name`, `flake:name` or `tack:name` rule covers on `side`
pub fn rule_name(rule: &str, side: Side) -> Option<&str> {
    match rule.split_once(':') {
        Some(("flake", name)) => (side == Side::Flake).then_some(name),
        Some(("tack", name)) => (side == Side::Tack).then_some(name),
        _ => Some(rule),
    }
}

pub fn rules_match(rules: &BTreeSet<String>, side: Side, name: &str) -> bool {
    rules
        .iter()
        .any(|rule| rule_name(rule, side).is_some_and(|ruled| ruled == "*" || ruled == name))
}

pub struct AddInputOpts<'a> {
    pub pin_type:   PinType,
    pub unpack:     Option<Unpack>,
    pub dir:        Option<&'a str>,
    pub submodules: bool,
    pub follows:    &'a [(String, String)],
    pub tag:        Option<&'a TagTemplate>,
    pub tags_from:  Option<&'a str>,
}

impl AddInputOpts<'_> {
    fn to_table(&self, url: &str, default_type: PinType) -> Table {
        let mut entry = Table::new();
        entry.set_implicit(false);
        entry.insert("url", value(url));
        if self.pin_type != default_type {
            entry.insert("type", value(self.pin_type.as_str()));
        }
        if let Some(unpak) = self.unpack {
            entry.insert("unpack", value(unpak.as_str()));
        }
        if let Some(subdir) = self.dir {
            entry.insert("dir", value(subdir));
        }
        if self.submodules {
            entry.insert("submodules", value(true));
        }
        if let Some(template) = self.tag {
            entry.insert("tag", value(template.to_string()));
        }
        if let Some(from) = self.tags_from {
            entry.insert("tags_from", value(from));
        }
        if !self.follows.is_empty() {
            let mut follows_tbl = Table::new();
            for &(ref child, ref parent) in self.follows {
                follows_tbl.insert(child, value(parent.as_str()));
            }
            entry.insert("follows", Item::Table(follows_tbl));
        }
        entry
    }
}

#[cfg(test)]
#[path = "pins_tests.rs"]
mod tests;
