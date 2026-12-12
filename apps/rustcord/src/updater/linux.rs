//! Per-user install location and atomic replacement for the Linux raw binary.

use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

// Keep these in sync with packaging/linux/install.sh.
const EXE: &str = "rustcord";
const MARKER: &str = ".rustcord-managed";
const PREVIOUS: &str = ".rustcord-previous";

pub(super) struct Managed {
    bin: PathBuf,
    dir: File,
    running: (u64, u64),
    uid: u32,
}

fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

impl Managed {
    pub(super) fn running() -> Option<Self> {
        let override_bin = std::env::var_os("XDG_BIN_HOME").map(PathBuf::from);
        let bin = match override_bin.filter(|p| p.is_absolute()) {
            Some(path) => path,
            None => PathBuf::from(std::env::var_os("HOME")?).join(".local/bin"),
        };
        let path = std::env::current_exe().ok()?;
        // Unlike stat(current_exe), stat of /proc/self/exe can't accidentally
        // identify a new binary installed while this process was starting.
        let running = fs::metadata("/proc/self/exe").ok()?;
        Self::at(&bin, &path, &running)
    }

    fn at(bin: &Path, path: &Path, running: &Metadata) -> Option<Self> {
        if !bin.is_absolute() {
            return None;
        }
        let bin = bin.canonicalize().ok()?;
        if path != bin.join(EXE) {
            return None;
        }
        // SAFETY: geteuid takes no arguments and returns a scalar.
        let uid = unsafe { libc::geteuid() };
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&bin)
            .ok()?;
        let install = Self {
            bin,
            dir,
            running: identity(running),
            uid,
        };
        install.valid().then_some(install)
    }

    pub(super) fn exe(&self) -> PathBuf {
        self.bin.join(EXE)
    }

    /// Anchor staging and replacement to the directory we validated at
    /// startup, even if a component of its normal pathname is moved.
    pub(super) fn dir(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd()))
    }

    fn valid(&self) -> bool {
        let owned = |m: &Metadata| m.uid() == self.uid && m.mode() & 0o022 == 0;
        let Ok(dir) = self.dir.metadata() else {
            return false;
        };
        let Ok(named) = fs::symlink_metadata(&self.bin) else {
            return false;
        };
        if !owned(&dir) || !named.is_dir() || identity(&dir) != identity(&named) {
            return false;
        }
        let bin = self.dir();
        let Ok(marker) = fs::symlink_metadata(bin.join(MARKER)) else {
            return false;
        };
        let Ok(exe) = fs::symlink_metadata(bin.join(EXE)) else {
            return false;
        };
        marker.is_file()
            && owned(&marker)
            && marker.len() == 0
            && exe.is_file()
            && owned(&exe)
            && exe.mode() & 0o7111 == 0o111
            && identity(&exe) == self.running
    }

    pub(super) fn replace(&self, staged: &Path) -> Result<(), String> {
        // Serialize cooperating RustCord processes. Once the first has
        // committed, its old inode no longer matches another process's
        // managed target, so that process cannot overwrite the new build.
        self.dir
            .try_lock()
            .map_err(|e| format!("Couldn't lock the RustCord install directory ({e})"))?;
        let result = self.replace_locked(staged);
        if let Err(e) = self.dir.unlock() {
            log::warn!("updater: couldn't unlock the install directory: {e}");
        }
        result
    }

    fn replace_locked(&self, staged: &Path) -> Result<(), String> {
        if !self.valid() {
            return Err(
                "The managed RustCord installation changed. Restart RustCord or rerun install.sh"
                    .into(),
            );
        }
        let bin = self.dir();
        let current = bin.join(EXE);
        let backup = staged.with_file_name(PREVIOUS);
        let save_error = |e| format!("Couldn't save the previous RustCord executable ({e})");
        fs::hard_link(&current, &backup).map_err(save_error)?;
        fs::rename(&backup, bin.join(PREVIOUS)).map_err(save_error)?;
        // Flush the recovery link before changing the launch path. Nothing
        // fallible has removed or modified the running executable at this point.
        self.dir.sync_all().map_err(save_error)?;
        fs::rename(staged, &current)
            .map_err(|e| format!("Couldn't replace the RustCord executable ({e})"))?;
        // The rename is the commit point. If syncing fails the new binary is
        // already installed, so don't report a pre-commit failure or retry.
        if let Err(e) = self.dir.sync_all() {
            log::warn!(
                "updater: the replacement is visible, but couldn't sync the install directory: {e}"
            );
        }
        Ok(())
    }
}

pub(super) fn prepare(path: &Path) -> Result<(), String> {
    let save_error = |e| format!("Couldn't prepare the Linux executable ({e})");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(save_error)?;
    // Reject archives, text, and other architectures even if published with
    // correct hashes. This is a sanity check, not a probe that runs the asset.
    let mut header = [0; 64];
    file.read_exact(&mut header).map_err(save_error)?;
    if &header[..7] != b"\x7fELF\x02\x01\x01" || !matches!(&header[16..20], [2 | 3, 0, 62, 0]) {
        return Err("The update is not a Linux x86-64 executable".into());
    }
    file.set_permissions(Permissions::from_mode(0o755))
        .map_err(save_error)?;
    file.sync_all().map_err(save_error)
}

fn automatic_opt_out() -> Option<PathBuf> {
    let dirs = directories::ProjectDirs::from("dev", "RustCord", "RustCord")?;
    Some(dirs.config_dir().join("no-auto-update"))
}

pub(super) fn enabled() -> bool {
    automatic_opt_out().is_some_and(
        |path| matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound),
    )
}

pub(super) fn set_enabled(on: bool) {
    let Some(path) = automatic_opt_out() else {
        return;
    };
    let result = if on {
        fs::remove_file(path)
    } else {
        fs::create_dir_all(path.parent().unwrap()).and_then(|_| File::create_new(path).map(drop))
    };
    if let Err(e) = result {
        if !matches!(
            (on, e.kind()),
            (true, io::ErrorKind::NotFound) | (false, io::ErrorKind::AlreadyExists)
        ) {
            log::warn!("updater: couldn't save the automatic check setting: {e}");
        }
    }
}
