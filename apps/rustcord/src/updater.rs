//! Updates for managed installs. CI-marked builds discover the build for main;
//! only a user click starts an asset download. Windows installs without a build
//! SHA keep the legacy background version update behavior.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux;

/// The latest published (not draft, not pre-release) release.
const LATEST: &str = "https://api.github.com/repos/yrmdrtbck/BetterRustCord/releases/latest";
const API: &str = "https://api.github.com/repos/yrmdrtbck/BetterRustCord";
/// Where installers are downloaded from (nothing else is run).
const DOWNLOADS: &str = "https://github.com/yrmdrtbck/BetterRustCord/releases/download/";
pub const RELEASES_PAGE: &str = "https://github.com/yrmdrtbck/BetterRustCord/releases";
const FIRST_CHECK: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(6 * 3600);
const COMMIT_EVERY: Duration = Duration::from_secs(10 * 60);
const BUILD_RETRY: Duration = Duration::from_secs(5 * 60);
const MAX_METADATA: u64 = 16 * 1024 * 1024;
const MAX_INSTALLER: u64 = 512 * 1024 * 1024;
const MAX_CHECKSUM: u64 = 1024;
const EXE: &str = "rustcord.exe";
const UNINSTALLER: &str = "rustcord-uninstall.exe";

#[derive(Clone, Copy)]
enum Platform {
    Windows,
    #[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
    LinuxX64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
const LINUX_ASSET: &str = "BetterRustCord-linux-x86_64";

enum InstallTarget {
    Windows(PathBuf),
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Linux(linux::Managed),
}

impl InstallTarget {
    fn platform(&self) -> Platform {
        match self {
            Self::Windows(_) => Platform::Windows,
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Linux(_) => Platform::LinuxX64,
        }
    }

    fn exe(&self) -> PathBuf {
        match self {
            Self::Windows(dir) => dir.join(EXE),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Linux(install) => install.exe(),
        }
    }

    async fn download(&self, client: &reqwest::Client, package: &Package, set: &impl Fn(Status)) -> Result<tempfile::TempDir, String> {
        match self {
            Self::Windows(_) => download_package(client, package, None, SETUP_EXE, set).await,
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Linux(install) => {
                let dir = install.dir();
                let scratch = download_package(client, package, Some(&dir), LINUX_ASSET, set).await?;
                linux::prepare(&scratch.path().join(LINUX_ASSET))?;
                Ok(scratch)
            }
        }
    }

    fn install(&self, scratch: tempfile::TempDir, version: &str, set: &impl Fn(Status)) -> Result<(), String> {
        match self {
            Self::Windows(dir) => run_setup(scratch, dir, version, true, set),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Linux(install) => {
                set(Status::Installing(version.into()));
                install.replace(&scratch.path().join(LINUX_ASSET))
            }
        }
    }

    fn legacy_dir(&self) -> Option<&Path> {
        match self {
            Self::Windows(dir) => Some(dir),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Linux(_) => None,
        }
    }
}

#[derive(Clone, PartialEq)]
pub enum Status {
    /// Not checked yet.
    Idle,
    Checking,
    ConfirmingBuild,
    /// Nothing newer, as of then.
    UpToDate(chrono::DateTime<chrono::Local>),
    BuildPending(String),
    NotAhead,
    Available { sha: String, version: String },
    Downloading { version: String, done: u64, total: u64 },
    Installing(String),
    /// Installed: RustCord starts as this version from now on.
    Ready(String),
    RestartPending(String),
    InstallFailed(String),
    Failed(String),
}

impl Status {
    /// Checking, downloading or installing.
    pub fn busy(&self) -> bool {
        matches!(self, Self::Checking | Self::ConfirmingBuild | Self::Downloading { .. } | Self::Installing(_) | Self::RestartPending(_) | Self::InstallFailed(_))
    }

