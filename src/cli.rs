// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::BTreeSet,
    io::{
        self,
        Write as _,
    },
};

use caress::Shell;
use pound::{
    Parse,
    complete::{
        Candidate,
        Partial,
    },
};

use crate::{
    fetch::github::GithubUser,
    pins::{
        Input,
        PinType,
        PinsDoc,
        Unpack,
    },
    project::Project,
    signers::SignerName,
    tag::TagTemplate,
};

/// the parsed subcommand, in the shape the rest of tack consumes
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Init {
        force:    bool,
        resolver: bool,
        flake:    bool,
        convert:  bool,
    },
    Update {
        exclude:         Vec<String>,
        names:           Vec<String>,
        accept:          bool,
        refresh_patches: bool,
    },
    Look {
        exclude: Vec<String>,
        names:   Vec<String>,
        verbose: bool,
    },
    Tree {
        exclude: Vec<String>,
        names:   Vec<String>,
    },
    Verify {
        base: Option<String>,
    },
    Add(AddArgs),
    Rm {
        name: String,
    },
    Alias {
        name:     String,
        template: Option<String>,
        rm:       bool,
    },
    SetFrozen {
        names:  Vec<String>,
        frozen: bool,
    },
    Signer(SignerAction),
    Patch(PatchAction),
    Materialize {
        names: Vec<String>,
    },
    Dedup,
    Undo {
        list: bool,
    },
    Redo,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AddArgs {
    pub name:       String,
    pub url:        Option<String>,
    pub pin_type:   Option<PinType>,
    pub unpack:     Option<Unpack>,
    pub dir:        Option<String>,
    pub submodules: bool,
    pub follows:    Vec<(String, String)>,
    pub template:   Option<TagTemplate>,
    pub tags_from:  Option<String>,
}

pound::from_str!(SignerName, GithubUser, TagTemplate);

#[derive(Debug, PartialEq, Eq, Parse)]
pub enum SignerAction {
    /// trust a signer's keys, fetched from GitHub or given as a key or file
    Add {
        /// signer name, as pins list it under signers
        name:   SignerName,
        /// a public key, or a file holding one
        key:    Option<String>,
        /// fetch the signing keys this GitHub user publishes
        #[pound(long)]
        github: Option<GithubUser>,
    },
    /// stop trusting a signer that no pin lists
    Rm {
        /// signer name
        #[pound(complete = signer_names)]
        name: SignerName,
    },
    /// show each signer's keys and the pins that list it
    List,
}

