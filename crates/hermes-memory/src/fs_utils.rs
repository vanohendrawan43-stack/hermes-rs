//! Cross-platform (Windows + POSIX) advisory file locking (`std::fs::File::lock`)
//! and atomic file replacement utilities.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use uuid::Uuid;

use crate::MemoryResult;

/// RAII guard holding an exclusive advisory lock on a `.lock` file.
/// Uses Rust 1.89+ `std::fs::File::lock()` (native Win32 `LockFileEx` on Windows,
/// `flock` on Unix).
pub struct FileLockGuard {
    file: File,
}

impl FileLockGuard {
    /// Acquire an exclusive advisory lock on `lock_path`, creating parent dirs if needed.
    pub fn acquire_exclusive(lock_path: &Path) -> MemoryResult<Self> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        file.lock()?;
        Ok(Self { file })
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Atomically write `bytes` to `target` via a same-directory temp file + replace.
/// Handles Windows where `fs::rename` over an existing file can fail if the file
/// exists on some filesystems by falling back cleanly.
pub fn atomic_write_bytes(target: &Path, bytes: &[u8], prefix: &str) -> MemoryResult<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(".{prefix}{}.tmp", Uuid::new_v4().simple());
    let tmp_path = parent.join(tmp_name);

    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    match fs::rename(&tmp_path, target) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            #[cfg(windows)]
            {
                if target.exists() {
                    let _ = fs::remove_file(target);
                    if fs::rename(&tmp_path, target).is_ok() {
                        return Ok(());
                    }
                }
            }
            let _ = fs::remove_file(&tmp_path);
            Err(first_err.into())
        }
    }
}

/// Atomically write UTF-8 text to `target`.
pub fn atomic_write_text(target: &Path, text: &str, prefix: &str) -> MemoryResult<()> {
    atomic_write_bytes(target, text.as_bytes(), prefix)
}
