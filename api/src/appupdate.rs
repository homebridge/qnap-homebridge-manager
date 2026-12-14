//! Updates of this package itself, from the GitHub releases of the project.
//!
//! The releases are read from GitHub's API by the program itself (`https.rs`: HTTPS only, redirects included,
//! certificates checked against built-in roots, size and time limited) when the page asks: nothing runs in the
//! background, and no other program takes part until the installer runs. Only a stable release
//! `v<major>.<minor>.<patch>` of `homebridge/qnap-homebridge-manager` that is newer than the running version can be
//! installed, and only its asset `Homebridge_<version>_x86_64.qpkg` under the project's own download address. The
//! package must match the SHA-256 digest GitHub keeps for the asset, and its QDK footer must name `Homebridge` and that
//! version: the trust is the same as a manual download from the releases page.
//!
//! Installing outlives the worker and replaces its program: the worker writes `data/updates/run.sh` and hands it the
//! lock of the update, then exits with the job still running. The script runs the package's installer (which stops
//! and starts the service: only the page goes away for a moment, the containers keep running) and ends; the next
//! request, answered by whichever version is installed then, closes the job (`settle`).

use crate::error::ApiError;
use crate::jobs::{self, JobError};
use crate::msg::Msg;
use crate::store::Store;
use crate::{https, util};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::RawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const REPO: &str = "homebridge/qnap-homebridge-manager";
pub const RELEASES_PAGE: &str = "https://github.com/homebridge/qnap-homebridge-manager/releases";
const RELEASES_API: &str = "https://api.github.com/repos/homebridge/qnap-homebridge-manager/releases?per_page=30";
const DOWNLOADS: &str = "https://github.com/homebridge/qnap-homebridge-manager/releases/download/";
const ARCH: &str = "x86_64";
/// The QPKG name in the package's footer and in `qpkg.conf`.
const QPKG_NAME: &str = "Homebridge";
const MAX_PACKAGE: u64 = 64 << 20;
const MAX_FEED: u64 = 4 << 20;
const MAX_NOTES: usize = 20_000;
const FEED_TIME: Duration = Duration::from_secs(30);
const PACKAGE_TIME: Duration = Duration::from_secs(900);
/// Seconds after which an installer that has not finished counts as hung.
const INSTALL_TIME: i64 = 3600;
const GITHUB_API: [(&str, &str); 2] = [("Accept", "application/vnd.github+json"), ("X-GitHub-Api-Version", "2022-11-28")];
/// Tests: a file with the answer of GitHub's releases API, read instead of asking GitHub.
const FEED_FILE_ENV: &str = "HBMGR_APP_RELEASES";
/// Tests: the install script only says what it would run.
const DRY_RUN_ENV: &str = "HBMGR_APP_DRY_RUN";
/// The variables a job worker passes on (see `jobs::spawn_worker`).
pub const ENV_PASSED: [&str; 2] = [FEED_FILE_ENV, DRY_RUN_ENV];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Release {
    pub version: String,
    pub tag: String,
    pub title: String,
    pub published_at: String,
    /// The release notes as written on GitHub (Markdown); the UI shows them as text.
    pub notes: String,
    pub url: String,
    pub asset: Asset,
}

/// How the last update ended.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Last {
    pub from: String,
    pub to: String,
    pub ok: bool,
    pub at: String,
    pub job_id: String,
}

/// `data/state/app.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AppState {
    pub checked_at: Option<String>,
    /// The newest stable release.
    pub latest: Option<Release>,
    /// The release of the running version (for its notes).
    pub current: Option<Release>,
    pub error_msg: Option<Msg>,
    /// A version the user does not want to be told about again.
    pub skip: Option<String>,
    pub last: Option<Last>,
}

/// An update handed to the installer: `data/updates/state.json`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
struct Pending {
    job_id: String,
    from: String,
    to: String,
    started_at: String,
}

// ---------------------------------------------------------------------------------------------------------------
// Versions and releases

/// `1.2.3` → (1, 2, 3); anything else (a pre-release, a fourth number) is not a version here.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.split('.');
    let mut n = || it.next().filter(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|c| c.is_ascii_digit()))?.parse().ok();
    let v = (n()?, n()?, n()?);
    it.next().is_none().then_some(v)
}

