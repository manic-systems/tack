// SPDX-License-Identifier: EUPL-1.2

use std::{
    path::{
        Path,
        PathBuf,
    },
    time::Duration,
};

use misstep::{
    Result,
    ResultExt as _,
};
use serde::Deserialize;

use super::{
    CompareStatus,
    FetchResult,
    archive::{
        TarFormat,
        unpack_tar_stream,
    },
    auth::{
        record_fetch_warning,
        with_credential_fallback,
    },
    error::FetchError,
    git,
    http::HttpClient,
    percent_encode,
    time::epoch_from_iso,
};
use crate::source::clone_url;

#[derive(Clone, Copy)]
struct GitlabClient {
    http: HttpClient,
}

impl GitlabClient {
    fn global() -> Self {
        Self {
            http: HttpClient::global(),
        }
    }

    fn resolve_ref(self, host: &str, owner: &str, repo: &str, reff: &str) -> FetchResult<String> {
        let project = encoded_project(owner, repo);
        let ref_name = percent_encode(reff);
        let url = format!(
            "https://{host}/api/v4/projects/{project}/repository/commits?ref_name={ref_name}&per_page=1"
        );
        let commits: Vec<GitlabCommit> =
            self.http
                .gitlab_json(&url, host, Some(Duration::from_secs(5)))?;
        commits
            .into_iter()
            .next()
            .and_then(|commit| commit.id)
            .filter(|id| id.len() == 40 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| FetchError::Gitlab(format!("{url}: no valid commit id for {reff}")))
    }

    fn merge_base(
        self,
        host: &str,
        owner: &str,
        repo: &str,
        old: &str,
        new: &str,
    ) -> FetchResult<Option<CompareStatus>> {
        let url = merge_base_url(host, owner, repo, old, new);
        let parsed =
            self.http
                .gitlab_json::<GitlabCommit>(&url, host, Some(Duration::from_secs(5)))?;
        Ok(parsed.id.as_deref().map(|base| classify(base, old, new)))
    }

    fn download_archive(
        self,
        host: &str,
        owner: &str,
        repo: &str,
        rev: &str,
        into: &Path,
    ) -> Result<PathBuf> {
        if owner.contains('/') {
            record_fetch_warning(format!(
                "gitlab subgroup {owner}/{repo} is unsupported by nix's fetchTree; the pin \
                 fetches but will not evaluate"
            ));
        }
        let url = archive_url(host, owner, repo, rev);
        with_credential_fallback(host, true, |credential| {
            let request = HttpClient::with_credential(self.http.get(&url), credential);
            let mut resp = self
                .http
                .call(request)
                .map_err(|err| FetchError::from_ureq(err, &url))?;
            if resp.status() != 200 {
                return Err(FetchError::from_response(&mut resp, &url));
            }
            unpack_tar_stream(resp.body_mut().as_reader(), TarFormat::Gz, into)
                .map_err(|err| FetchError::Transport(format!("download {url}: {err}")))
        })
        .map_err(|err| misstep::report!("download {url}: {err}"))
    }

    fn commit_last_modified(self, host: &str, owner: &str, repo: &str, rev: &str) -> Option<i64> {
        let project = encoded_project(owner, repo);
        let sha = percent_encode(rev);
        let url = format!("https://{host}/api/v4/projects/{project}/repository/commits/{sha}");
        let commit = self
            .http
            .gitlab_json::<GitlabCommitDate>(&url, host, Some(Duration::from_secs(5)))
            .ok()?;
        epoch_from_rfc3339(commit.committed_date.as_deref()?).ok()
    }
}

pub(super) fn download_archive(
    host: &str,
    owner: &str,
    repo: &str,
    rev: &str,
    into: &Path,
) -> Result<PathBuf> {
    GitlabClient::global().download_archive(host, owner, repo, rev, into)
}

pub(super) fn commit_last_modified(host: &str, owner: &str, repo: &str, rev: &str) -> Option<i64> {
    GitlabClient::global().commit_last_modified(host, owner, repo, rev)
}