/// flake-like toml nix pins, lazily fetched and transformed
#[derive(Parse)]
#[pound(name = "tack")]
enum Cli {
    /// scaffold a .tack dir (default.nix, pins.toml, pins.lock.json)
    Init {
        /// overwrite tack-managed files that already exist
        #[pound(long)]
        force:    bool,
        /// refresh only the resolver (default.nix)
        #[pound(long)]
        resolver: bool,
        /// also scaffold a recomposable flake.nix
        #[pound(long)]
        flake:    bool,
        /// import inputs from an existing flake.nix into pins.toml
        #[pound(long)]
        convert:  bool,
    },
    /// fetch pins and rewrite the lock
    Update {
        /// relock drifted pins instead of failing
        #[pound(long)]
        accept:          bool,
        /// download remote patches again instead of reusing the vendored ones
        #[pound(long)]
        refresh_patches: bool,
        /// pins or groups to leave alone (repeatable, or comma-separated)
        #[pound(long, complete = pin_names)]
        exclude:         Vec<String>,
        /// pins or groups to update (default: all)
        #[pound(complete = pin_names)]
        names:           Vec<String>,
    },
    /// show upstream drift without writing the lock
    #[pound(alias = "rook")]
    Look {
        /// list the freshest commits for each changed pin
        #[pound(short, long)]
        verbose: bool,
        /// pins or groups to leave alone (repeatable, or comma-separated)
        #[pound(long, complete = pin_names)]
        exclude: Vec<String>,
        /// pins or groups to inspect (default: all)
        #[pound(complete = pin_names)]
        names:   Vec<String>,
    },
    /// check that locked commits are signed by their pins' declared signers
    Verify {
        /// trusted git ref to read the previous lock from, so only new commits
        /// need checking
        #[pound(long)]
        base: Option<String>,
    },
    /// show each pin's locked inputs and what they follow
    Tree {
        /// pins or groups to leave out (repeatable, or comma-separated)
        #[pound(long, complete = pin_names)]
        exclude: Vec<String>,
        /// pins or groups to show (default: all)
        #[pound(complete = pin_names)]
        names:   Vec<String>,
    },
    /// add a pin
    #[pound(after_help = "examples:
  tack add nixpkgs github:NixOS/nixpkgs/nixos-unstable
  tack add bagel github:manic-systems/bagel --follows nixpkgs
  tack add nixpkgs --follows hyprland/nixpkgs
  tack add nix git+https://github.com/NixOS/nix?ref=2.31-maintenance --fetch
  tack add proton-ge github:GloriousEggroll/proton-ge-custom --fetch --tag GE-Proton{version}
  tack add nvim 'https://github.com/neovim/neovim/releases/download/{tag}/nvim-linux-x86_64.tar.gz' \\
    --fixed --tag 'v{version}'")]
    Add {
        /// input name
        name:       String,
        /// pin url (shorturl ok; ?rev=<sha> pins a commit), or none to follow
        /// another pin's input given as --follows pin/input
        url:        Option<String>,
        /// pin a flake, overriding [tack] type
        #[pound(long, group = kind)]
        flake:      bool,
        /// pin a source tree only, no flake eval
        #[pound(long, group = kind)]
        fetch:      bool,
        /// pin a fixed-output derivation
        #[pound(long, group = kind)]
        fixed:      bool,
        /// for --fixed: how to materialise the download
        #[pound(long, requires = fixed)]
        unpack:     Option<Unpack>,
        /// subdir holding flake.nix
        #[pound(long)]
        dir:        Option<String>,
        /// fetch git submodules
        #[pound(long)]
        submodules: bool,
        /// follows child=parent (repeatable; a bare child follows its namesake)
        #[pound(long, complete = input_names)]
        follows:    Vec<String>,
        /// follow the newest tag matching a template like v{version}
        #[pound(long)]
        tag:        Option<TagTemplate>,
        /// for --fixed: read --tag's tags from this repo or http(s) page
        #[pound(long, requires = [fixed, tag])]
        tags_from:  Option<String>,
    },
    /// remove a pin
    Rm {
        /// input name
        #[pound(complete = input_names)]
        name: String,
    },
    /// define or remove a shorturl alias
    #[pound(after_help = "examples:
  tack alias gh 'github:{path}'
  tack alias manic 'gh:manic-systems/{path}'
  tack alias --rm manic")]
    Alias {
        /// alias name
        name:     String,
        /// expansion template containing {path}
        template: Option<String>,
        /// remove the alias instead of defining it
        #[pound(long)]
        rm:       bool,
    },
    /// hold pins at their locked rev unless `tack update` names them
    Freeze {
        /// pins or groups to freeze
        #[pound(complete = pin_names)]
        names: Vec<String>,
    },
    /// let `tack update` move frozen pins again
    Unfreeze {
        /// pins or groups to unfreeze
        #[pound(complete = pin_names)]
        names: Vec<String>,
    },
    /// manage the keys pins can require commits to be signed by
    Signer {
        #[pound(subcommand)]
        action: SignerAction,
    },
    /// manage patches applied to a pin
    Patch {
        #[pound(subcommand)]
        action: PatchAction,
    },
    /// rebuild patched pins that are missing from this machine's nix store
    Materialize {
        /// pins to materialize (default: all)
        #[pound(complete = input_names)]
        names: Vec<String>,
    },
    /// collapse duplicate pins onto a single source
    Dedup,
    /// revert the last tack edit
    Undo {
        /// list the undo history
        #[pound(long, exclusive)]
        list: bool,
    },
    /// reapply an undone edit
    Redo,
    /// print a shell completion script
    Completion {
        /// shell to print for: bash, zsh, fish, nu, elvish or powershell
        #[pound(complete = shell_names)]
        shell: Shell,
    },
}

