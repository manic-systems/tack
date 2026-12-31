// SPDX-License-Identifier: EUPL-1.2

use std::{
    ffi::OsStr,
    fs,
    path::{
        Path,
        PathBuf,
    },
};

use super::{
    Credential,
    FetchError,
    FetchResult,
    NixConf,
    nix_conf_files_from,
    parse_nix_conf,
    run_credentials,
};

fn label(credential: Credential) -> &'static str {
    match credential {
        Credential::Token(_) => "token",
        Credential::Anonymous => "anon",
    }
}

#[test]
fn credential_ladder_falls_back_only_for_credential_failures() {
    let mut tried = Vec::new();
    let recovered = run_credentials(Some("t"), "h", true, |credential| {
        tried.push(label(credential));
        match credential {
            Credential::Token(_) => {
                Err(FetchError::Auth {
                    what: "rejected".to_owned(),
                })
            },
            Credential::Anonymous => Ok(1_i32),
        }
    });
    assert_eq!(recovered.unwrap(), 1_i32);
    assert_eq!(tried, vec!["token", "anon"]);

    let mut count = 0_u8;
    let fatal: FetchResult<i32> = run_credentials(Some("t"), "h", true, |_| {
        count += 1;
        Err(FetchError::Transport("boom".to_owned()))
    });
    assert!(matches!(fatal, Err(FetchError::Transport(_))));
    assert_eq!(count, 1_u8);
}

#[test]
fn relative_include_loads_credentials() {
    let config_dir = tempfile::tempdir().unwrap();
    fs::write(
        config_dir.path().join("extra.conf"),
        concat!(
            "extra-access-tokens = gitlab.example.com=PAT:included\n",
            "netrc-file = /run/secrets/netrc\n",
        ),
    )
    .unwrap();

    let mut config = NixConf::default();
    parse_nix_conf(
        "netrc-file = /etc/nix/netrc\ninclude extra.conf # secrets",
        Some(config_dir.path()),
        &mut config,
        0,
    );
    assert_eq!(config.tokens["gitlab.example.com"], "included");
    assert_eq!(
        config.netrc_file.as_deref(),
        Some(Path::new("/run/secrets/netrc"))
    );
}

#[test]
fn extra_tokens_only_add_new_hosts() {
    let mut config = NixConf::default();
    parse_nix_conf(
        concat!(
            "access-tokens = gitlab.com=original\n",
            "extra-access-tokens = gitlab.com=override github.com=added",
        ),
        None,
        &mut config,
        0,
    );
    assert_eq!(config.tokens["gitlab.com"], "original");
    assert_eq!(config.tokens["github.com"], "added");
}

#[test]
fn access_tokens_replace_prior_entries() {
    let mut conf = NixConf::default();
    parse_nix_conf("access-tokens = github.com=old", None, &mut conf, 0);
    parse_nix_conf(
        "access-tokens = gitlab.com=OAuth2:new # github.com=ignored",
        None,
        &mut conf,
        0,
    );
    assert!(!conf.tokens.contains_key("github.com"));
    assert_eq!(conf.tokens["gitlab.com"], "new");
}

#[test]
fn nix_conf_files_respect_env_sources_and_precedence() {
    let xdg = Path::new("/xdg");
    assert_eq!(nix_conf_files_from(None, None, Some(xdg)), vec![
        PathBuf::from("/etc/nix/nix.conf"),
        PathBuf::from("/xdg/nix/nix.conf"),
    ]);
    assert_eq!(
        nix_conf_files_from(Some(OsStr::new("")), Some(OsStr::new("")), Some(xdg)),
        vec![PathBuf::from("/etc/nix/nix.conf")]
    );
    assert_eq!(
        nix_conf_files_from(
            Some(OsStr::new("/custom/nix")),
            Some(OsStr::new("/first.conf::/second.conf")),
            Some(xdg),
        ),
        vec![
            PathBuf::from("/custom/nix/nix.conf"),
            PathBuf::from("/second.conf"),
            PathBuf::from("/first.conf"),
        ]
    );
}

#[test]
fn nix_config_ignores_relative_includes() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("rel.conf"),
        "extra-access-tokens = rel.example.com=ignored\n",
    )
    .unwrap();
    let abs = dir.path().join("abs.conf");
    fs::write(&abs, "extra-access-tokens = abs.example.com=loaded\n").unwrap();

    let mut conf = NixConf::default();
    parse_nix_conf(
        &format!("include rel.conf\ninclude {}", abs.display()),
        None,
        &mut conf,
        0,
    );
    assert!(!conf.tokens.contains_key("rel.example.com"));
    assert_eq!(conf.tokens["abs.example.com"], "loaded");
}
