// SPDX-License-Identifier: EUPL-1.2

pub mod forge;
pub mod git_url;
pub mod id;

pub mod gitlab;
mod host;

use std::{
    borrow::Cow,
    ffi::OsStr,
    path::{
        Component,
        Path,
        PathBuf,
    },
    str::FromStr,
};

use misstep::Result;

use crate::error::user_bail;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Github {
        owner: String,
        repo:  String,
        reff:  Option<String>,
        rev:   Option<String>,
    },
    Git {
        url:  String,
        reff: Option<String>,
        rev:  Option<String>,
    },
    Gitlab {
        host:  String,
        owner: String,
        repo:  String,
        reff:  Option<String>,
        rev:   Option<String>,
    },
    Tarball {
        url: String,
    },
    /// one file, not unpacked, as nix locks a `file://` url, or another
    /// one written `file+https://`: it has no tree, so no flake.nix or .tack
    File {
        url: String,
    },
    Path {
        path: String,
    },
}

pub struct GitTarget<'a> {
    pub url:  Cow<'a, str>,
    pub reff: Option<&'a str>,
    pub rev:  Option<&'a str>,
}

impl Source {
    /// nix rejects anything but a full hash, so a short one would only fail
    /// later at eval
    pub fn full_rev(&self, expanded: &str) -> Result<()> {
        if let Self::Github {
            rev: Some(ref rev), ..
        }
        | Self::Gitlab {
            rev: Some(ref rev), ..
        }
        | Self::Git {
            rev: Some(ref rev), ..
        } = *self
            && !(matches!(rev.len(), 40 | 64) && rev.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            user_bail!("rev '{rev}' must be a full commit hash: {expanded}");
        }
        Ok(())
    }

    pub fn parse_unchecked(expanded: &str) -> Result<Self> {
        if let Some(body) = expanded.strip_prefix("github:") {
            let (path, raw_query) = split_query_fragment(body);
            let fields = parse_query_fields(raw_query);
            let Some((owner_raw, rest)) = path.split_once('/') else {
                user_bail!("malformed github url: {expanded}");
            };
            let (repo_raw, path_ref) = rest.split_once('/').unwrap_or((rest, ""));
            if owner_raw.is_empty() || repo_raw.is_empty() {
                user_bail!("malformed github url: {expanded}");
            }
            let reff = fields
                .reff
                .map(ToOwned::to_owned)
                .or_else(|| (!path_ref.is_empty()).then(|| path_ref.to_owned()));
            return Ok(Self::Github {
                owner: decode_path_segment(owner_raw),
                repo: decode_path_segment(repo_raw),
                reff,
                rev: fields.rev.map(ToOwned::to_owned),
            });
        }
        if let Some(body) = expanded.strip_prefix("gitlab:") {
            let Some(parsed) = gitlab::parse_flake_url(body) else {
                user_bail!("malformed gitlab url: {expanded}");
            };
            return Ok(Self::Gitlab {
                host:  parsed.host,
                owner: parsed.owner,
                repo:  parsed.repo,
                reff:  parsed.reff,
                rev:   parsed.rev,
            });
        }
        if let Some(rest) = expanded.strip_prefix("git+") {
            let (url, raw_query) = split_query_fragment(rest);
            let fields = parse_query_fields(raw_query);
            return Ok(Self::Git {
                url:  url.to_owned(),
                reff: fields.reff.map(ToOwned::to_owned),
                rev:  fields.rev.map(ToOwned::to_owned),
            });
        }
        if let Some(spec) = expanded.strip_prefix("path:") {
            return Ok(Self::Path {
                path: spec.to_owned(),
            });
        }
        if expanded.starts_with("file://") {
            return Ok(Self::File {
                url: expanded.to_owned(),
            });
        }
        if let Some(url) = expanded.strip_prefix("file+") {
            return Ok(Self::File {
                url: url.to_owned(),
            });
        }
        if expanded.starts_with("https://") || expanded.starts_with("http://") {
            return Ok(Self::Tarball {
                url: expanded.to_owned(),
            });
        }
        user_bail!("unsupported url scheme: {expanded}")
    }

    pub fn git_target(&self) -> Option<GitTarget<'_>> {
        match *self {
            Self::Git {
                ref url,
                ref reff,
                ref rev,
            } => {
                Some(GitTarget {
                    url:  Cow::Borrowed(url),
                    reff: reff.as_deref(),
                    rev:  rev.as_deref(),
                })
            },
            Self::Gitlab {
                ref host,
                ref owner,
                ref repo,
                ref reff,
                ref rev,
            } => {
                Some(GitTarget {
                    url:  Cow::Owned(clone_url(host, owner, repo)),
                    reff: reff.as_deref(),
                    rev:  rev.as_deref(),
                })
            },
            Self::Github { .. } | Self::Tarball { .. } | Self::File { .. } | Self::Path { .. } => {
                None
            },
        }
    }
}

impl FromStr for Source {
    type Err = misstep::Report;

    fn from_str(expanded: &str) -> Result<Self> {
        let source = Self::parse_unchecked(expanded)?;
        source.full_rev(expanded)?;
        Ok(source)
    }
}

pub struct LocalizedUrl {
    pub url:     String,
    pub warning: Option<String>,
}

pub fn localize_path_url_with_warning(expanded: &str, tack_dir: &Path) -> LocalizedUrl {
    let Some(spec) = expanded.strip_prefix("path:") else {
        return LocalizedUrl {
            url:     expanded.to_owned(),
            warning: None,
        };
    };
    let (path, warning) = localize_path_spec(spec, tack_dir);
    LocalizedUrl {
        url: format!("path:{path}"),
        warning,
    }
}