#[derive(Parse, Debug, PartialEq, Eq)]
pub enum PatchAction {
    /// apply a patch, vendoring remote ones under patches/<name>/
    Add {
        /// input name
        #[pound(complete = input_names)]
        name:   String,
        /// pull request, merge request or commit url, patch url, or local file
        source: String,
    },
    /// re-download remote patches and rebuild the patched tree
    Update {
        /// pins to refresh (default: all)
        #[pound(complete = input_names)]
        names: Vec<String>,
    },
    /// drop a patch from a pin
    Rm {
        /// input name
        #[pound(complete = input_names)]
        name:   String,
        /// the patch as listed in pins.toml
        #[pound(complete = patch_sources)]
        source: String,
    },
}

/// parse argv into a command, or `None` after printing a completion script
pub fn parse() -> Option<Command> {
    caress::handle(Cli::SPEC);
    Cli::parse().into_command()
}

fn project_pins() -> Option<PinsDoc> {
    Project::discover().ok()?.load_pins().ok()
}

fn project_inputs() -> Vec<Input> {
    project_pins()
        .and_then(|doc| doc.inputs().ok())
        .unwrap_or_default()
}

fn input_names(_partial: &Partial<'_, '_>, _typed: &str) -> Vec<Candidate> {
    project_inputs()
        .into_iter()
        .map(|input| Candidate::new(input.name).help(input.url))
        .collect()
}

fn pin_names(_partial: &Partial<'_, '_>, _typed: &str) -> Vec<Candidate> {
    let inputs = project_inputs();
    let groups = inputs
        .iter()
        .filter_map(|input| input.group.as_deref())
        .collect::<BTreeSet<_>>();
    groups
        .into_iter()
        .map(|group| Candidate::new(group).help("group"))
        .chain(
            inputs
                .iter()
                .map(|input| Candidate::new(&input.name).help(&input.url)),
        )
        .collect()
}

fn signer_names(_partial: &Partial<'_, '_>, _typed: &str) -> Vec<Candidate> {
    let Some(doc) = project_pins() else {
        return Vec::new();
    };

    doc.signers()
        .map(|signers| {
            signers
                .into_iter()
                .map(|(name, _)| Candidate::new(name.as_str()))
                .collect()
        })
        .unwrap_or_default()
}

/// the spellings [`caress::Shell`] accepts, with a friendlier name for `nu`
fn shell_names(_partial: &Partial<'_, '_>, _typed: &str) -> Vec<Candidate> {
    [
        ("bash", "bash"),
        ("zsh", "zsh"),
        ("fish", "fish"),
        ("nu", "nushell"),
        ("elvish", "elvish"),
        ("powershell", "powershell"),
    ]
    .into_iter()
    .map(|(name, help)| Candidate::new(name).help(help))
    .collect()
}

/// the patches the pin named earlier on the line declares in pins.toml
fn patch_sources(partial: &Partial<'_, '_>, _typed: &str) -> Vec<Candidate> {
    let Some(name) = partial.arg("name").and_then(|given| given.last()) else {
        return Vec::new();
    };
    project_inputs()
        .into_iter()
        .filter(|input| input.name == name)
        .flat_map(|input| input.patches)
        .map(|patch| Candidate::new(patch.to_string()))
        .collect()
}

