//! The executable commit step for a managed install. All required staging
//! must finish before calling this; no fallible setup work follows success.
use std::{io, path::Path};

pub(super) fn commit_app(
    incoming: &Path,
    live: &Path,
    backup: &Path,
    replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
    move_new: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), String> {
    if replace(incoming, live).is_ok() {
        return Ok(());
    }
    move_new(live, backup).map_err(|e| format!("Couldn't move the installed RustCord aside: {e}"))?;
    if let Err(install) = move_new(incoming, live) {
        return match move_new(backup, live) {
            Ok(()) => Err(format!("Couldn't install the new RustCord: {install}")),
            Err(restore) => Err(format!("Couldn't install the new RustCord ({install}) or restore it ({restore}). The previous executable is at {}.", backup.display())),
        };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, sync::atomic::{AtomicU32, Ordering}};

    struct Install(PathBuf);
    impl Install {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("rustcord-setup-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Install {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn move_new(src: &Path, dst: &Path) -> io::Result<()> {
        if dst.exists() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(src, dst)
    }

    #[test]
    fn final_rename_failure_restores_the_executable_moved_by_this_attempt() {
        let install = Install::new();
        let [live, incoming, backup] = ["rustcord.exe", "incoming.exe", "rustcord.old"].map(|p| install.0.join(p));
        fs::write(&live, b"prior executable").unwrap();
        fs::write(&incoming, b"new executable").unwrap();
        let locked = |_: &Path, _: &Path| Err(io::ErrorKind::PermissionDenied.into());
        let result = commit_app(&incoming, &live, &backup, locked, |src, dst| {
            if src == incoming {
                return Err(io::Error::other("injected final rename failure"));
            }
            move_new(src, dst)
        });
        assert!(result.unwrap_err().contains("injected final rename failure"));
        assert_eq!(fs::read(&live).unwrap(), b"prior executable");
        assert!(!backup.exists());
        assert_eq!(fs::read(&incoming).unwrap(), b"new executable");
    }

    #[test]
    fn a_preexisting_backup_is_not_overwritten_or_restored() {
        let install = Install::new();
        let [live, incoming, backup] = ["rustcord.exe", "incoming.exe", "rustcord.old"].map(|p| install.0.join(p));
        fs::write(&live, b"prior executable").unwrap();
        fs::write(&incoming, b"new executable").unwrap();
        fs::write(&backup, b"unrelated old file").unwrap();
        let locked = |_: &Path, _: &Path| Err(io::ErrorKind::PermissionDenied.into());
        assert!(commit_app(&incoming, &live, &backup, locked, move_new).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"prior executable");
        assert_eq!(fs::read(&backup).unwrap(), b"unrelated old file");
    }

    #[test]
    fn fallback_success_keeps_the_prior_executable_for_the_running_process() {
        let install = Install::new();
        let [live, incoming, backup] = ["rustcord.exe", "incoming.exe", "rustcord.old"].map(|p| install.0.join(p));
        fs::write(&live, b"prior executable").unwrap();
        fs::write(&incoming, b"new executable").unwrap();
        let locked = |_: &Path, _: &Path| Err(io::ErrorKind::PermissionDenied.into());
        assert!(commit_app(&incoming, &live, &backup, locked, move_new).is_ok());
        assert_eq!(fs::read(&live).unwrap(), b"new executable");
        assert_eq!(fs::read(&backup).unwrap(), b"prior executable");
    }

    #[test]
    fn recovery_failure_retains_the_prior_bytes_and_reports_the_path() {
        let install = Install::new();
        let [live, incoming, backup] = ["rustcord.exe", "incoming.exe", "rustcord.old"].map(|p| install.0.join(p));
        fs::write(&live, b"prior executable").unwrap();
        fs::write(&incoming, b"new executable").unwrap();
        let locked = |_: &Path, _: &Path| Err(io::ErrorKind::PermissionDenied.into());
        let error = commit_app(&incoming, &live, &backup, locked, |src, dst| {
            if dst == live {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            move_new(src, dst)
        }).unwrap_err();
        assert!(error.contains(&backup.display().to_string()));
        assert!(!live.exists());
        assert_eq!(fs::read(&backup).unwrap(), b"prior executable");
    }
}