fn localize_path_spec(spec: &str, tack_dir: &Path) -> (String, Option<String>) {
    let root = lexical_normalize(&project_root_of(tack_dir));
    let raw = if Path::new(spec).is_absolute() {
        PathBuf::from(spec)
    } else {
        root.join(spec)
    };
    let target = lexical_normalize(&raw);
    let warning =
        (!target.exists()).then(|| format!("path pin target not found: {}", target.display()));
    // external targets stay absolute so `..` cannot escape the store copy
    let path = if target.starts_with(&root) {
        relative_from(tack_dir, &target)
    } else {
        target.to_string_lossy().into_owned()
    };
    (path, warning)
}

fn project_root_of(tack_dir: &Path) -> PathBuf {
    if tack_dir.file_name() == Some(OsStr::new(".tack")) {
        tack_dir
            .parent()
            .map_or_else(|| tack_dir.to_path_buf(), Path::to_path_buf)
    } else {
        tack_dir.to_path_buf()
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            },
            Component::CurDir => {},
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(component.as_os_str());
            },
        }
    }
    out
}

fn relative_from(base: &Path, target: &Path) -> String {
    let normalized_base = lexical_normalize(base);
    let mut base_components = normalized_base.components().peekable();
    let mut target_components = target.components().peekable();
    while let (Some(left), Some(right)) = (base_components.peek(), target_components.peek()) {
        if left == right {
            base_components.next();
            target_components.next();
        } else {
            break;
        }
    }
    let mut rel = PathBuf::new();
    for _ in base_components {
        rel.push("..");
    }
    for component in target_components {
        rel.push(component.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        rel.push(".");
    }
    rel.to_string_lossy().into_owned()
}

pub fn split_query_fragment(value: &str) -> (&str, Option<&str>) {
    let without_fragment = strip_fragment(value);
    without_fragment
        .split_once('?')
        .map_or((without_fragment, None), |(path, query)| {
            (path, Some(query))
        })
}

fn strip_query_fragment(value: &str) -> &str {
    split_query_fragment(value).0
}

fn strip_fragment(value: &str) -> &str {
    value
        .split_once('#')
        .map_or(value, |(without_fragment, _fragment)| without_fragment)
}

/// a flake url's `dir` and `submodules`, which Nix reads out of the query
/// of a url of any scheme, and the url without them, as tack keeps both in
/// fields of their own
pub struct FlakeQuery {
    pub url:        String,
    pub dir:        Option<String>,
    pub submodules: Option<bool>,
}

impl FlakeQuery {
    pub fn of(url: &str) -> Self {
        let (body, fragment) = url
            .split_once('#')
            .map_or((url, None), |(body, fragment)| (body, Some(fragment)));
        let (base, query) = body.split_once('?').unwrap_or((body, ""));
        let mut dir = None;
        let mut submodules = None;
        let mut kept = Vec::new();
        for param in query.split('&').filter(|param| !param.is_empty()) {
            match param.split_once('=') {
                Some(("dir", value)) => {
                    dir = Some(
                        percent_encoding::percent_decode_str(value)
                            .decode_utf8_lossy()
                            .into_owned(),
                    );
                },
                // as Nix reads a boolean parameter
                Some(("submodules", value)) => submodules = Some(value == "1"),
                _ => kept.push(param),
            }
        }
        let mut out = base.to_owned();
        if !kept.is_empty() {
            out.push('?');
            out.push_str(&kept.join("&"));
        }
        if let Some(after) = fragment {
            out.push('#');
            out.push_str(after);
        }
        Self {
            url: out,
            dir: dir.filter(|found: &String| !found.is_empty()),
            submodules,
        }
    }

    /// the pin's `dir`, from its own field or the url, refused where they
    /// disagree
    pub fn dir_with<'a>(&'a self, name: &str, field: Option<&'a str>) -> Result<Option<&'a str>> {
        match (field, self.dir.as_deref()) {
            (Some(given), Some(in_url)) if given != in_url => {
                user_bail!("'{name}' has dir '{given}', and its url dir '{in_url}': keep one")
            },
            (given, in_url) => Ok(given.or(in_url)),
        }
    }

    /// the pin's `submodules`, from its own field or the url, refused where
    /// they disagree
    pub fn submodules_with(&self, name: &str, field: Option<bool>) -> Result<bool> {
        match (field, self.submodules) {
            (Some(given), Some(in_url)) if given != in_url => {
                user_bail!(
                    "'{name}' has submodules = {given}, and its url submodules = {in_url}: keep \
                     one"
                )
            },
            (given, in_url) => Ok(given.or(in_url).unwrap_or(false)),
        }
    }
}

#[derive(Default)]
struct QueryFields<'a> {
    pub host: Option<&'a str>,
    pub reff: Option<&'a str>,
    pub rev:  Option<&'a str>,
}

fn parse_query_fields(query: Option<&str>) -> QueryFields<'_> {
    let mut fields = QueryFields::default();
    let Some(raw_query) = query else {
        return fields;
    };
    for kv in raw_query.split('&') {
        let Some((key, value)) = kv.split_once('=') else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        match key {
            "host" => fields.host = Some(value),
            "ref" => fields.reff = Some(value),
            "rev" => fields.rev = Some(value),
            _ => {},
        }
    }
    fields
}

pub fn clone_url(host: &str, owner: &str, repo: &str) -> String {
    format!("https://{host}/{owner}/{repo}.git")
}

pub fn normalize_host(host: &str) -> String {
    host::normalized(host)
}

fn decode_path_segment(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .map_or_else(|_| value.to_owned(), Into::into)
}

#[cfg(test)] mod tests;
