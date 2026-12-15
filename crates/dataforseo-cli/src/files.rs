//! Files only their owner can read or change, and replacing one in a single step.
//!
//! The config file holds the API password and the run ledger holds inputs, which can be
//! private, so on Unix both are written with mode 0600 in directories with mode 0700. A
//! file is never written in place: its new version goes to a staging file beside it, is
//! synced to disk, and then replaces it, so a process killed halfway through a write leaves
//! the previous version whole.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// The end of the name of a staging file.
const STAGING_SUFFIX: &str = ".tmp";

/// Creates a directory and its parents. On Unix a directory it creates is open to its
/// owner only.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Options that open a file which, on Unix, only its owner can read or change, when they
/// create it.
pub fn private_options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Replaces the file at `path` with `bytes` in one step: they go to a new file beside it,
/// named `.<file name>.<process>.<write>.tmp` and synced to disk, which then takes its
/// place. A write cut off halfway leaves the previous version whole, and the staging file
/// is removed when the write fails. On Unix only the owner can read or change the file.
pub fn replace_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    /// Writes made by this process, so that each has a staging file of its own.
    static WRITES_MADE: AtomicU64 = AtomicU64::new(0);

    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let write = WRITES_MADE.fetch_add(1, Ordering::Relaxed);
    let staging = path.with_file_name(format!(
        ".{name}.{}.{write}{STAGING_SUFFIX}",
        std::process::id()
    ));
    let written = write_private(&staging, bytes).and_then(|()| fs::rename(&staging, path));
    if written.is_err() {
        let _ = fs::remove_file(&staging);
    }
    written
}

/// Whether a file name is that of a staging file [`replace_private`] makes, which a write
/// cut off halfway can leave behind.
pub fn is_staging(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(STAGING_SUFFIX)
}

/// Writes a new file that, on Unix, only its owner can read or change.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = private_options();
    options.write(true).create(true).truncate(true);
    let mut file = options.open(path)?;
    // A file left from an earlier attempt keeps its old mode: set it again.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}