impl Command {
    pub fn history_label(&self) -> String {
        match *self {
            Self::Init {
                resolver,
                convert,
                flake,
                force,
            } => {
                if resolver {
                    "init --resolver"
                } else if convert {
                    "init --convert"
                } else if flake {
                    "init --flake"
                } else if force {
                    "init --force"
                } else {
                    "init"
                }
                .to_owned()
            },
            Self::Update {
                ref exclude,
                ref names,
                ..
            } => {
                let mut parts = vec!["update".to_owned()];
                parts.extend(names.iter().cloned());
                if !exclude.is_empty() {
                    parts.push(format!("--exclude {}", exclude.join(",")));
                }
                parts.join(" ")
            },
            Self::Add(ref args) => format!("add {}", args.name),
            Self::SetFrozen { ref names, frozen } => {
                let verb = if frozen { "freeze" } else { "unfreeze" };
                format!("{verb} {}", names.join(" "))
            },
            Self::Signer(SignerAction::Add { ref name, .. }) => format!("signer add {name}"),
            Self::Signer(SignerAction::Rm { ref name }) => format!("signer rm {name}"),
            Self::Rm { ref name } => format!("rm {name}"),
            Self::Patch(PatchAction::Add { ref name, .. }) => format!("patch add {name}"),
            Self::Patch(PatchAction::Update { ref names }) => {
                let mut parts = vec!["patch update".to_owned()];
                parts.extend(names.iter().cloned());
                parts.join(" ")
            },
            Self::Patch(PatchAction::Rm { ref name, .. }) => format!("patch rm {name}"),
            Self::Materialize { .. } => "materialize".to_owned(),
            Self::Alias { ref name, rm, .. } => {
                if rm {
                    format!("alias --rm {name}")
                } else {
                    format!("alias {name}")
                }
            },
            Self::Look { .. }
            | Self::Tree { .. }
            | Self::Verify { .. }
            | Self::Signer(SignerAction::List)
            | Self::Dedup
            | Self::Undo { .. }
            | Self::Redo => String::new(),
        }
    }
}

impl Cli {
    /// turn a parsed command line into an app command, or print a completion
    /// script and return `None`
    #[expect(
        clippy::too_many_lines,
        reason = "a flat mapping from the parser to the app command"
    )]
    fn into_command(self) -> Option<Command> {
        let command = match self {
            Self::Completion { shell } => {
                let _write_result = write!(io::stdout(), "{}", shell.script("tack"));
                return None;
            },
            Self::Init {
                force,
                resolver,
                flake,
                convert,
            } => {
                Command::Init {
                    force,
                    resolver,
                    flake,
                    convert,
                }
            },
            Self::Update {
                accept,
                refresh_patches,
                exclude,
                names,
            } => {
                Command::Update {
                    names,
                    exclude: split_list(&exclude),
                    accept,
                    refresh_patches,
                }
            },
            Self::Look {
                verbose,
                exclude,
                names,
            } => {
                Command::Look {
                    names,
                    exclude: split_list(&exclude),
                    verbose,
                }
            },
            Self::Tree { exclude, names } => {
                Command::Tree {
                    names,
                    exclude: split_list(&exclude),
                }
            },
            Self::Verify { base } => Command::Verify { base },
            Self::Add {
                name,
                url,
                flake,
                fetch,
                fixed,
                unpack,
                dir,
                submodules,
                follows,
                tag,
                tags_from,
            } => {
                let pin_type = if fixed {
                    Some(PinType::Fixed)
                } else if fetch {
                    Some(PinType::Fetch)
                } else {
                    flake.then_some(PinType::Flake)
                };
                Command::Add(AddArgs {
                    name,
                    url,
                    pin_type,
                    unpack,
                    dir,
                    submodules,
                    follows: follows.iter().map(|rule| parse_follows(rule)).collect(),
                    template: tag,
                    tags_from,
                })
            },
            Self::Rm { name } => Command::Rm { name },
            Self::Alias { name, template, rm } => Command::Alias { name, template, rm },
            Self::Freeze { names } => {
                Command::SetFrozen {
                    names,
                    frozen: true,
                }
            },
            Self::Unfreeze { names } => {
                Command::SetFrozen {
                    names,
                    frozen: false,
                }
            },
            Self::Signer { action } => Command::Signer(action),
            Self::Patch { action } => Command::Patch(action),
            Self::Materialize { names } => Command::Materialize { names },
            Self::Dedup => Command::Dedup,
            Self::Undo { list } => Command::Undo { list },
            Self::Redo => Command::Redo,
        };
        Some(command)
    }
}

/// flatten repeated occurrences of a comma-separated option into one list
fn split_list(values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_follows(rule: &str) -> (String, String) {
    match rule.split_once('=') {
        Some((child, parent)) => (child.to_owned(), parent.to_owned()),
        None => (rule.to_owned(), rule.to_owned()),
    }
}
