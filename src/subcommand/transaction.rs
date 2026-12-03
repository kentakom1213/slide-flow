//! Recoverable publication of a dedicated generated output tree.
//!
//! The stage and backup are siblings of the live output so renames stay on
//! the same filesystem and relative links retain their directory depth.
//! Callers must hold the project build lock for the entire transaction.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    project::Project,
    publish::{validate_output_dir, validate_output_location},
};

#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    output_dir: String,
    id: String,
}

struct Locations {
    live: PathBuf,
    stage: PathBuf,
    backup: PathBuf,
}

impl Journal {
    fn locations(&self, root: &Path) -> anyhow::Result<Locations> {
        let id = Uuid::parse_str(&self.id).context("invalid publication transaction id")?;
        let live = validate_output_location(root, &self.output_dir)?;
        let parent = live.parent().context("output directory has no parent")?;
        let stage = parent.join(format!(".slide-flow-stage-{id}"));
        let backup = parent.join(format!(".slide-flow-backup-{id}"));
        Ok(Locations {
            live,
            stage,
            backup,
        })
    }
}

pub struct OutputTransaction {
    journal_path: PathBuf,
    paths: Locations,
    finished: bool,
}

impl OutputTransaction {
    pub fn recover(project: &Project) -> anyhow::Result<()> {
        let journal_path = journal_path(project);
        let contents = match fs::read_to_string(&journal_path) {
            Ok(contents) => contents,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let journal: Journal =
            toml::from_str(&contents).context("invalid publication transaction journal")?;
        let paths = journal.locations(&project.root_dir)?;
        recover_paths(&journal_path, &paths)?;
        log::info!("recovered interrupted publication transaction");
        Ok(())
    }

    /// Begin with either an empty tree (full build) or an independent copy
    /// of the prior snapshot (partial build). Never hard-link mutable files.
    pub fn begin(project: &Project, preserve_previous: bool) -> anyhow::Result<Self> {
        validate_output_dir(project)?;
        let journal_path = journal_path(project);
        if journal_path.exists() {
            bail!("unfinished publication transaction; recover it before building");
        }
        let journal = Journal {
            output_dir: project.conf.output_dir.clone(),
            id: Uuid::new_v4().to_string(),
        };
        let paths = journal.locations(&project.root_dir)?;
        fs::create_dir_all(paths.live.parent().context("missing output parent")?)?;
        fs::create_dir_all(journal_path.parent().context("missing journal parent")?)?;
        if real_directory_exists(&paths.stage)? || real_directory_exists(&paths.backup)? {
            bail!("publication transaction directory already exists");
        }
        // Install the journal before any stage or backup is created.
        let temporary = journal_path.with_extension(format!("{}.tmp", journal.id));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(toml::to_string(&journal)?.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &journal_path)?;
        let transaction = Self {
            journal_path,
            paths,
            finished: false,
        };
        fs::create_dir(&transaction.paths.stage)?;
        if preserve_previous && real_directory_exists(&transaction.paths.live)? {
            copy_tree(&transaction.paths.live, &transaction.paths.stage)?;
        }
        Ok(transaction)
    }

    pub fn staged_project(&self, project: &Project) -> anyhow::Result<Project> {
        let mut conf = project.conf.clone();
        conf.output_dir = self
            .paths
            .stage
            .strip_prefix(&project.root_dir)?
            .to_str()
            .context("staging path must be UTF-8")?
            .to_string();
        Ok(Project {
            root_dir: project.root_dir.clone(),
            conf,
            slides: project.slides.clone(),
        })
    }

    /// The two renames are recoverable, but not an atomic exchange as a pair.
    /// If the second rename fails, Drop restores the old tree from backup.
    pub fn commit(mut self) -> anyhow::Result<()> {
        if real_directory_exists(&self.paths.live)? {
            fs::rename(&self.paths.live, &self.paths.backup)
                .context("cannot move previous output to backup")?;
        }
        fs::rename(&self.paths.stage, &self.paths.live).context("cannot install staged output")?;
        self.finished = true;
        // The new snapshot is installed. If cleanup fails, retain the
        // journal so the next cooperating operation can finish cleanup.
        if let Err(e) = recover_paths(&self.journal_path, &self.paths) {
            log::warn!("new output installed, but transaction cleanup failed: {e:#}");
        }
        Ok(())
    }
}

impl Drop for OutputTransaction {
    fn drop(&mut self) {
        if !self.finished {
            if let Err(e) = recover_paths(&self.journal_path, &self.paths) {
                log::error!("publication recovery required: {e:#}");
            }
        }
    }
}

fn journal_path(project: &Project) -> PathBuf {
    project.root_dir.join(".slide-flow/publication.toml")
}

fn real_directory_exists(path: &Path) -> anyhow::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => bail!("expected a real directory: {}", path.display()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn recover_paths(journal: &Path, paths: &Locations) -> anyhow::Result<()> {
    let live = real_directory_exists(&paths.live)?;
    let backup = real_directory_exists(&paths.backup)?;
    let stage = real_directory_exists(&paths.stage)?;

    if backup {
        if live {
            // The stage was already installed; finish removing the old tree.
            if stage {
                bail!("ambiguous publication recovery: live, stage and backup all exist");
            }
            fs::remove_dir_all(&paths.backup)?;
        } else {
            // Interrupted between renames, or installation failed.
            fs::rename(&paths.backup, &paths.live)?;
        }
    }
    if stage {
        fs::remove_dir_all(&paths.stage)?;
    }
    fs::remove_file(journal)?;
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> anyhow::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            fs::create_dir(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        } else {
            bail!(
                "cannot copy special file into staging: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(root: &Path) -> Project {
        crate::subcommand::init::init(root).unwrap();
        Project::get(root.to_path_buf()).unwrap()
    }

    #[test]
    fn failed_build_preserves_live_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        let live = root.path().join("output");
        fs::create_dir(&live).unwrap();
        fs::write(live.join("slide.pdf"), "old").unwrap();
        let transaction = OutputTransaction::begin(&project, true).unwrap();
        fs::write(transaction.paths.stage.join("slide.pdf"), "new").unwrap();
        assert_eq!(fs::read_to_string(live.join("slide.pdf")).unwrap(), "old");
        drop(transaction);
        assert_eq!(fs::read_to_string(live.join("slide.pdf")).unwrap(), "old");
        assert!(!journal_path(&project).exists());
    }

    #[test]
    fn full_build_replaces_old_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        let live = root.path().join("output");
        fs::create_dir(&live).unwrap();
        fs::write(live.join("stale.pdf"), "old").unwrap();
        let transaction = OutputTransaction::begin(&project, false).unwrap();
        fs::write(transaction.paths.stage.join("new.pdf"), "new").unwrap();
        transaction.commit().unwrap();
        assert!(!live.join("stale.pdf").exists());
        assert_eq!(fs::read_to_string(live.join("new.pdf")).unwrap(), "new");
        assert!(!journal_path(&project).exists());
    }

    #[test]
    fn recovery_restores_backup_when_install_was_interrupted() {
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        let live = root.path().join("output");
        fs::create_dir(&live).unwrap();
        fs::write(live.join("old.pdf"), "old").unwrap();
        let transaction = OutputTransaction::begin(&project, false).unwrap();
        fs::write(transaction.paths.stage.join("new.pdf"), "new").unwrap();
        fs::rename(&transaction.paths.live, &transaction.paths.backup).unwrap();
        // Simulate process death without running the transaction destructor.
        std::mem::forget(transaction);
        OutputTransaction::recover(&project).unwrap();
        assert!(live.join("old.pdf").is_file());
        assert!(!live.join("new.pdf").exists());
        assert!(!journal_path(&project).exists());
    }

    #[test]
    fn recovery_keeps_new_output_after_install() {
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        let live = root.path().join("output");
        fs::create_dir(&live).unwrap();
        fs::write(live.join("old.pdf"), "old").unwrap();
        let transaction = OutputTransaction::begin(&project, false).unwrap();
        fs::write(transaction.paths.stage.join("new.pdf"), "new").unwrap();
        fs::rename(&transaction.paths.live, &transaction.paths.backup).unwrap();
        fs::rename(&transaction.paths.stage, &transaction.paths.live).unwrap();
        std::mem::forget(transaction);
        OutputTransaction::recover(&project).unwrap();
        assert!(live.join("new.pdf").is_file());
        assert!(!live.join("old.pdf").exists());
        assert!(!journal_path(&project).exists());
    }
}
