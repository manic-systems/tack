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
            Self::Github { .. } | Self::Tarball { .. } | Self::Path { .. } => None,
        }
    }
}

impl FromStr for Source {
    type Err = misstep::Report;

    fn from_str(expanded: &str) -> Result<Self> {
        if let Some(body) = expanded.strip_prefix("github:") {
            let repo = parse_forge_url(expanded, body)?;
            return Ok(Self::Github {
                owner: repo.owner,
                repo:  repo.repo,
                reff:  repo.reff,
                rev:   repo.rev,
            });
        }
        if let Some(body) = expanded.strip_prefix("gitlab:") {
            let repo = parse_forge_url(expanded, body)?;
            return Ok(Self::Gitlab {
                host:  repo.host.map_or_else(
                    || gitlab::DEFAULT_HOST.to_owned(),
                    |host| host::normalized(&host),
                ),
                owner: repo.owner,
                repo:  repo.repo,
                reff:  repo.reff,
                rev:   repo.rev,
            });
        }
        if let Some(rest) = expanded.strip_prefix("git+") {
            let (url, raw_query) = split_query_fragment(rest);
            percent_decode(url)?;
            let fields = parse_query_fields(raw_query)?;
            return Ok(Self::Git {
                url:  url.to_owned(),
                reff: fields.reff,
                rev:  fields.rev,
            });
        }
        if let Some(spec) = expanded.strip_prefix("path:") {
            return Ok(Self::Path {
                path: spec.to_owned(),
            });
        }
        if expanded.starts_with("https://") || expanded.starts_with("http://") {
            return Ok(Self::Tarball {
                url: expanded.to_owned(),
            });
        }
        user_bail!("unsupported url scheme: {expanded}")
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

#[derive(Default)]
struct QueryFields {
    host: Option<String>,
    reff: Option<String>,
    rev:  Option<String>,
}

struct ForgeUrl {
    host:  Option<String>,
    owner: String,
    repo:  String,
    reff:  Option<String>,
    rev:   Option<String>,
}

/// `owner/repo[/ref-or-rev][?query]`, the body nix's github and gitlab urls
/// share
fn parse_forge_url(expanded: &str, body: &str) -> Result<ForgeUrl> {
    let (path, query) = split_query_fragment(body);
    let (owner, rest) = path.split_once('/').unwrap_or((path, ""));
    let (repo, path_ref) = rest.split_once('/').unwrap_or((rest, ""));
    if owner.is_empty() || repo.is_empty() {
        user_bail!("malformed url: {expanded}");
    }
    let fields = parse_query_fields(query)?;
    let (path_reff, path_rev) = match percent_decode(path_ref)? {
        empty if empty.is_empty() => (None, None),
        rev if is_sha1(&rev) => (None, Some(rev.to_ascii_lowercase())),
        reff => (Some(reff), None),
    };
    Ok(ForgeUrl {
        host:  fields.host,
        owner: percent_decode(owner)?,
        repo:  percent_decode(repo)?,
        reff:  fields.reff.or(path_reff),
        rev:   fields.rev.or(path_rev),
    })
}

fn is_sha1(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn parse_query_fields(query: Option<&str>) -> Result<QueryFields> {
    let mut fields = QueryFields::default();
    let Some(raw_query) = query else {
        return Ok(fields);
    };
    for kv in raw_query.split('&') {
        let Some((key, value)) = kv.split_once('=') else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let decoded = percent_decode(value)?;
        match key {
            "host" => fields.host = Some(decoded),
            "ref" => fields.reff = Some(decoded),
            "rev" => {
                // nix rejects anything but a full hash, so a short one would
                // only fail later at eval
                if !matches!(decoded.len(), 40 | 64)
                    || !decoded.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    user_bail!("rev '{decoded}' must be a full commit hash");
                }
                fields.rev = Some(decoded.to_ascii_lowercase());
            },
            _ => {},
        }
    }
    Ok(fields)
}

pub fn clone_url(host: &str, owner: &str, repo: &str) -> String {
    format!("https://{host}/{owner}/{repo}.git")
}

pub fn normalize_host(host: &str) -> String {
    host::normalized(host)
}

fn percent_decode(value: &str) -> Result<String> {
    // the decoder passes a broken escape through as text
    let escaped = value.split('%').skip(1).all(|rest| {
        rest.as_bytes()
            .get(..2)
            .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
    });
    if escaped && let Ok(decoded) = percent_encoding::percent_decode_str(value).decode_utf8() {
        return Ok(decoded.into_owned());
    }
    user_bail!("invalid percent-encoding in '{value}'")
}

#[cfg(test)] mod tests;
