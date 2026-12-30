// SPDX-License-Identifier: EUPL-1.2

use misstep::Result;

use crate::{
    cli::Command,
    commands,
    fetch,
    history::{
        HistoryStore,
        Snapshot,
        View as HistoryView,
    },
    project::Project,
    report::{
        DedupReport,
        LookReport,
        TreeReport,
        UpdateReport,
        VerifyReport,
    },
};

pub struct Tack<'a> {
    project: &'a Project,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandStatus {
    Success,
    UserError(String),
}

impl CommandStatus {
    pub const fn is_success(&self) -> bool {
        matches!(self, Self::Success)
    }
}

#[derive(Debug)]
pub struct CommandResultSet {
    pub outcome:           CommandOutcome,
    pub status:            CommandStatus,
    pub captured_external: bool,
    pub history_error:     Option<String>,
    pub stale_resolver:    bool,
}

#[derive(Debug)]
pub enum CommandOutcome {
    Init,
    Update(UpdateReport),
    Look(LookReport),
    Tree(TreeReport),
    Verify(VerifyReport),
    Add,
    Rm,
    Alias,
    SetFrozen,
    Signer,
    Patch,
    Materialize,
    Dedup(DedupReport),
    History(Option<HistoryView>),
    Undo(Option<HistoryView>),
    Redo(Option<HistoryView>),
}

struct Recorded<T> {
    value:             T,
    captured_external: bool,
    history_error:     Option<String>,
}

/// a read-only command touches neither pins.toml nor the lock, so there is
/// nothing to record
const fn unrecorded(value: CommandOutcome) -> Recorded<CommandOutcome> {
    Recorded {
        value,
        captured_external: false,
        history_error: None,
    }
}

impl<'a> Tack<'a> {
    pub const fn new(project: &'a Project) -> Self {
        Self { project }
    }

    pub const fn project(&self) -> &'a Project {
        self.project
    }

    pub fn run(&self, cmd: Command) -> Result<CommandResultSet> {
        fetch::read_git_config_of(self.project.dir());
        let check_resolver = !matches!(cmd, Command::Init { .. });
        let label = cmd.history_label();
        let recorded = self.dispatch(cmd, &label)?;

        let status = status_for(&recorded.value);
        let stale_resolver =
            check_resolver && status.is_success() && commands::stale_resolver(self.project);

        Ok(CommandResultSet {
            outcome: recorded.value,
            status,
            captured_external: recorded.captured_external,
            history_error: recorded.history_error,
            stale_resolver,
        })
    }

    fn dispatch(&self, cmd: Command, label: &str) -> Result<Recorded<CommandOutcome>> {
        match cmd {
            Command::Init {
                force,
                resolver,
                flake,
                convert,
            } => {
                self.recorded_as(label, CommandOutcome::Init, || {
                    commands::init(self.project, commands::InitRequest {
                        force,
                        resolver,
                        flake,
                        convert,
                    })
                })
            },
            Command::Update {
                exclude,
                names,
                accept,
                refresh_patches,
            } => {
                let selection = commands::Selection::new(&names, &exclude);
                self.recorded(label, || {
                    commands::update(self.project, selection, accept, refresh_patches)
                        .map(CommandOutcome::Update)
                })
            },
            Command::Look {
                exclude,
                names,
                verbose,
                ..
            } => {
                let selection = commands::Selection::new(&names, &exclude);
                let report = commands::look(self.project, selection, verbose)?;
                Ok(unrecorded(CommandOutcome::Look(report)))
            },
            Command::Tree { exclude, names } => {
                let report =
                    commands::tree(self.project, commands::Selection::new(&names, &exclude))?;
                Ok(unrecorded(CommandOutcome::Tree(report)))
            },
            Command::Verify { base } => {
                let report = commands::verify(self.project, base.as_deref())?;
                Ok(unrecorded(CommandOutcome::Verify(report)))
            },
            Command::Add(args) => {
                self.recorded_as(label, CommandOutcome::Add, || {
                    commands::add(self.project, &args)
                })
            },
            Command::Rm { name } => {
                self.recorded_as(label, CommandOutcome::Rm, || {
                    commands::rm(self.project, &name)
                })
            },
            Command::Alias { name, template, rm } => {
                self.recorded_as(label, CommandOutcome::Alias, || {
                    commands::alias(self.project, &name, template.as_deref(), rm)
                })
            },
            Command::SetFrozen { names, frozen } => {
                self.recorded_as(label, CommandOutcome::SetFrozen, || {
                    commands::set_frozen(self.project, &names, frozen)
                })
            },
            Command::Signer(action) => {
                self.recorded_as(label, CommandOutcome::Signer, || {
                    commands::signer(self.project, &action)
                })
            },
            Command::Patch(action) => {
                self.recorded_as(label, CommandOutcome::Patch, || {
                    commands::patch(self.project, &action)
                })
            },
            Command::Materialize { names } => {
                self.recorded_as(label, CommandOutcome::Materialize, || {
                    commands::materialize(self.project, &names)
                })
            },
            Command::Dedup => {
                let report = commands::dedup_report(self.project)?;
                Ok(unrecorded(CommandOutcome::Dedup(report)))
            },
            Command::Undo { list } => {
                let outcome = if list {
                    CommandOutcome::History(commands::history(self.project))
                } else {
                    CommandOutcome::Undo(commands::undo_view(self.project)?)
                };
                Ok(unrecorded(outcome))
            },
            Command::Redo => {
                let view = commands::redo_view(self.project)?;
                Ok(unrecorded(CommandOutcome::Redo(view)))
            },
        }
    }

    fn recorded_as(
        &self,
        label: &str,
        outcome: CommandOutcome,
        run: impl FnOnce() -> Result<()>,
    ) -> Result<Recorded<CommandOutcome>> {
        self.recorded(label, || run().map(|()| outcome))
    }

    fn recorded<T>(&self, label: &str, run: impl FnOnce() -> Result<T>) -> Result<Recorded<T>> {
        let _held = HistoryStore::for_project(self.project).exclusive()?;
        let pre = Snapshot::capture(self.project);
        let result = run();
        let post = Snapshot::capture(self.project);
        let recorded = HistoryStore::for_project(self.project).record(label, pre, post);
        let (captured_external, history_error) = match recorded {
            Ok(captured_external) => (captured_external, None),
            Err(err) => (false, Some(format!("{err:#}"))),
        };
        result.map(|value| {
            Recorded {
                value,
                captured_external,
                history_error,
            }
        })
    }
}

fn status_for(outcome: &CommandOutcome) -> CommandStatus {
    match *outcome {
        CommandOutcome::Update(ref report) => update_status(report),
        CommandOutcome::Verify(ref report) => {
            report
                .user_error()
                .map_or(CommandStatus::Success, CommandStatus::UserError)
        },
        CommandOutcome::Init
        | CommandOutcome::Look(_)
        | CommandOutcome::Tree(_)
        | CommandOutcome::Add
        | CommandOutcome::Rm
        | CommandOutcome::Alias
        | CommandOutcome::SetFrozen
        | CommandOutcome::Signer
        | CommandOutcome::Patch
        | CommandOutcome::Materialize
        | CommandOutcome::Dedup(_)
        | CommandOutcome::History(_)
        | CommandOutcome::Undo(_)
        | CommandOutcome::Redo(_) => CommandStatus::Success,
    }
}

fn update_status(report: &UpdateReport) -> CommandStatus {
    report
        .user_error()
        .map_or(CommandStatus::Success, CommandStatus::UserError)
}
