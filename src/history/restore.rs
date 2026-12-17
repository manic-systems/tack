// SPDX-License-Identifier: EUPL-1.2

#[cfg(test)] use std::cell::Cell;
use std::{
    fs::{
        self,
        File,
    },
    io::Write as _,
    path::{
        Path,
        PathBuf,
    },
    process,
    time::{
        SystemTime,
        UNIX_EPOCH,
    },
};

use misstep::Result;

use super::{
    Entry,
    snapshot::restore_files,
};
use crate::project::Project;

/// restore all state files as one transaction
///
/// each file's new content is written and synced beside it, its old content
/// kept by a hard link (a copy where links fail), then the new content is
/// renamed over it, so a file is never missing, even if the run is killed
/// part way; a failure part way puts back every file from its backup
pub(super) fn restore(project: &Project, entry: &Entry) -> Result<()> {
    let specs = [
        (project.pins_path(), entry.toml.as_deref()),
        (project.lock_path(), entry.lock.as_deref()),
        (project.resolver_path(), entry.resolver.as_deref()),
    ];
    let tag = format!(
        "{}.{}",
        process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|dur| dur.as_nanos())
            .unwrap_or_default()
    );
    let mut tx = RestoreTx::new();
    for (path, content) in specs {
        if let Err(err) = tx.stage(&path, content, &tag) {
            tx.cleanup_staged();
            return Err(err);
        }
    }
    if let Err(err) = tx.commit() {
        #[cfg(test)]
        if CRASHED.get() {
            return Err(err);
        }
        tx.rollback();
        return Err(err);
    }
    restore_files(project.dir(), entry.files.as_deref())
}

/// the backups and temp files an interrupted restore leaves beside the state
/// files, `<file>.undo-<pid>.<nanos>.{bak,tmp}`, removed; for a run holding
/// the history lock, so no restore is under way
pub(super) fn sweep_left_over(project: &Project) {
    let names: Vec<_> = [
        project.pins_path(),
        project.lock_path(),
        project.resolver_path(),
    ]
    .iter()
    .filter_map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    })
    .collect();
    let Ok(entries) = fs::read_dir(project.dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().is_ok_and(|kind| !kind.is_dir())
            && names.iter().any(|file| is_left_over(&name, file))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn is_left_over(name: &str, file: &str) -> bool {
    name.strip_prefix(file)
        .and_then(|rest| rest.strip_prefix(".undo-"))
        .and_then(|rest| {
            rest.strip_suffix(".bak")
                .or_else(|| rest.strip_suffix(".tmp"))
        })
        .and_then(|tag| tag.split_once('.'))
        .is_some_and(|(pid, nanos)| is_number(pid) && is_number(nanos))
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
thread_local! {
    /// the step of a commit a test stops at, as a kill would stop it,
    /// leaving the files as they are
    pub static CRASH_AT: Cell<Option<usize>> = const { Cell::new(None) };
    static STEPS: Cell<usize> = const { Cell::new(0) };
    static CRASHED: Cell<bool> = const { Cell::new(false) };
}

/// how many steps the last commit took
#[cfg(test)]
pub fn steps_taken() -> usize {
    STEPS.get()
}

/// each place a commit can be killed, for a test to stop it there
#[cfg_attr(
    not(test),
    expect(
        clippy::unnecessary_wraps,
        clippy::missing_const_for_fn,
        reason = "a test stops a commit here"
    )
)]
fn checkpoint() -> Result<()> {
    #[cfg(test)]
    {
        let at = STEPS.get();
        STEPS.set(at + 1);
        if CRASH_AT.get() == Some(at) {
            CRASHED.set(true);
            misstep::bail!("crashed");
        }
    }
    Ok(())
}

struct RestoreStep {
    path:      PathBuf,
    tmp:       Option<PathBuf>,
    backup:    PathBuf,
    backed_up: bool,
    installed: bool,
}

struct RestoreTx {
    steps: Vec<RestoreStep>,
}

impl RestoreTx {
    const fn new() -> Self {
        Self { steps: Vec::new() }
    }

    fn stage(&mut self, path: &Path, content: Option<&str>, tag: &str) -> Result<()> {
        let tmp = if let Some(text) = content {
            let tmp = temp_path(path, tag, "tmp");
            if let Err(err) = write_synced(&tmp, text) {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
            Some(tmp)
        } else {
            None
        };
        self.steps.push(RestoreStep {
            path: path.to_owned(),
            tmp,
            backup: temp_path(path, tag, "bak"),
            backed_up: false,
            installed: false,
        });
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        #[cfg(test)]
        {
            STEPS.set(0);
            CRASHED.set(false);
        }
        for step in &mut self.steps {
            if step.path.exists() {
                if step.backup.exists() {
                    fs::remove_file(&step.backup)?;
                }
                // a link keeps the old content without moving the file away,
                // and a filesystem without links gets a copy
                if fs::hard_link(&step.path, &step.backup).is_err() {
                    fs::copy(&step.path, &step.backup)?;
                }
                step.backed_up = true;
                checkpoint()?;
            }
        }
        for step in &mut self.steps {
            if let Some(tmp) = step.tmp.take() {
                fs::rename(tmp, &step.path)?;
                step.installed = true;
                checkpoint()?;
            } else if step.backed_up {
                fs::remove_file(&step.path)?;
                step.installed = true;
                checkpoint()?;
            }
        }
        if let Some(dir) = self.steps.first().and_then(|step| step.path.parent()) {
            sync_dir(dir)?;
        }
        for step in &mut self.steps {
            if step.backed_up {
                let _ = fs::remove_file(&step.backup);
                step.backed_up = false;
            }
        }
        Ok(())
    }

    /// undo a partial commit
    fn rollback(&mut self) {
        for step in self.steps.iter_mut().rev() {
            if step.backed_up {
                if step.installed || !step.path.exists() {
                    let _ = fs::rename(&step.backup, &step.path);
                } else {
                    let _ = fs::remove_file(&step.backup);
                }
            } else if step.installed {
                let _ = fs::remove_file(&step.path);
            }
            if let Some(tmp) = step.tmp.take() {
                let _ = fs::remove_file(tmp);
            }
        }
    }

    fn cleanup_staged(&mut self) {
        for step in &mut self.steps {
            if let Some(tmp) = step.tmp.take()
                && tmp.exists()
            {
                let _ = fs::remove_file(tmp);
            }
        }
    }
}

fn temp_path(path: &Path, tag: &str, kind: &str) -> PathBuf {
    let mut tmp_str = path.as_os_str().to_owned();
    tmp_str.push(format!(".undo-{tag}.{kind}"));
    PathBuf::from(tmp_str)
}

fn write_synced(path: &Path, text: &str) -> Result<()> {
    let mut file = File::create(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}