    pub fn title_bar_button(&self) -> Option<(bool, &'static str)> {
        match self {
            Self::Ready(_) => Some((true, "Update Ready!")),
            Self::Available { .. } => Some((true, "Download and Install Update")),
            Self::ConfirmingBuild => Some((false, "Checking Update")),
            Self::Downloading { .. } => Some((false, "Downloading Update")),
            Self::Installing(_) => Some((false, "Installing Update")),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Request {
    Check,
    Install(String),
}

pub struct Updater {
    status: Arc<Mutex<Status>>,
    enabled: bool,
    requests: Sender<Request>,
    exe: PathBuf,
    commit_channel: bool,
}

impl Updater {
    /// Start checking in the background for a supported managed install.
    pub fn start(ctx: &eframe::egui::Context) -> Option<Self> {
        let sha = option_env!("BETTERRUSTCORD_BUILD_SHA");
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let sha = sha.filter(|sha| valid_sha(sha))?;
            Self::start_at(ctx, InstallTarget::Linux(linux::Managed::running()?),
                env!("CARGO_PKG_VERSION").into(), Some(sha), FIRST_CHECK)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        Self::start_windows(ctx, sha)
    }

    // Keep this path type-checked on Linux too.
    #[cfg_attr(all(target_os = "linux", target_arch = "x86_64"), allow(dead_code))]
    fn start_windows(ctx: &eframe::egui::Context, sha: Option<&'static str>) -> Option<Self> {
        if !cfg!(windows) {
            return None;
        }
        // Dev aid (`RUSTCORD_DEV_UPDATE_FROM=<version>`): a development build
        // acts as the installed copy at that version, checking right away,
        // so an update can be tried from start to end (it goes to the real
        // install, in %LOCALAPPDATA%\Programs\RustCord).
        let pretend = sha.is_none().then(|| crate::diagnostics::dev_var("RUSTCORD_DEV_UPDATE_FROM").ok()).flatten();
        let dir = if pretend.is_some() {
            PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join("RustCord")
        } else {
            let exe = std::env::current_exe().ok()?;
            if !exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case(EXE)) {
                return None;
            }
            exe.parent()?.to_path_buf()
        };
        if !dir.join(UNINSTALLER).exists() {
            return None;
        }
        let first = if pretend.is_some() { Duration::from_secs(5) } else { FIRST_CHECK };
        let version = pretend.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
        Self::start_at(ctx, InstallTarget::Windows(dir), version, sha, first)
    }

    fn start_at(ctx: &eframe::egui::Context, target: InstallTarget, version: String, sha: Option<&'static str>, first: Duration) -> Option<Self> {
        let status = Arc::new(Mutex::new(Status::Idle));
        let (requests, wake) = std::sync::mpsc::channel();
        let (shared, ctx, exe) = (status.clone(), ctx.clone(), target.exe());
        std::thread::Builder::new().name("updater".into()).spawn(move || run(&shared, &wake, &ctx, &target, version, sha, first)).ok()?;
        Some(Self { status, enabled: enabled(), requests, exe, commit_channel: sha.is_some() })
    }

    #[cfg(test)]
    pub(crate) fn for_test(initial: Status) -> (Self, Receiver<Request>) {
        let (requests, wake) = std::sync::mpsc::channel();
        let updater = Self { status: Arc::new(Mutex::new(initial)), enabled: false, requests,
            exe: PathBuf::new(), commit_channel: true };
        (updater, wake)
    }

    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or(Status::Idle)
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn commit_channel(&self) -> bool {
        self.commit_channel
    }

    /// Turn automatic checks on or off (turning them on checks right away).
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        set_enabled(on);
        log::info!("updater: automatic updates turned {}", if on { "on" } else { "off" });
        if on {
            self.check_now();
        }
    }

    /// On the legacy version channel, checking also installs any update found.
    pub fn check_now(&self) {
        if !self.status().busy() {
            let _ = self.requests.send(Request::Check);
        }
    }

    /// Carry the SHA shown in this frame, not whichever build a poll finds next.
    pub fn request_install(&self, sha: String) {
        let _ = self.requests.send(Request::Install(sha));
    }

    /// The UI handles voice safety at restart time, not at download time.
    pub fn take_restart(&self) -> bool {
        let Ok(mut status) = self.status.lock() else { return false };
        if let Status::RestartPending(version) = &*status {
            *status = Status::Ready(version.clone());
            true
        } else {
            false
        }
    }

    pub fn take_install_error(&self) -> Option<String> {
        let mut status = self.status.lock().ok()?;
        let Status::InstallFailed(error) = &*status else { return None };
        let error = error.clone();
        *status = Status::Failed(error.clone());
        Some(error)
    }

    /// The installed program (the new version, once one is ready).
    pub fn exe(&self) -> PathBuf {
        self.exe.clone()
    }
}

/// The background thread: `installed` is the running version, and the first
/// check comes after `first`.
fn run(status: &Mutex<Status>, wake: &Receiver<Request>, ctx: &eframe::egui::Context, target: &InstallTarget, mut installed: String, sha: Option<&str>, first: Duration) {
    let set = |s: Status| {
        if let Ok(mut current) = status.lock() {
            *current = s;
        }
        ctx.request_repaint();
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
    let client = || reqwest::Client::builder().https_only(true).timeout(Duration::from_secs(20)).user_agent("RustCord");
    let Ok(api) = client().redirect(reqwest::redirect::Policy::none()).build() else { return };
    let Ok(assets) = client().referer(false).redirect(reqwest::redirect::Policy::custom(|hop| {
        if hop.previous().len() <= 5 && allowed_asset_url(hop.url()) {
            hop.follow()
        } else {
            hop.error("Installer download redirected to an untrusted URL or too many times")
        }
    })).build() else { return };
    let mut next = Instant::now() + first;
    loop {
        let request = match wake.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(request) => Some(request),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        next = Instant::now() + if sha.is_some() { COMMIT_EVERY } else { EVERY };
        if request.is_none() && !enabled() {
            continue;
        }
        if let Some(sha) = sha {
            let current = status.lock().map(|s| s.clone()).unwrap_or(Status::Idle);
            if matches!(current, Status::Ready(_) | Status::RestartPending(_)) {
                continue; // Only one successful install per running binary.
            }
            let chosen = match &request {
                Some(Request::Install(chosen)) if matches!(&current, Status::Available { sha, .. } if sha == chosen) => Some(chosen.as_str()),
                Some(Request::Install(_)) => continue,
                _ => None,
            };
            if chosen.is_some() {
                set(Status::ConfirmingBuild);
            } else if request.is_some() || !matches!(current, Status::Available { .. } | Status::InstallFailed(_)) {
                set(Status::Checking);
            }
            let result = runtime.block_on(commit_update(sha, chosen, target.platform(), async |url| github_json(&api, url).await, async |package: &Package| {
                set(Status::Downloading { version: package.version.clone(), done: 0, total: package.exe.size });
                let verified = target.download(&assets, package, &set).await?;
                set(Status::ConfirmingBuild);
                Ok(verified)
            }, |scratch, version| target.install(scratch, version, &set)));
            let outcome = result.unwrap_or_else(|e| {
                log::warn!("updater: {e}");
                if chosen.is_some() { Status::InstallFailed(e) } else { Status::Failed(e) }
            });
            if matches!(outcome, Status::BuildPending(_)) {
                next = Instant::now() + BUILD_RETRY;
            }
            set(outcome);
            continue;
        }
        if matches!(request, Some(Request::Install(_))) {
            continue;
        }
        let Some(dir) = target.legacy_dir() else { return };
        let ready = status.lock().ok().and_then(|s| if let Status::Ready(v) = &*s { Some(v.clone()) } else { None });
        set(Status::Checking);
        match runtime.block_on(update_version(&api, &assets, dir, &installed, &set)) {
            Ok(Some(version)) => {
                log::info!("updater: RustCord {version} is installed and starts next time");
                installed = version.clone();
                set(Status::Ready(version));
            }
            // (An update that is ready stays ready.)
            Ok(None) => set(ready.map_or_else(|| Status::UpToDate(chrono::Local::now()), Status::Ready)),
            Err(e) => {
                log::warn!("updater: {e}");
                set(ready.map_or(Status::Failed(e), Status::Ready));
            }
        }
    }
}

async fn update_version(api: &reqwest::Client, assets: &reqwest::Client, dir: &Path, installed: &str, set: &impl Fn(Status)) -> Result<Option<String>, String> {
    let release = github_json(api, LATEST).await?.ok_or("GitHub's latest release wasn't found")?;
    let tag = release["tag_name"].as_str().ok_or("GitHub's answer had no version in it")?;
    let version = tag.trim_start_matches('v');
    if !newer(version, installed) {
        return Ok(None);
    }
    let package = package_for_version(&release, tag, version).ok_or_else(|| format!("RustCord {version} has no complete Windows installer"))?;
    let scratch = download_package(assets, &package, None, SETUP_EXE, set).await?;
    run_setup(scratch, dir, &package.version, false, set)?;
    Ok(Some(package.version))
}

struct Asset {
    url: String,
    size: u64,
    digest: Option<String>,
}

struct Package {
    version: String,
    exe: Asset,
    checksum: Asset,
}

/// A metadata-only check, unless `chosen` names the same ready build found by
/// this check. HTTP and installer execution are separate boundaries.
async fn commit_update<T>(
    installed: &str,
    mut chosen: Option<&str>,
    platform: Platform,
    get: impl AsyncFn(&str) -> Result<Option<Value>, String>,
    download: impl AsyncFn(&Package) -> Result<T, String>,
    install: impl FnOnce(T, &str) -> Result<(), String>,
) -> Result<Status, String> {
    if !valid_sha(installed) {
        return Err("The running build's commit is invalid".into());
    }
    let mut sha = main_sha(&get).await?;
    loop {
        if sha == installed {
            return Ok(Status::UpToDate(chrono::Local::now()));
        }
        let comparison = get(&format!("{API}/compare/{installed}...{sha}?per_page=1")).await?;
        if !comparison.is_some_and(|c| ahead(&c, installed, &sha)) {
            return Ok(Status::NotAhead);
        }
        let tag = format!("build-{sha}");
        let release = get(&format!("{API}/releases/tags/{tag}")).await?;
        let Some(package) = release.and_then(|release| commit_package(&release, &tag, platform)) else {
            return Ok(Status::BuildPending(sha));
        };
        // Release target_commitish can be a branch name. CI publishes a direct
        // Git tag, so verify that ref instead of trusting the release field.
        let Some(target) = get(&format!("{API}/git/ref/tags/{tag}")).await? else {
            return Ok(Status::BuildPending(sha));
        };
        if ref_commit(&target, &format!("refs/tags/{tag}")) != Some(sha.as_str()) {
            return Err("The published build tag doesn't point to the main commit".into());
        }
        if chosen != Some(sha.as_str()) {
            return Ok(Status::Available { sha, version: package.version });
        }

        let verified = download(&package).await?;
        // Recheck after verification, with no asynchronous work before launch.
        let latest = main_sha(&get).await?;
        if latest == sha {
            install(verified, &package.version)?;
            return Ok(Status::RestartPending(package.version));
        }
        drop(verified);
        // Refresh from the tip we just observed. A different build, even if
        // ready, still needs a new click.
        chosen = None;
        sha = latest;
    }
}

async fn main_sha(get: &impl AsyncFn(&str) -> Result<Option<Value>, String>) -> Result<String, String> {
    let main = get(&format!("{API}/git/ref/heads/main")).await?.ok_or("Couldn't find BetterRustCord's main branch")?;
    ref_commit(&main, "refs/heads/main").map(str::to_owned).ok_or_else(|| "GitHub returned an invalid main commit".into())
}

fn ref_commit<'a>(reference: &'a Value, expected: &str) -> Option<&'a str> {
    if reference["ref"] != expected || reference["object"]["type"] != "commit" {
        return None;
    }
    reference["object"]["sha"].as_str().filter(|s| valid_sha(s))
}

async fn github_json(client: &reqwest::Client, url: &str) -> Result<Option<Value>, String> {
    let response = client.get(url).header("Accept", "application/vnd.github+json").header("Cache-Control", "no-cache").send().await.map_err(network_error)?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if response.status() != reqwest::StatusCode::OK {
        return Err(format!("GitHub couldn't check for an update (HTTP {})", response.status()));
    }
    let data = limited_body(response, MAX_METADATA).await?;
    serde_json::from_slice(&data).map(Some).map_err(|_| "GitHub returned invalid update metadata".into())
}

fn commit_package(release: &Value, tag: &str, platform: Platform) -> Option<Package> {
    if release["tag_name"] != tag || release["draft"].as_bool() != Some(false) || release["immutable"] != true
        || release["published_at"].as_str().filter(|s| !s.is_empty()).is_none() {
        return None;
    }
    let package = match platform {
        Platform::Windows => windows_commit_package(release, tag),
        #[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
        Platform::LinuxX64 => {
            let sha = tag.strip_prefix("build-").filter(|sha| valid_sha(sha))?;
            package_for_asset(release, tag, &format!("build {}", &sha[..12]), LINUX_ASSET)
        }
    }?;
    // Both assets must carry a digest in the immutable release metadata.
    (package.exe.digest.is_some() && package.checksum.digest.is_some()).then_some(package)
}

fn windows_commit_package(release: &Value, tag: &str) -> Option<Package> {
    let mut versions = release["assets"].as_array()?.iter().filter_map(|asset| {
        let name = asset["name"].as_str()?;
        let version = name.strip_prefix("RustCordSetup-")?.strip_suffix(".exe")?;
        semver::Version::parse(version).ok().map(|_| version)
    });
    let version = versions.next()?;
    if versions.next().is_some() {
        return None;
    }
    package_for_version(release, tag, version)
}

fn package_for_version(release: &Value, tag: &str, version: &str) -> Option<Package> {
    semver::Version::parse(version).ok()?;
    package_for_asset(release, tag, version, &format!("RustCordSetup-{version}.exe"))
}

fn package_for_asset(release: &Value, tag: &str, version: &str, name: &str) -> Option<Package> {
    let asset = |name: &str, max_size: u64| {
        let mut matches = release["assets"].as_array()?.iter().filter(|a| a["name"] == name);
        let metadata = matches.next()?;
        let size = metadata["size"].as_u64()?;
        let url = format!("{DOWNLOADS}{tag}/{name}");
        if matches.next().is_some() || metadata["state"] != "uploaded" || !(1..=max_size).contains(&size)
            || metadata["browser_download_url"] != url {
            return None;
        }
        let digest = match &metadata["digest"] {
            Value::Null => None,
            Value::String(d) => Some(parse_hash(d.strip_prefix("sha256:")?)?),
            _ => return None,
        };
        Some(Asset { url, size, digest })
    };
    Some(Package { version: version.into(), exe: asset(name, MAX_INSTALLER)?, checksum: asset(&format!("{name}.sha256"), MAX_CHECKSUM)? })
}

fn allowed_asset_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https" && url.port().is_none() && url.username().is_empty() && url.password().is_none()
        && matches!(url.host_str(), Some("github.com" | "release-assets.githubusercontent.com" | "objects.githubusercontent.com"))
}

