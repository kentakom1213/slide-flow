//! Lifetime and recovery of build resources.
//!
//! Marp resolves relative links against the input document. Keep temporary
//! inputs adjacent to their existing reference base until the dependency
//! resolver can safely relocate them to an isolated workspace.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::Context;
use tokio::runtime::Runtime;
use uuid::Uuid;

use crate::project::Project;

/// Shared by all commands consuming a generated Markdown file.
#[derive(Debug)]
pub struct TempInput {
    path: PathBuf,
}

impl TempInput {
    pub fn create(dir: &Path, contents: &[u8]) -> anyhow::Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(format!(".slide-flow-build-{}.md", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let input = Self { path };
        let result = file.write_all(contents);
        drop(file);
        result?;
        Ok(input)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempInput {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_file(&self.path) {
            if e.kind() != io::ErrorKind::NotFound {
                log::warn!(
                    "failed to remove temporary input {}: {e}",
                    self.path.display()
                );
            }
        }
    }
}

/// Hold the lock from before command preparation until all tasks have exited.
/// The lock file is intentionally never removed: removing it could allow two
/// processes to lock different inodes for the same project.
pub struct BuildSession {
    pub(super) runtime: Runtime,
    pub(super) interrupt: Interrupt,
    _lock: BuildLock,
}

// Explicitly unlock even if another process temporarily inherited the open
// file description. Closing our descriptor alone would not release flock
// until all duplicates are closed. The guard also covers constructor errors.
struct BuildLock(File);

impl Drop for BuildLock {
    fn drop(&mut self) {
        if let Err(e) = File::unlock(&self.0) {
            log::warn!("failed to release project build lock: {e}");
        }
    }
}

impl BuildSession {
    /// Do not publish a snapshot when a signal arrived during synchronous
    /// staging or validation. Prefer the signal if it is already ready.
    pub fn check_interrupted(&mut self) -> anyhow::Result<()> {
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                _ = self.interrupt.wait() => anyhow::bail!("build interrupted"),
                _ = std::future::ready(()) => Ok(()),
            }
        })
    }

    pub fn new(project: &Project) -> anyhow::Result<Self> {
        let state = project.root_dir.join(".slide-flow");
        fs::create_dir_all(&state)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(state.join("build.lock"))?;
        lock.try_lock()
            .with_context(|| "cannot acquire project build lock (another build may be running)")?;
        let lock = BuildLock(lock);

        let runtime = Runtime::new()?;
        let interrupt = {
            let _enter = runtime.enter();
            Interrupt::new()?
        };
        // Only recover after acquiring the lock, so we never remove an input
        // being used by another cooperating CLI build.
        recover_inputs(&project.root_dir.join("src"))?;
        recover_inputs(&project.root_dir.join(&project.conf.output_dir))?;
        Ok(Self {
            runtime,
            interrupt,
            _lock: lock,
        })
    }
}

/// Register signal listeners before synchronous command preparation.
pub(super) struct Interrupt {
    #[cfg(unix)]
    int: tokio::signal::unix::Signal,
    #[cfg(unix)]
    term: tokio::signal::unix::Signal,
    #[cfg(windows)]
    ctrl_c: tokio::signal::windows::CtrlC,
}

impl Interrupt {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self {
            #[cfg(unix)]
            int: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
            #[cfg(unix)]
            term: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
            #[cfg(windows)]
            ctrl_c: tokio::signal::windows::ctrl_c()?,
        })
    }

    pub(super) async fn wait(&mut self) {
        #[cfg(unix)]
        tokio::select! {
            _ = self.int.recv() => {}
            _ = self.term.recv() => {}
        }
        #[cfg(windows)]
        {
            self.ctrl_c.recv().await;
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

fn is_generated_input(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".slide-flow-build-"))
        .and_then(|name| name.strip_suffix(".md"))
        .and_then(|id| Uuid::parse_str(id).ok())
        .is_some()
}

/// Remove only reserved, UUID-named temporary files left by previous builds.
/// Do not follow symlinks or remove directories.
fn recover_inputs(root: &Path) -> anyhow::Result<()> {
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if !metadata.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            recover_inputs(&path)?;
        } else if kind.is_file() && is_generated_input(&path) {
            fs::remove_file(&path)
                .with_context(|| format!("failed to recover temporary input {}", path.display()))?;
            log::info!("removed stale temporary input: {}", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_removes_only_reserved_inputs() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("nested");
        fs::create_dir(&nested).unwrap();
        let stale = nested.join(format!(".slide-flow-build-{}.md", Uuid::new_v4()));
        let ordinary = nested.join(".slide-flow-build-not-a-uuid.md");
        let source = nested.join("slide.md");
        for path in [&stale, &ordinary, &source] {
            fs::write(path, "content").unwrap();
        }
        recover_inputs(root.path()).unwrap();
        assert!(!stale.exists());
        assert!(ordinary.exists());
        assert!(source.exists());
    }

    #[test]
    fn lock_prevents_concurrent_recovery() {
        let root = tempfile::tempdir().unwrap();
        crate::subcommand::init::init(root.path()).unwrap();
        let project = Project::get(root.path().to_path_buf()).unwrap();
        let first = BuildSession::new(&project).unwrap();
        let input = TempInput::create(&root.path().join("src"), b"# title").unwrap();
        let error = BuildSession::new(&project)
            .err()
            .expect("concurrent build must fail");
        assert!(error
            .to_string()
            .contains("cannot acquire project build lock"));
        assert!(input.path().exists());
        drop(input);
        drop(first);
        let _second =
            BuildSession::new(&project).expect("lock must be released after dropping session");
    }

    #[cfg(unix)]
    #[test]
    fn lock_is_released_even_with_duplicate_descriptor() {
        let root = tempfile::tempdir().unwrap();
        crate::subcommand::init::init(root.path()).unwrap();
        let project = Project::get(root.path().to_path_buf()).unwrap();
        let first = BuildSession::new(&project).unwrap();

        // Simulate an inherited descriptor without spawning a child or
        // depending on the timing of concurrent tests.
        let inherited = first._lock.0.try_clone().unwrap();
        drop(first);
        let _second = BuildSession::new(&project)
            .expect("explicit unlock must release the lock despite a duplicate descriptor");
        drop(inherited);
    }

    #[cfg(unix)]
    #[test]
    fn recovery_does_not_follow_symlinked_directories() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let stale = external
            .path()
            .join(format!(".slide-flow-build-{}.md", Uuid::new_v4()));
        fs::write(&stale, "content").unwrap();
        std::os::unix::fs::symlink(external.path(), root.path().join("link")).unwrap();
        recover_inputs(root.path()).unwrap();
        assert!(stale.exists());
    }
}