/// Whether `a` is a newer version than `b`.
pub fn newer(a: &str, b: &str) -> bool {
    match (parse_version(a), parse_version(b)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn asset_name(version: &str) -> String {
    format!("{QPKG_NAME}_{version}_{ARCH}.qpkg")
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn text(v: &Value, max: usize) -> String {
    v.as_str().unwrap_or("").chars().take(max).collect()
}

/// A release of GitHub's API that can be installed, or `None`.
fn release_of(r: &Value) -> Option<Release> {
    if r["draft"].as_bool().unwrap_or(true) || r["prerelease"].as_bool().unwrap_or(true) {
        return None;
    }
    let tag = r["tag_name"].as_str()?;
    let version = tag.strip_prefix('v')?;
    parse_version(version)?;
    let name = asset_name(version);
    let a = r["assets"].as_array()?.iter().find(|a| a["name"].as_str() == Some(name.as_str()))?;
    let url = a["browser_download_url"].as_str()?;
    if url != format!("{DOWNLOADS}{tag}/{name}") || a["state"].as_str().is_some_and(|s| s != "uploaded") {
        return None;
    }
    let sha256 = a["digest"].as_str()?.strip_prefix("sha256:").filter(|d| is_sha256(d))?;
    let size = a["size"].as_u64().filter(|s| *s > 0 && *s <= MAX_PACKAGE)?;
    let page = r["html_url"].as_str().filter(|u| u.starts_with(&format!("{RELEASES_PAGE}/"))).unwrap_or(RELEASES_PAGE);
    Some(Release {
        version: version.to_string(),
        tag: tag.to_string(),
        title: text(&r["name"], 200),
        published_at: text(&r["published_at"], 40),
        notes: text(&r["body"], MAX_NOTES),
        url: page.to_string(),
        asset: Asset { name, url: url.to_string(), size, sha256: sha256.to_string() },
    })
}

/// The newest release and the one of `running` in an answer of the releases API.
pub fn pick(feed: &Value, running: &str) -> (Option<Release>, Option<Release>) {
    let all: Vec<Release> = feed.as_array().into_iter().flatten().filter_map(release_of).collect();
    let latest = all.iter().max_by_key(|r| parse_version(&r.version)).cloned();
    let current = all.iter().find(|r| r.version == running).cloned();
    (latest, current)
}

// ---------------------------------------------------------------------------------------------------------------
// State

fn state_path(store: &Store) -> PathBuf {
    store.state_dir().join("app.json")
}

fn updates_dir(store: &Store) -> PathBuf {
    store.root.join("updates")
}

pub fn state(store: &Store) -> AppState {
    fs::read(state_path(store)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_state(store: &Store, st: &AppState) -> std::io::Result<()> {
    util::write_atomic(&state_path(store), &serde_json::to_vec_pretty(st).unwrap_or_default(), 0o600)
}

/// The update job that runs now. The installer of an update that was given up may still hold the lock: only a job
/// that still runs counts.
pub fn running(store: &Store) -> Option<String> {
    jobs::holder(store, jobs::APP_KEY).filter(|id| jobs::load(store, id).is_some_and(|j| j.job.status == "running"))
}

/// `GET /app`.
pub fn view(store: &Store) -> Value {
    let st = state(store);
    let latest = st.latest.as_ref().filter(|l| newer(&l.version, crate::VERSION));

    let job_id = running(store);
    json!({
        "version": crate::VERSION,
        "repo": REPO,
        "releases_url": RELEASES_PAGE,
        "checked_at": st.checked_at,
        "available": latest.is_some(),
        "skipped": latest.is_some_and(|l| st.skip.as_deref() == Some(l.version.as_str())),
        "latest": st.latest,
        // The release of the running version; after an update, the next check finds it.
        "current": st.current.as_ref().filter(|c| c.version == crate::VERSION),
        "error": st.error_msg.as_ref().map(Msg::english),
        "error_msg": st.error_msg,
        "last": st.last,
        "job_id": job_id,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// GitHub

fn fetch_feed() -> Result<Value, Msg> {
    let body = if let Some(file) = std::env::var_os(FEED_FILE_ENV) {
        fs::read(&file).map_err(|e| msg!("Could not reach GitHub: {error}", error = e.to_string()))?
    } else {
        let mut body = Vec::new();
        https::get(RELEASES_API, &GITHUB_API, MAX_FEED, FEED_TIME, &mut body, &mut |_| {})
            .map_err(|e| msg!("Could not reach GitHub: {error}", error = e))?;
        body
    };
    match serde_json::from_slice::<Value>(&body) {
        Ok(v @ Value::Array(_)) => Ok(v),
        _ => Err(msg!("GitHub answered with something that is not a list of releases")),
    }
}

/// `POST /app/check`: asks GitHub, keeps the answer (or why there is none).
pub fn check(store: &Store) -> Value {
    let mut st = state(store);
    st.checked_at = Some(util::now_rfc3339());
    match fetch_feed() {
        Ok(feed) => {
            (st.latest, st.current) = pick(&feed, crate::VERSION);
            st.error_msg = None;
        }
        Err(m) => st.error_msg = Some(m),
    }
    let _ = save_state(store, &st);
    view(store)
}

/// `POST /app/skip`: `version` is not announced again (`null` announces everything again).
pub fn skip(store: &Store, version: Option<&str>) -> Result<Value, ApiError> {
    let mut st = state(store);
    st.skip = version.map(str::to_string);
    save_state(store, &st)?;
    Ok(view(store))
}

/// `POST /app/install`: starts the update to `version`, the newest release.
pub fn start_install(store: &Store, version: &str) -> Result<Value, ApiError> {
    let st = state(store);
    let Some(release) = st.latest.filter(|l| l.version == version) else {
        return Err(ApiError::conflict(msg!("This version is not available. Check for updates again.")));
    };
    if !newer(version, crate::VERSION) {
        return Err(ApiError::conflict(msg!("This version is not newer than the installed one")));
    }
    let lock = jobs::lock_or_busy(store, jobs::APP_KEY).map_err(|e| {
        if e.code == "busy" { e.with_msg(msg!("The app is being updated. Try again when the update has finished.")) } else { e }
    })?;
    // A check for image updates only reads registries: it may go on while the app is replaced.
    if let Some(other) = jobs::running(store).into_iter().find(|j| j.job.kind != "check_updates") {
        return Err(ApiError::busy(Some(&other.job.id)).with_msg(msg!("Wait until the running tasks have finished, then update the app.")));
    }
    let id = jobs::launch(store, lock, "app_update", None, json!({ "version": version, "release": release }))?;
    Ok(json!({ "job_id": id }))
}

// ---------------------------------------------------------------------------------------------------------------
// The worker

/// The package's QDK footer (its last 100 bytes): the QPKG name and version, then `QNAPQPKG`.
fn footer(tail: &[u8]) -> Option<(String, String)> {
    if tail.len() < 100 {
        return None;
    }
    let t = &tail[tail.len() - 100..];
    let field = |r: std::ops::Range<usize>| String::from_utf8_lossy(&t[r]).trim().to_string();
    (field(90..100) == "QNAPQPKG").then(|| (field(60..80), field(80..90)))
}

fn sha256_and_footer(path: &Path) -> std::io::Result<(String, Option<(String, String)>)> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let len = f.metadata()?.len();
    let mut tail = vec![0u8; len.min(100) as usize];
    f.seek(SeekFrom::Start(len - tail.len() as u64))?;
    f.read_exact(&mut tail)?;
    Ok((util::hex(&h.finalize()), footer(&tail)))
}

/// A value quoted for the shell: never read as code.
fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The descriptor the installer script holds the update's lock on, so that `settle` knows it still runs. The
/// installer and the restart get it closed (`9>&-`): a server they start must not hold the lock for ever.
const SCRIPT_LOCK_FD: RawFd = 9;

/// The script that installs `pkg`, detached from the worker: it keeps the update's lock until it ends.
fn script(data: &Path, pkg: &Path, from: &str, to: &str, dry_run: bool) -> String {
    let log = data.join("updates").join("install.log");
    let pkg = pkg.to_string_lossy();
    let mut s = String::new();
    s.push_str("#!/bin/sh\n# Written by hbmgr: installs an update of the app, detached from the page that asked for it.\n");
    s.push_str("umask 022\nunset TMPDIR\nPATH=/sbin:/usr/sbin:/bin:/usr/bin:/usr/local/sbin:/usr/local/bin\nexport PATH\n");
    // The installer replaces the folder the program ran in: start from one that stays.
    s.push_str("cd /\n");
    s.push_str(&format!("exec >> {} 2>&1\n", q(&log.to_string_lossy())));
    s.push_str(&format!("printf '%s update %s -> %s\\n' \"$(date '+%Y-%m-%d %H:%M:%S')\" {} {}\n", q(from), q(to)));
    if dry_run {
        s.push_str(&format!("printf 'dry run: sh %s\\n' {}\nsleep 3 {SCRIPT_LOCK_FD}>&-\nrc=0\n", q(&pkg)));
    } else {
        s.push_str(&format!("sh {} {SCRIPT_LOCK_FD}>&-\nrc=$?\n", q(&pkg)));
    }
    // The package's installer ends with status 10 even when it worked: what counts is the version that answers next.
    s.push_str("printf '%s installer finished (status %s)\\n' \"$(date '+%Y-%m-%d %H:%M:%S')\" \"$rc\"\n");
    if !dry_run {
        // Whatever the installer did, the page is published again.
        s.push_str(&format!("root=$(/sbin/getcfg {QPKG_NAME} Install_Path -f /etc/config/qpkg.conf)\n"));
        s.push_str(&format!("[ -f \"$root/{QPKG_NAME}.sh\" ] && /bin/sh \"$root/{QPKG_NAME}.sh\" start {SCRIPT_LOCK_FD}>&-\n"));
    }
    s.push_str(&format!("rm -f {}\n", q(&pkg)));
    s
}

/// Starts the script in a session of its own, holding the lock (`lock_fd`, the worker's) on `SCRIPT_LOCK_FD`.
fn launch(script: &Path, lock_fd: RawFd) -> std::io::Result<()> {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg(script).current_dir("/").env_clear().env("PATH", "/sbin:/usr/sbin:/bin:/usr/bin");
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: setsid, dup2 and close are async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            if lock_fd != SCRIPT_LOCK_FD {
                // dup2 leaves the new descriptor open across exec.
                if libc::dup2(lock_fd, SCRIPT_LOCK_FD) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::close(lock_fd);
            } else if libc::fcntl(lock_fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().map(drop)
}

fn fail(code: &str, msg: Msg) -> Option<(&'static str, Value, Option<JobError>)> {
    Some(("failed", Value::Null, Some(JobError::new(code, msg))))
}

/// The `app_update` job. `None` when the installer has taken over: the job stays running until `settle` closes it.
/// The result names the versions from the start, so the page can say which one comes while the app restarts.
pub fn run(ctx: &mut jobs::Ctx, lock_fd: RawFd) -> Option<(&'static str, Value, Option<JobError>)> {
    let versions = json!({ "from": crate::VERSION, "to": ctx.file.params["version"].as_str().unwrap_or_default() });
    ctx.file.job.result = versions.clone();
    ctx.save();
    steps(ctx, lock_fd).map(|(status, result, error)| (status, if result.is_null() { versions } else { result }, error))
}

fn steps(ctx: &mut jobs::Ctx, lock_fd: RawFd) -> Option<(&'static str, Value, Option<JobError>)> {
    let store: &Store = ctx.store;
    let params = ctx.file.params.clone();
    let release: Release = serde_json::from_value(params["release"].clone()).unwrap_or_default();
    let version = release.version.clone();
    let name = asset_name(&version);
    if params["version"].as_str() != Some(version.as_str())
        || release.asset.name != name
        || release.asset.url != format!("{DOWNLOADS}v{version}/{name}")
        || !is_sha256(&release.asset.sha256)
        || !newer(&version, crate::VERSION)
    {
        return fail("internal", msg!("The release's information is not valid"));
    }

    // 1. Download.
    ctx.step("download", "running");
    let dir = updates_dir(store);
    if let Err(e) = fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir) {
        return fail("internal", msg!("Could not read or write the app's data: {error}", error = e.to_string()));
    }
    for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.ends_with(".qpkg") || n.ends_with(".part") {
            let _ = fs::remove_file(e.path());
        }
    }
    let part = dir.join(format!("{name}.part"));
    let pkg = dir.join(&name);
    ctx.log(msg!("Downloading version {version}…", version = &version));
    let detail = msg!("Downloading version {version}…", version = &version);
    let size = release.asset.size.max(1);
    let downloaded = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&part).and_then(|mut f| {
        let r = https::get(&release.asset.url, &[("Accept", "application/octet-stream")], MAX_PACKAGE, PACKAGE_TIME, &mut f, &mut |got| {
            ctx.progress(Some((got.saturating_mul(100) / size).min(99) as u8), Some(detail.clone()));
        });
        f.sync_all()?;
        Ok(r)
    });
    match downloaded {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            let _ = fs::remove_file(&part);
            return fail("download_failed", msg!("Could not download the update: {error}", error = e));
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            return fail("download_failed", msg!("Could not download the update: {error}", error = e.to_string()));
        }
    }
    ctx.progress(Some(100), Some(detail));
    ctx.log(msg!("Downloaded version {version}", version = &version));
    ctx.step("download", "done");

    // 2. Check it.
    ctx.step("verify", "running");
    let size = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    if size != release.asset.size {
        let _ = fs::remove_file(&part);
        return fail("verify_failed", msg!("The download is incomplete. Try again."));
    }
    let (sha, foot) = match sha256_and_footer(&part) {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&part);
            return fail("internal", msg!("Could not read or write the app's data: {error}", error = e.to_string()));
        }
    };
    if sha != release.asset.sha256 {
        let _ = fs::remove_file(&part);
        return fail("verify_failed", msg!("The download does not match the release (SHA-256 {sha256}). Try again later.", sha256 = &sha));
    }
    if foot != Some((QPKG_NAME.to_string(), version.clone())) {
        let _ = fs::remove_file(&part);
        return fail("verify_failed", msg!("The downloaded file is not the Homebridge package version {version}", version = &version));
    }
    if let Err(e) = fs::rename(&part, &pkg) {
        return fail("internal", msg!("Could not read or write the app's data: {error}", error = e.to_string()));
    }
    ctx.log(msg!("The download matches the release (SHA-256 {sha256})", sha256 = &sha));
    ctx.step("verify", "done");

    // 3. Hand it to the installer.
    ctx.step("install", "running");
    let pending =
        Pending { job_id: ctx.file.job.id.clone(), from: crate::VERSION.to_string(), to: version.clone(), started_at: util::now_rfc3339() };
    let dry_run = std::env::var_os(DRY_RUN_ENV).is_some_and(|v| !v.is_empty());
    let script_path = dir.join("run.sh");
    let written = util::write_atomic(&dir.join("state.json"), &serde_json::to_vec_pretty(&pending).unwrap_or_default(), 0o600)
        .and_then(|_| util::write_atomic(&script_path, script(&store.root, &pkg, crate::VERSION, &version, dry_run).as_bytes(), 0o700));
    if let Err(e) = written.and_then(|_| launch(&script_path, lock_fd)) {
        let _ = fs::remove_file(dir.join("state.json"));
        let _ = fs::remove_file(&pkg);
        return fail("install_failed", msg!("The installer could not be started: {error}", error = e.to_string()));
    }
    ctx.log(msg!("Installing version {version}. The app restarts, and this page reconnects by itself.", version = &version));
    ctx.save();
    None
}

/// The installer's output for the update that started at `marker` (the script's first line), at most 40 lines.
fn installer_output(store: &Store, from: &str, to: &str) -> Vec<String> {
    let text = fs::read(updates_dir(store).join("install.log")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let marker = format!(" update {from} -> {to}");
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().rposition(|l| l.ends_with(&marker)).unwrap_or(lines.len());
    let tail = &lines[start..];
    tail[tail.len().saturating_sub(40)..].iter().map(|l| l.to_string()).collect()
}

/// Closes an update the installer has finished: when the new version (or a newer one) answers, or when the script has
/// let go of the lock. Every request calls it; it does nothing when no update is pending.
pub fn settle(store: &Store) {
    let path = updates_dir(store).join("state.json");
    let Ok(bytes) = fs::read(&path) else { return };
    let Ok(p) = serde_json::from_slice::<Pending>(&bytes) else {
        let _ = fs::remove_file(&path);
        return;
    };
    let installed = !newer(&p.to, crate::VERSION);
    // An installer that still runs after an hour has hung: the update is given up, so that the app can be used again.
    let hung = util::parse_rfc3339(&p.started_at).is_some_and(|t| util::now_secs() - t > INSTALL_TIME);
    if !installed && !hung && jobs::holder(store, jobs::APP_KEY).is_some() {
        return; // still installing
    }
    // One request closes it.
    let claimed = path.with_extension(format!("{}.closing", std::process::id()));
    if fs::rename(&path, &claimed).is_err() {
        return;
    }
    if let Some(jf) = jobs::load(store, &p.job_id).filter(|j| j.job.status == "running") {
        let mut ctx = jobs::Ctx::new(store, jf);
        for line in installer_output(store, &p.from, &p.to) {
            ctx.raw(&line);
        }
        if installed {
            ctx.step("install", "done");
            ctx.log(msg!("Version {version} is installed", version = crate::VERSION));
            ctx.log(msg!("Done"));
            ctx.finish("succeeded", json!({ "from": p.from, "to": p.to, "version": crate::VERSION }), None);
        } else {
            let e = JobError::new(
                "install_failed",
                msg!(
                    "The update to version {version} did not finish. Version {current} is still installed.",
                    version = &p.to,
                    current = crate::VERSION
                ),
            );
            ctx.log(e.msg.clone());
            ctx.log(msg!("The task failed"));
            ctx.finish("failed", json!({ "from": p.from, "to": p.to }), Some(e));
        }
    }
    let mut st = state(store);
    st.last = Some(Last { from: p.from, to: p.to, ok: installed, at: util::now_rfc3339(), job_id: p.job_id });
    let _ = save_state(store, &st);
    let _ = fs::remove_file(&claimed);
    for e in fs::read_dir(updates_dir(store)).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().ends_with(".qpkg") {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_store;

    fn asset(tag: &str, version: &str) -> Value {
        json!({
            "name": format!("Homebridge_{version}_x86_64.qpkg"),
            "state": "uploaded",
            "size": 957365,
            "digest": "sha256:28b734cb3b3f19b181c0c89719c8bfb0e6b922083e72679017da368743e5479d",
            "browser_download_url": format!("https://github.com/homebridge/qnap-homebridge-manager/releases/download/{tag}/Homebridge_{version}_x86_64.qpkg"),
        })
    }

    fn rel(tag: &str, prerelease: bool) -> Value {
        let version = tag.trim_start_matches('v');
        json!({
            "tag_name": tag, "name": format!("QNAP Homebridge Manager {version}"), "draft": false, "prerelease": prerelease,
            "published_at": "2026-12-14T10:00:00Z", "body": "## Highlights\n- one", "html_url": format!("{RELEASES_PAGE}/tag/{tag}"),
            "assets": [asset(tag, version), { "name": format!("Homebridge_{version}_x86_64.qpkg.md5"), "size": 63 }],
        })
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert_eq!(parse_version("1.10.2"), Some((1, 10, 2)));
        for bad in ["1.2", "1.2.3.4", "1.2.3-beta.1", "v1.2.3", "1..3", "", "1.2.x"] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
        assert!(newer("1.10.0", "1.9.9"));
        assert!(!newer("1.2.0", "1.2.0"));
        assert!(!newer("1.2.0-beta.1", "1.1.0"));
    }

    #[test]
    fn only_stable_releases_of_this_project_count() {
        let mut fake = rel("v9.0.0", false);
        fake["assets"][0]["browser_download_url"] =
            json!("https://github.com/tasict/qnap-homebridge-manager/releases/download/v9.0.0/Homebridge_9.0.0_x86_64.qpkg");
        let mut nodigest = rel("v8.0.0", false);
        nodigest["assets"][0]["digest"] = Value::Null;
        let mut draft = rel("v7.0.0", false);
        draft["draft"] = json!(true);
        let mut big = rel("v6.0.0", false);
        big["assets"][0]["size"] = json!(MAX_PACKAGE + 1);
        let feed = json!([
            fake,
            nodigest,
            draft,
            big,
            rel("v2.0.0-beta.1", true),
            rel("v1.10.0", false),
            rel("v1.2.0", false),
            rel("v1.9.0", false)
        ]);
        let (latest, current) = pick(&feed, "1.2.0");
        let latest = latest.unwrap();
        assert_eq!(latest.version, "1.10.0");
        assert_eq!(
            latest.asset.url,
            "https://github.com/homebridge/qnap-homebridge-manager/releases/download/v1.10.0/Homebridge_1.10.0_x86_64.qpkg"
        );
        assert_eq!(latest.asset.sha256.len(), 64);
        assert_eq!(latest.url, format!("{RELEASES_PAGE}/tag/v1.10.0"));
        assert_eq!(current.unwrap().notes, "## Highlights\n- one");
        assert_eq!(pick(&json!({ "message": "rate limited" }), "1.2.0"), (None, None));
    }

    #[test]
    fn the_download_address_is_the_projects_own() {
        assert!(DOWNLOADS.starts_with(&format!("https://github.com/{REPO}/releases/download/")));
        assert!(RELEASES_API.starts_with(&format!("https://api.github.com/repos/{REPO}/releases")));
        assert_eq!(REPO, "homebridge/qnap-homebridge-manager");
    }

    #[test]
    fn the_footer_names_the_package() {
        let mut tail = vec![b' '; 100];
        tail[40..50].copy_from_slice(b"4435982985");
        tail[60..70].copy_from_slice(b"Homebridge");
        tail[80..85].copy_from_slice(b"1.2.0");
        tail[90..98].copy_from_slice(b"QNAPQPKG");
        let mut file = b"#!/bin/sh\n".to_vec();
        file.extend_from_slice(&tail);
        assert_eq!(footer(&file), Some(("Homebridge".into(), "1.2.0".into())));
        let n = file.len();
        file[n - 10] = b'X';
        assert_eq!(footer(&file), None);
        assert_eq!(footer(b"short"), None);
    }

    #[test]
    fn the_script_quotes_every_value() {
        let s =
            script(Path::new("/share/x/data"), Path::new("/share/x/data/updates/Homebridge_1.2.0_x86_64.qpkg"), "1.1.0", "1.2.0", false);
        assert!(s.contains("sh '/share/x/data/updates/Homebridge_1.2.0_x86_64.qpkg' 9>&-\nrc=$?"));
        assert!(s.contains("exec >> '/share/x/data/updates/install.log' 2>&1"));
        assert!(s.contains("Homebridge.sh\" start 9>&-"));
        assert!(s.contains("umask 022") && s.contains("unset TMPDIR") && s.contains("cd /\n"));
        assert_eq!(q("it's"), r"'it'\''s'");
        let dry = script(Path::new("/d"), Path::new("/d/updates/p.qpkg"), "1.1.0", "1.2.0", true);
        assert!(!dry.contains("\nsh '") && !dry.contains("start"));
    }

    /// A running app update job, as the worker leaves it when the installer takes over.
    fn handed_over(s: &Store, id: &str, from: &str, to: &str) {
        let job = jobs::Job {
            id: id.into(),
            kind: "app_update".into(),
            instance: None,
            status: "running".into(),
            steps: jobs::steps_of("app_update"),
            progress: Default::default(),
            result: Value::Null,
            error: None,
            started_at: util::now_rfc3339(),
            finished_at: None,
        };
        jobs::save(s, &jobs::JobFile { job, params: json!({}), lock: jobs::APP_KEY.into() }).unwrap();
        fs::create_dir_all(updates_dir(s)).unwrap();
        let p = Pending { job_id: id.into(), from: from.into(), to: to.into(), started_at: String::new() };
        fs::write(updates_dir(s).join("state.json"), serde_json::to_vec(&p).unwrap()).unwrap();
    }

    #[test]
    fn settling_closes_the_job_with_the_version_that_answers() {
        let s = temp_store("app");
        let v = crate::VERSION;
        handed_over(&s, "20261214-120000-abcdef", "0.0.1", v);
        let marker = format!("2026-12-14 12:00:00 update 0.0.1 -> {v}");
        fs::write(updates_dir(&s).join("install.log"), format!("2026-12-13 09:00:00 update 0.0.0 -> 0.0.1\nolder\n{marker}\ninstalling\n"))
            .unwrap();
        assert_eq!(installer_output(&s, "0.0.1", v), [marker.as_str(), "installing"]);
        settle(&s);
        let j = jobs::load(&s, "20261214-120000-abcdef").unwrap();
        assert_eq!(j.job.status, "succeeded");
        assert!(j.job.steps.iter().all(|st| st.status == "done" || st.status == "pending" || st.status == "skipped"));
        assert!(!updates_dir(&s).join("state.json").exists());
        assert!(state(&s).last.unwrap().ok);
        // A version that did not come: the job fails once the installer has let go of the lock.
        handed_over(&s, "20261214-120001-abcdef", v, "999.0.0");
        let lock = jobs::try_lock(&s, jobs::APP_KEY, Duration::ZERO).unwrap().unwrap();
        let mut lock = lock;
        lock.set_holder("20261214-120001-abcdef");
        settle(&s);
        assert_eq!(jobs::load(&s, "20261214-120001-abcdef").unwrap().job.status, "running", "still installing");
        drop(lock);
        settle(&s);
        let j = jobs::load(&s, "20261214-120001-abcdef").unwrap();
        assert_eq!(j.job.status, "failed");
        assert_eq!(j.job.error.unwrap().code, "install_failed");
        assert!(!state(&s).last.unwrap().ok);
        let _ = fs::remove_dir_all(&s.root);
    }
}