fn network_error(error: reqwest::Error) -> String {
    // Don't log the signed query string of a CDN URL.
    format!("Couldn't fetch the update from GitHub ({})", error.without_url())
}

async fn limited_body(mut response: reqwest::Response, max: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if (bytes.len() as u64 + chunk.len() as u64) > max {
            return Err("GitHub's response was too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn parse_hash(hash: &str) -> Option<String> {
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
}

async fn fetch_asset(client: &reqwest::Client, asset: &Asset) -> Result<reqwest::Response, String> {
    let url = asset.url.parse().map_err(|_| "The installer URL is invalid")?;
    if !allowed_asset_url(&url) {
        return Err("The installer URL isn't on GitHub".into());
    }
    let timeout = if asset.size <= MAX_CHECKSUM { Duration::from_secs(20) } else { Duration::from_secs(30 * 60) };
    let response = client.get(url).timeout(timeout).send().await.map_err(network_error)?;
    if response.status() != reqwest::StatusCode::OK || !allowed_asset_url(response.url()) {
        return Err(format!("GitHub couldn't provide the installer asset (HTTP {})", response.status()));
    }
    if response.content_length().is_some_and(|length| length != asset.size) {
        return Err("The download size doesn't match the release".into());
    }
    Ok(response)
}

const SETUP_EXE: &str = "RustCordSetup.exe";

fn verify_checksum(sums: &[u8], checksum: &Asset, exe: &Asset) -> Result<String, String> {
    if sums.len() as u64 != checksum.size || checksum.digest.as_ref().is_some_and(|digest| *digest != format!("{:x}", Sha256::digest(sums))) {
        return Err("The checksum file doesn't match the release".into());
    }
    let expected = std::str::from_utf8(sums).ok().and_then(|text| text.split_whitespace().next()).and_then(parse_hash)
        .ok_or("The installer checksum file is unreadable")?;
    if exe.digest.as_ref().is_some_and(|digest| *digest != expected) {
        return Err("The installer checksums in the release disagree".into());
    }
    Ok(expected)
}

async fn download_package(client: &reqwest::Client, package: &Package, linux_dir: Option<&Path>, file_name: &str, set: &impl Fn(Status)) -> Result<tempfile::TempDir, String> {
    let Package { version, exe, checksum } = package;
    let sums = limited_body(fetch_asset(client, checksum).await?, checksum.size).await?;
    let expected = verify_checksum(&sums, checksum, exe)?;

    // A private staging directory: next to the Linux binary for an atomic
    // rename, or in the Windows user profile as before (not shared TEMP).
    let profile;
    let staging = if let Some(dir) = linux_dir {
        dir
    } else {
        profile = directories::BaseDirs::new().ok_or("Couldn't find the Windows user data directory")?;
        profile.data_local_dir()
    };
    let save_error = |e| format!("Couldn't save the download ({e})");
    let mut builder = tempfile::Builder::new();
    builder.prefix("RustCordUpdate-");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if linux_dir.is_some() {
        use std::os::unix::fs::PermissionsExt;
        builder.prefix(".RustCordUpdate-").permissions(std::fs::Permissions::from_mode(0o700));
    }
    let scratch = builder.tempdir_in(staging).map_err(save_error)?;
    let file = scratch.path().join(file_name);
    let mut out = std::fs::File::create_new(&file).map_err(save_error)?;
    let mut response = fetch_asset(client, exe).await?;
    let mut download = InstallerDownload::new(exe.size);
    let mut shown = u64::MAX;
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        download.write(&mut out, &chunk)?;
        let percent = download.done * 100 / download.total;
        if percent != shown {
            shown = percent;
            set(Status::Downloading { version: version.clone(), done: download.done, total: download.total });
        }
    }
    out.flush().map_err(save_error)?;
    drop(out);
    download.verify(&expected)?;
    Ok(scratch)
}

fn run_setup(scratch: tempfile::TempDir, dir: &Path, version: &str, managed: bool, set: &impl Fn(Status)) -> Result<(), String> {
    // The installer's silent mode: it keeps the shortcuts and the settings,
    // and moves the running program aside instead of closing it.
    set(Status::Installing(version.into()));
    log::info!("updater: installing RustCord {version}");
    let mut setup = std::process::Command::new(scratch.path().join(SETUP_EXE));
    setup.arg("/S").arg("--dir").arg(dir).current_dir(scratch.path());
    if managed {
        setup.arg("--managed-update");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        setup.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let result = setup.status();
    match result {
        Ok(s) if s.success() && dir.join(EXE).is_file() => Ok(()),
        Ok(_) if !dir.join(EXE).is_file() => Err(format!("RustCord {version}'s installer didn't leave a launchable executable. Run Setup to repair the installation")),
        Ok(s) => Err(format!("RustCord {version}'s installer failed (exit code {})", s.code().unwrap_or(-1))),
        Err(e) => Err(format!("Couldn't start RustCord {version}'s installer ({e})")),
    }
}

struct InstallerDownload {
    hash: Sha256,
    done: u64,
    total: u64,
}

impl InstallerDownload {
    fn new(total: u64) -> Self {
        Self { hash: Sha256::new(), done: 0, total }
    }

    fn write(&mut self, out: &mut impl Write, chunk: &[u8]) -> Result<(), String> {
        if chunk.len() as u64 > self.total - self.done {
            return Err("The installer is larger than advertised".into());
        }
        out.write_all(chunk).map_err(|e| format!("Couldn't save the download ({e})"))?;
        self.hash.update(chunk);
        self.done += chunk.len() as u64;
        Ok(())
    }

    fn verify(self, expected: &str) -> Result<(), String> {
        if self.done != self.total || format!("{:x}", self.hash.finalize()) != expected {
            return Err("The installer download didn't match its size and checksum".into());
        }
        Ok(())
    }
}

fn valid_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn ahead(comparison: &serde_json::Value, installed: &str, candidate: &str) -> bool {
    valid_sha(installed) && valid_sha(candidate) && installed != candidate
        && comparison["status"] == "ahead"
        && comparison["ahead_by"].as_u64().is_some_and(|count| count > 0)
        && comparison["behind_by"].as_u64() == Some(0)
        && comparison["base_commit"]["sha"] == installed
        && comparison["merge_base_commit"]["sha"] == installed
}

/// Is version `a` newer than `b`? ("0.10.0" is newer than "0.9.2".)
fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.trim().parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (mut a, mut b) = (parts(a), parts(b));
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a > b
}

#[cfg(windows)]
fn registry_names() -> (Vec<u16>, Vec<u16>) {
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    (wide("Software\\RustCord"), wide("AutoUpdate"))
}

/// Automatic updates are on (the installer's choice, or Settings').
#[cfg(windows)]
fn enabled() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let (key, name) = registry_names();
    let mut value = 1u32;
    let mut size = 4u32;
    // SAFETY: NUL-terminated names; a DWORD and its size in bytes.
    let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut value as *mut u32).cast(), &mut size) };
    read != 0 || value != 0
}