pub(super) fn current_rev(
    host: &str,
    owner: &str,
    repo: &str,
    reff: Option<&str>,
    pinned: Option<&str>,
) -> Result<String> {
    if let Some(rev) = pinned {
        return Ok(rev.to_owned());
    }
    GitlabClient::global()
        .resolve_ref(host, owner, repo, reff.unwrap_or("HEAD"))
        .or_else(|api_error| {
            git::current_rev(&clone_url(host, owner, repo), reff, None)
                .with_context(|| format!("GitLab API ref lookup failed: {api_error}"))
        })
}

fn encoded_project(owner: &str, repo: &str) -> String {
    percent_encode(&format!("{owner}/{repo}")).into_owned()
}

fn archive_url(host: &str, owner: &str, repo: &str, rev: &str) -> String {
    let project = encoded_project(owner, repo);
    let sha = percent_encode(rev);
    format!("https://{host}/api/v4/projects/{project}/repository/archive.tar.gz?sha={sha}")
}

/// nix expects utc not gitlab's offset wall clock
fn epoch_from_rfc3339(input: &str) -> Result<i64> {
    let wall_clock = epoch_from_iso(input)?;
    Ok(wall_clock - offset_seconds(input)?)
}

fn offset_seconds(input: &str) -> Result<i64> {
    use misstep::{
        OptionExt as _,
        bail,
    };
    let raw_tail = input
        .get(19..)
        .with_context(|| format!("bad timestamp: {input}"))?;
    let zone = raw_tail.trim_start_matches(|ch: char| ch == '.' || ch.is_ascii_digit());
    if zone == "Z" || zone.is_empty() {
        return Ok(0);
    }
    let (sign, body) = if let Some(rest) = zone.strip_prefix('+') {
        (1, rest)
    } else if let Some(rest) = zone.strip_prefix('-') {
        (-1, rest)
    } else {
        bail!("bad timezone offset: {input}")
    };
    let (hh, mm) = body
        .split_once(':')
        .with_context(|| format!("bad timezone offset: {input}"))?;
    let hours = hh
        .parse::<u8>()
        .with_context(|| format!("bad timezone offset: {input}"))?;
    let mins = mm
        .parse::<u8>()
        .with_context(|| format!("bad timezone offset: {input}"))?;
    Ok(sign * (i64::from(hours) * 3_600 + i64::from(mins) * 60))
}

pub(super) fn compare_status(
    host: &str,
    owner: &str,
    repo: &str,
    base: &str,
    head: &str,
) -> FetchResult<Option<CompareStatus>> {
    GitlabClient::global().merge_base(host, owner, repo, base, head)
}

pub fn merge_request(host: &str, owner: &str, repo: &str, iid: u64) -> FetchResult<MergeRequest> {
    let project = encoded_project(owner, repo);
    let url = format!("https://{host}/api/v4/projects/{project}/merge_requests/{iid}");
    HttpClient::global().gitlab_json(&url, host, Some(Duration::from_secs(5)))
}

/// whether `rev` already has `commit` in its history
pub fn contains_commit(
    host: &str,
    owner: &str,
    repo: &str,
    rev: &str,
    commit: &str,
) -> FetchResult<bool> {
    let status = compare_status(host, owner, repo, commit, rev)?;
    Ok(matches!(
        status,
        Some(CompareStatus::Ahead | CompareStatus::Identical)
    ))
}

#[derive(Deserialize)]
pub struct MergeRequest {
    pub state:             MergeState,
    /// the head commit of the source branch
    pub sha:               String,
    pub merge_commit_sha:  Option<String>,
    pub squash_commit_sha: Option<String>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MergeState {
    Opened,
    Closed,
    Locked,
    Merged,
}

fn merge_base_url(host: &str, owner: &str, repo: &str, old: &str, new: &str) -> String {
    let project = encoded_project(owner, repo);
    let (old_ref, new_ref) = (percent_encode(old), percent_encode(new));
    format!(
        "https://{host}/api/v4/projects/{project}/repository/merge_base?refs[]={old_ref}&refs[]=\
         {new_ref}"
    )
}

fn classify(merge_base: &str, old: &str, new: &str) -> CompareStatus {
    if merge_base == old {
        CompareStatus::Ahead
    } else if merge_base == new {
        CompareStatus::Behind
    } else {
        CompareStatus::Diverged
    }
}

#[derive(Deserialize)]
struct GitlabCommit {
    id: Option<String>,
}

#[derive(Deserialize)]
struct GitlabCommitDate {
    committed_date: Option<String>,
}
