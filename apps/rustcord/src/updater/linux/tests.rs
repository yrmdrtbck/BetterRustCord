use super::*;
use std::os::unix::fs::symlink;
use std::process::{Child, Command};

#[test]
fn updater_start_requires_both_the_installer_marker_and_a_build_sha() {
    const PHASE: &str = "RUSTCORD_UPDATER_TEST_PHASE";
    if let Some(phase) = std::env::var_os(PHASE) {
        let ctx = eframe::egui::Context::default();
        let updater = super::super::Updater::start(&ctx);
        if phase == "marked" && option_env!("BETTERRUSTCORD_BUILD_SHA").is_some() {
            let mut updater = updater.expect("stamped binary installed with install.sh");
            assert!(updater.commit_channel());
            assert!(updater.enabled());
            assert_eq!(updater.exe(), std::env::current_exe().unwrap());
            updater.set_enabled(false);
            let next_run = super::super::Updater::start(&ctx).unwrap();
            assert!(!next_run.enabled());
        } else {
            assert!(
                updater.is_none(),
                "unmanaged or unstamped binary started an updater"
            );
        }
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::set_permissions(&bin, Permissions::from_mode(0o755)).unwrap();
    let exe = bin.join(EXE);
    fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    fs::set_permissions(&exe, Permissions::from_mode(0o755)).unwrap();
    let run = |phase| {
        let output = Command::new(&exe)
            .args(["--exact", "updater::linux::tests::updater_start_requires_both_the_installer_marker_and_a_build_sha"])
            .env(PHASE, phase).env("HOME", &home).env_remove("XDG_BIN_HOME")
            .env("XDG_CONFIG_HOME", home.join(".config")).output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    };
    run("unmarked");
    fs::write(bin.join(MARKER), []).unwrap();
    run("marked");
}

fn install() -> (tempfile::TempDir, PathBuf, Metadata) {
    let bin = tempfile::tempdir().unwrap();
    let exe = bin.path().join(EXE);
    fs::copy("/bin/sleep", &exe).unwrap();
    fs::set_permissions(&exe, Permissions::from_mode(0o755)).unwrap();
    let running = fs::metadata(&exe).unwrap();
    (bin, exe, running)
}

#[test]
fn only_the_marked_installed_executable_is_managed() {
    let (bin, exe, running) = install();
    let marker = bin.path().join(MARKER);
    let managed = || Managed::at(bin.path(), &exe, &running);
    assert!(managed().is_none());
    fs::write(&marker, []).unwrap();
    assert_eq!(managed().unwrap().exe(), exe);
    assert!(Managed::at(bin.path(), Path::new("/bin/sleep"), &running).is_none());
    assert!(Managed::at(bin.path(), &exe, &fs::metadata("/bin/sleep").unwrap()).is_none());

    fs::remove_file(&marker).unwrap();
    symlink("/dev/null", &marker).unwrap();
    assert!(managed().is_none());
    fs::remove_file(&marker).unwrap();
    fs::write(&marker, []).unwrap();

    let elsewhere = exe.with_extension("elsewhere");
    fs::rename(&exe, &elsewhere).unwrap();
    symlink(&elsewhere, &exe).unwrap();
    assert!(managed().is_none());
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn replacement_keeps_the_running_process_and_saves_the_previous_inode() {
    let (bin, exe, running) = install();
    fs::write(bin.path().join(MARKER), []).unwrap();
    let managed = Managed::at(bin.path(), &exe, &running).unwrap();
    let stale = Managed::at(bin.path(), &exe, &running).unwrap();
    let mut old = Running(Command::new(&exe).arg("60").spawn().unwrap());
    let scratch = tempfile::tempdir_in(managed.dir()).unwrap();
    let staged = scratch.path().join("staged");

    use sha2::{Digest, Sha256};
    let bytes = fs::read("/bin/true").unwrap();
    let mut out = File::create_new(&staged).unwrap();
    let mut download = super::super::InstallerDownload::new(bytes.len() as u64);
    download.write(&mut out, &bytes).unwrap();
    drop(out);
    download
        .verify(&format!("{:x}", Sha256::digest(&bytes)))
        .unwrap();
    prepare(&staged).unwrap();

    managed.dir.try_lock().unwrap();
    assert!(stale.replace(&staged).unwrap_err().contains("lock"));
    managed.dir.unlock().unwrap();
    managed.replace(&staged).unwrap();
    assert!(!staged.exists());
    assert!(old.0.try_wait().unwrap().is_none());
    assert_eq!(fs::read(&exe).unwrap(), bytes);
    assert!(Command::new(&exe).status().unwrap().success());
    assert_eq!(fs::metadata(&exe).unwrap().mode() & 0o7777, 0o755);
    assert_eq!(
        identity(&fs::metadata(bin.path().join(PREVIOUS)).unwrap()),
        identity(&running)
    );
    assert!(stale.replace(&staged).unwrap_err().contains("changed"));
    assert_eq!(fs::read(&exe).unwrap(), bytes);
    drop(scratch);
    assert_eq!(fs::read_dir(bin.path()).unwrap().count(), 3);
}

#[test]
fn preparation_and_rename_failures_leave_the_installed_executable_intact() {
    let (bin, exe, running) = install();
    let marker = bin.path().join(MARKER);
    fs::write(&marker, []).unwrap();
    let managed = Managed::at(bin.path(), &exe, &running).unwrap();
    let scratch = tempfile::tempdir_in(managed.dir()).unwrap();
    let staged = scratch.path().join("staged");
    fs::write(&staged, [b'x'; 64]).unwrap();
    assert!(prepare(&staged)
        .unwrap_err()
        .contains("not a Linux x86-64 executable"));
    fs::copy("/bin/true", &staged).unwrap();
    prepare(&staged).unwrap();

    let backup = bin.path().join(PREVIOUS);
    fs::create_dir(&backup).unwrap();
    assert!(managed
        .replace(&staged)
        .unwrap_err()
        .contains("save the previous"));
    assert_eq!(identity(&fs::metadata(&exe).unwrap()), identity(&running));
    fs::remove_dir(&backup).unwrap();
    fs::remove_file(scratch.path().join(PREVIOUS)).unwrap();

    // Fail at the final rename, after the recovery link is in place.
    fs::remove_file(&staged).unwrap();
    assert!(managed.replace(&staged).unwrap_err().contains("replace"));
    assert_eq!(identity(&fs::metadata(&exe).unwrap()), identity(&running));
    assert_eq!(
        identity(&fs::metadata(&backup).unwrap()),
        identity(&running)
    );
    assert!(Command::new(&exe).arg("0").status().unwrap().success());

    fs::remove_file(marker).unwrap();
    assert!(managed.replace(&staged).unwrap_err().contains("changed"));
    assert_eq!(identity(&fs::metadata(&exe).unwrap()), identity(&running));
}
