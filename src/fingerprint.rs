//! Content fingerprints for incremental builds and image optimization.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    process::Command,
};

use anyhow::{bail, Context};
use blake3::Hasher;

/// Length-prefix all fields to avoid ambiguous concatenation.
pub fn field(hash: &mut Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

pub fn file_digest(path: &Path) -> anyhow::Result<String> {
    let mut file = File::open(path).with_context(|| format!("cannot hash {}", path.display()))?;
    let mut hash = Hasher::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finalize().to_hex().to_string())
}

/// Hash a file or a sorted directory tree, including names and entry types.
/// Missing paths have a distinct digest; symlinks inside trees are rejected
/// rather than silently omitting their dependencies.
pub fn tree_digest(path: &Path) -> anyhow::Result<String> {
    let mut hash = Hasher::new();
    hash_tree(&mut hash, path)?;
    Ok(hash.finalize().to_hex().to_string())
}

fn hash_tree(hash: &mut Hasher, path: &Path) -> anyhow::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            field(hash, b"missing");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    if metadata.is_file() {
        field(hash, b"file");
        field(hash, file_digest(path)?.as_bytes());
    } else if metadata.is_dir() {
        field(hash, b"directory");
        let mut entries = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        field(hash, &(entries.len() as u64).to_le_bytes());
        for entry in entries {
            let name = entry.file_name();
            field(hash, name.as_encoded_bytes());
            hash_tree(hash, &entry.path())?;
        }
    } else {
        bail!(
            "cannot fingerprint special file or symlink: {}",
            path.display()
        );
    }
    Ok(())
}

/// Fingerprint the executable itself and its version output. Missing tools
/// (including optional optimizers) are distinguishable from installed tools.
pub fn tool_identity(root: &Path, program: &str) -> anyhow::Result<String> {
    let mut hash = Hasher::new();
    field(&mut hash, program.as_bytes());
    let requested = Path::new(program);
    let executable = if requested.is_absolute() || requested.components().count() > 1 {
        Some(root.join(requested))
    } else {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|path| root.join(path).join(program))
                .find(|path| path.is_file())
        })
    };
    if let Some(path) = executable.filter(|path| path.is_file()) {
        let canonical = path.canonicalize()?;
        field(&mut hash, canonical.as_os_str().as_encoded_bytes());
        field(&mut hash, file_digest(&canonical)?.as_bytes());
    }
    match Command::new(program)
        .current_dir(root)
        .arg("--version")
        .output()
    {
        Ok(output) => {
            field(&mut hash, output.status.to_string().as_bytes());
            // Stderr can contain transient browser/sandbox diagnostics
            // with process IDs or timestamps, not tool version information.
            if output.status.success() {
                field(&mut hash, &output.stdout);
            }
        }
        Err(e) => field(&mut hash, format!("unavailable: {:?}", e.kind()).as_bytes()),
    }
    Ok(hash.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_digest_tracks_contents_and_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, "one").unwrap();
        let first = tree_digest(dir.path()).unwrap();
        fs::write(&path, "two").unwrap();
        let second = tree_digest(dir.path()).unwrap();
        assert_ne!(first, second);
        fs::rename(path, dir.path().join("b")).unwrap();
        assert_ne!(second, tree_digest(dir.path()).unwrap());
    }
}