#[cfg(windows)]
fn set_enabled(on: bool) {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD};
    let (key, name) = registry_names();
    let value = u32::from(on);
    // SAFETY: NUL-terminated names; a DWORD and its size in bytes.
    let written = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_DWORD, (&value as *const u32).cast(), 4) };
    if written != 0 {
        log::warn!("updater: couldn't save the setting (error {written})");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use linux::{enabled, set_enabled};

#[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
fn enabled() -> bool {
    false
}

#[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
fn set_enabled(_on: bool) {}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn checksum_bytes_must_match_metadata_and_agree_with_the_payload_digest() {
        use super::{verify_checksum, Asset};
        use sha2::{Digest, Sha256};
        let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        let bytes = b"payload";
        let hash = digest(bytes);
        let sums = format!("{hash}  BetterRustCord-linux-x86_64\n");
        let checksum = Asset { url: String::new(), size: sums.len() as u64, digest: Some(digest(sums.as_bytes())) };
        let exe = Asset { url: String::new(), size: bytes.len() as u64, digest: Some(hash.clone()) };
        assert_eq!(verify_checksum(sums.as_bytes(), &checksum, &exe), Ok(hash));
        assert!(verify_checksum(&sums.as_bytes()[..sums.len() - 1], &checksum, &exe).is_err());
        let mut modified = sums.into_bytes();
        modified[0] = if modified[0] == b'0' { b'1' } else { b'0' };
        assert!(verify_checksum(&modified, &checksum, &exe).is_err());
        let checksum = Asset { digest: Some(digest(&modified)), ..checksum };
        assert!(verify_checksum(&modified, &checksum, &exe).is_err());
    }

    #[test]
    fn immutable_linux_build_uses_only_the_raw_platform_pair() {
        use super::{commit_package, Platform, DOWNLOADS};
        use serde_json::json;
        let sha = "b".repeat(40);
        let tag = format!("build-{sha}");
        let asset = |name: &str| json!({
            "name": name, "state": "uploaded", "size": 100,
            "digest": format!("sha256:{}", "d".repeat(64)),
            "browser_download_url": format!("{DOWNLOADS}{tag}/{name}")
        });
        let name = "BetterRustCord-linux-x86_64";
        let sum = format!("{name}.sha256");
        let mut release = json!({"tag_name": tag, "draft": false, "published_at": "2026-12-01T00:00:00Z",
            "immutable": true, "assets": [asset(name), asset(&sum)]});
        let package = commit_package(&release, &tag, Platform::LinuxX64).unwrap();
        assert_eq!(package.exe.url, format!("{DOWNLOADS}{tag}/{name}"));
        assert!(commit_package(&release, &tag, Platform::Windows).is_none());
        for (field, value) in [("name", json!(format!("{name}.tar.gz"))), ("size", json!(0)),
            ("digest", json!(null)), ("browser_download_url", json!("https://example.test/asset"))] {
            let mut invalid = release.clone();
            invalid["assets"][0][field] = value;
            assert!(commit_package(&invalid, &tag, Platform::LinuxX64).is_none());
        }
        release["assets"].as_array_mut().unwrap().push(asset(&sum));
        assert!(commit_package(&release, &tag, Platform::LinuxX64).is_none());
    }

    #[tokio::test]
    async fn commit_check_never_downloads_and_a_click_cannot_install_a_different_tip() {
        use super::{commit_update, Package, Platform, Status, API, DOWNLOADS};
        use serde_json::json;
        let installed = "a".repeat(40);
        let sha = "b".repeat(40);
        let stale_click = "c".repeat(40);
        for (platform, name, display) in [
            (Platform::Windows, "RustCordSetup-0.4.43.exe", "0.4.43"),
            (Platform::LinuxX64, super::LINUX_ASSET, "build bbbbbbbbbbbb"),
        ] {
            let asset = |name, tag: &str| json!({
                "name": name, "state": "uploaded", "size": 100,
                "digest": format!("sha256:{}", "d".repeat(64)),
                "browser_download_url": format!("{DOWNLOADS}{tag}/{name}")
            });
            let sum = format!("{name}.sha256");
            for (chosen, advance, next_ready) in [
                (None, false, false), (Some(stale_click.as_str()), false, false),
                (Some(sha.as_str()), true, false), (Some(sha.as_str()), true, true), (Some(sha.as_str()), false, false),
            ] {
                let calls = std::cell::Cell::new(0);
                let downloaded = std::cell::Cell::new(false);
                let status = commit_update(&installed, chosen, platform, async |url: &str| {
                    let path = url.strip_prefix(API).unwrap();
                    let advanced = advance && downloaded.get();
                    let tip = if advanced { &stale_click } else { &sha };
                    let tag = format!("build-{tip}");
                    let value = if path == "/git/ref/heads/main" {
                        json!({"ref": "refs/heads/main", "object": {"type": "commit", "sha": tip}})
                    } else if path == format!("/compare/{installed}...{tip}?per_page=1") {
                        json!({"status": "ahead", "ahead_by": 1, "behind_by": 0,
                            "base_commit": {"sha": installed}, "merge_base_commit": {"sha": installed}})
                    } else if path == format!("/releases/tags/{tag}") {
                        if advanced && !next_ready {
                            return Ok(None);
                        }
                        json!({"tag_name": tag, "draft": false, "published_at": "2026-12-01T00:00:00Z",
                            "immutable": true, "assets": [asset(name, &tag), asset(sum.as_str(), &tag)]})
                    } else if path == format!("/git/ref/tags/{tag}") {
                        json!({"ref": format!("refs/tags/{tag}"), "object": {"type": "commit", "sha": tip}})
                    } else {
                        panic!("unexpected update endpoint: {path}");
                    };
                    Ok(Some(value))
                }, async |package: &Package| {
                    assert_eq!(package.version, display);
                    assert!(!downloaded.replace(true));
                    Ok(())
                }, |(), _| {
                    calls.set(calls.get() + 1);
                    Ok(())
                }).await.unwrap();
                assert_eq!(downloaded.get(), chosen == Some(sha.as_str()));
                if advance {
                    assert_eq!(calls.get(), 0, "setup ran after main advanced during download");
                    if next_ready {
                        assert!(matches!(status, Status::Available { sha: found, .. } if found == stale_click));
                    } else {
                        assert!(matches!(status, Status::BuildPending(found) if found == stale_click));
                    }
                } else if chosen == Some(sha.as_str()) {
                    assert!(matches!(status, Status::RestartPending(_)));
                    assert_eq!(calls.get(), 1);
                } else {
                    assert!(matches!(status, Status::Available { sha: found, .. } if found == sha));
                    assert_eq!(calls.get(), 0);
                }
            }
        }
    }

    #[test]
    fn installer_requires_the_exact_length_and_sha256_before_it_can_run() {
        use super::{InstallerDownload, parse_hash};
        use sha2::{Digest, Sha256};
        let payload = b"sample installer";
        let expected = format!("{:x}", Sha256::digest(payload));
        assert_eq!(parse_hash(&expected.to_uppercase()), Some(expected.clone()));
        assert!(parse_hash(&"z".repeat(64)).is_none());

        let size = payload.len() as u64;
        let mut output = Vec::new();
        let mut dl = InstallerDownload::new(size);
        dl.write(&mut output, &payload[..6]).unwrap();
        dl.write(&mut output, &payload[6..]).unwrap();
        assert!(dl.write(&mut output, b"oversized").is_err());
        assert_eq!(output, payload);
        assert!(dl.verify(&expected).is_ok());

        for (size, hash) in [(size + 1, expected), (size, "0".repeat(64))] {
            let mut dl = InstallerDownload::new(size);
            dl.write(&mut Vec::new(), payload).unwrap();
            assert!(dl.verify(&hash).is_err());
        }
    }

    #[test]
    fn only_a_published_exact_tag_with_one_complete_windows_pair_is_ready() {
        use super::{commit_package, Platform, DOWNLOADS};
        use serde_json::json;
        let tag = format!("build-{}", "b".repeat(40));
        let name = "RustCordSetup-0.10.2.exe";
        let asset = |name, size, state| json!({
            "name": name, "size": size, "state": state, "digest": format!("sha256:{}", "d".repeat(64)),
            "browser_download_url": format!("{DOWNLOADS}{tag}/{name}")
        });
        let sum_name = format!("{name}.sha256");
        let release = json!({"tag_name": tag, "draft": false, "prerelease": true,
            "published_at": "2026-12-01T00:00:00Z", "immutable": true,
            "assets": [asset(name, 1000, "uploaded"), asset(sum_name.as_str(), 90, "uploaded")]});
        assert_eq!(commit_package(&release, &tag, Platform::Windows).unwrap().version, "0.10.2");
        for (field, value) in [("tag_name", json!("v0.10.2")), ("draft", json!(true)), ("immutable", json!(false)), ("published_at", json!(null)), ("assets", json!([]))] {
            let mut other = release.clone();
            other[field] = value;
            assert!(commit_package(&other, &tag, Platform::Windows).is_none());
        }
        for (field, value) in [("state", json!("starter")), ("size", json!(0)), ("digest", json!(null)), ("browser_download_url", json!("https://evil.invalid/setup.exe"))] {
            let mut other = release.clone();
            other["assets"][1][field] = value;
            assert!(commit_package(&other, &tag, Platform::Windows).is_none());
        }
        let mut duplicate = release.clone();
        duplicate["assets"].as_array_mut().unwrap().push(asset(name, 1000, "uploaded"));
        assert!(commit_package(&duplicate, &tag, Platform::Windows).is_none());
    }

    #[test]
    fn asset_redirects_are_https_and_stay_on_exact_github_hosts() {
        use super::allowed_asset_url;
        for url in ["https://github.com/owner/release", "https://release-assets.githubusercontent.com/path", "https://objects.githubusercontent.com/path"] {
            assert!(allowed_asset_url(&url.parse().unwrap()), "{url}");
        }
        for url in ["http://release-assets.githubusercontent.com/path", "https://github.com:444/", "https://foo@github.com/",
            "https://github.com.evil.invalid/", "https://evil.githubusercontent.com/", "https://api.github.com/"] {
            assert!(!allowed_asset_url(&url.parse().unwrap()), "{url}");
        }
    }

    #[test]
    fn only_a_strict_descendant_of_the_running_commit_can_update() {
        use super::{ahead, valid_sha};
        use serde_json::json;
        let installed = "a".repeat(40);
        let candidate = "b".repeat(40);
        assert!(valid_sha(&installed));
        for malformed in ["abcd", &"A".repeat(40), &"g".repeat(40), &"a".repeat(41)] {
            assert!(!valid_sha(malformed));
        }
        let comparison = |status, ahead_by, behind_by, base: &str| json!({
            "status": status, "ahead_by": ahead_by, "behind_by": behind_by,
            "base_commit": {"sha": installed}, "merge_base_commit": {"sha": base}
        });
        assert!(ahead(&comparison("ahead", 1, 0, &installed), &installed, &candidate));
        assert!(!ahead(&comparison("ahead", 1, 0, &installed), &installed, &installed));
        assert!(!ahead(&comparison("behind", 0, 1, &candidate), &installed, &candidate));
        assert!(!ahead(&comparison("diverged", 2, 1, &candidate), &installed, &candidate));
        assert!(!ahead(&comparison("ahead", 1, 0, &candidate), &installed, &candidate));
        assert!(!ahead(&comparison("ahead", 1, 1, &installed), &installed, &candidate));
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.4.39", "0.4.38"));
        assert!(newer("0.10.0", "0.9.2"));
        assert!(newer("1.0", "0.99.99"));
        assert!(!newer("0.4.38", "0.4.38"));
        assert!(!newer("0.4.38", "0.4.39"));
        assert!(!newer("0.4", "0.4.0"));
    }
}
