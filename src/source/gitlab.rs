// SPDX-License-Identifier: EUPL-1.2

use super::{
    git_url,
    host,
};

pub const DEFAULT_HOST: &str = "gitlab.com";

pub type RepoRef = git_url::RepoRef;

pub fn parse_git_url(url: &str) -> Option<RepoRef> {
    git_url::parse(url).filter(|repo| host::is_gitlab(&repo.host))
}

pub fn is_default_host(host: &str) -> bool {
    host::normalized(host) == DEFAULT_HOST
}
