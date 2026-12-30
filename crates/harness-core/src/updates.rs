//! Stable wrapper updates are independent of upstream harness installations.
use crate::{
    Error, Result, http_client, installer,
    paths::HarnessPaths,
    platform::{self, Arch, FileLock, Libc, Os, Platform},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "evanq123/local-agent-launchers";
const BINS: &[&str] = &[
    "llm-harnesses",
    "openclaude",
    "opencodex",
    "openmuse",
    "opencode",
    "opencode2",
    "qwencode",
    "qwen",
    "pi",
    "omp",
    "dsh",
    "dsh-web",
    "hermes",
    "vibe",
    "vibe-acp",
];
const MARK: &str = "llm-harnesses:wrapper-v1:";
fn version(s: &str) -> Result<[u64; 3]> {
    let invalid = || Error::msg("Expected a stable major.minor.patch version");
    let mut parts = s.split('.');
    let mut v = [0; 3];
    for n in &mut v {
        let x = parts.next().ok_or_else(invalid)?;
        *n = x.parse().map_err(|_| invalid())?;
        if n.to_string() != x {
            return Err(invalid());
        }
    }
    if parts.next().is_some() {
        return Err(invalid());
    }
    Ok(v)
}
fn target(p: Platform) -> Result<String> {
    let suffix = match p.os {
        Os::Linux if p.libc == Libc::Gnu => "unknown-linux-gnu",
        Os::Macos => "apple-darwin",
        Os::Windows if p.arch == Arch::X64 => "pc-windows-msvc",
        _ => return Err(Error::msg("No compatible wrapper release target")),
    };
    Ok(format!("{}-{suffix}", p.arch.rust_arch()))
}
// Older updaters enforce exact membership and would reject a bundle containing
// OpenMuse. Keep their original download name and select v2 for new releases.
fn bundle_name(p: Platform, ver: &str) -> Result<String> {
    let generation = if version(ver)? < [0, 6, 0] { "" } else { "v2-" };
    Ok(format!(
        "llm-harnesses-bundle-{generation}{}.tar.gz",
        target(p)?
    ))
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    prerelease: bool,
    draft: bool,
    assets: Vec<Asset>,
}
impl Release {
    fn stable(&self) -> Result<&str> {
        if self.prerelease || self.draft {
            return Err(Error::msg("Not a stable release"));
        }
        let v = self
            .tag_name
            .strip_prefix('v')
            .ok_or_else(|| Error::msg("Missing version tag"))?;
        version(v)?;
        Ok(v)
    }
    fn fetch(pin: Option<&str>, seconds: u64) -> Result<Self> {
        let endpoint = if let Some(v) = pin {
            version(v)?;
            format!("tags/v{v}")
        } else {
            "latest".into()
        };
        let url = format!("https://api.github.com/repos/{REPO}/releases/{endpoint}");
        let release: Self = serde_json::from_value(http_client::get_json(&url, None, seconds)?)?;
        let v = release.stable()?;
        if pin.is_some_and(|p| p != v) {
            return Err(Error::msg("Unexpected release tag"));
        }
        Ok(release)
    }
    fn bundle(&self, p: Platform) -> Result<(&Asset, &str)> {
        let name = bundle_name(p, self.stable()?)?;
        let asset = self
            .assets
            .iter()
            .find(|a| a.name == name && (1..=512 * 1024 * 1024).contains(&a.size))
            .ok_or_else(|| Error::msg(format!("Missing compatible release bundle {name}")))?;
        let digest = asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| Error::msg("Missing GitHub SHA-256 digest"))?;
        Ok((asset, digest))
    }
}
#[derive(Default, Deserialize, Serialize)]
struct Notice {
    checked: u64,
    notified: Option<String>,
}
impl Notice {
    fn due(&self, now: u64) -> bool {
        self.checked == 0 || self.checked > now || now - self.checked >= 86400
    }
    fn record(&mut self, latest: &str) -> Result<bool> {
        if version(latest)? <= version(VERSION)? || self.notified.as_deref() == Some(latest) {
            return Ok(false);
        }
        self.notified = Some(latest.into());
        Ok(true)
    }
}
fn quiet(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "catalog"
                | "list"
                | "status"
                | "doctor"
                | "config"
                | "self-update"
                | "self-rollback"
                | "--wrapper-version"
                | "--version"
                | "-V"
                | "--acp"
                | "acp"
                | "--orca-models-json"
                | "--print"
                | "-p"
                | "exec"
                | "--headless"
                | "--non-interactive"
                | "--output-format"
                | "--format"
                | "--quiet"
                | "-q"
        ) || a.contains("json")
            || a.starts_with("--output-format=")
            || a.starts_with("--format=")
    })
}
pub(crate) fn notice() -> Result<()> {
    if !io::stderr().is_terminal()
        || !io::stdout().is_terminal()
        || !io::stdin().is_terminal()
        || [
            "CI",
            "LLM_HARNESSES_NO_UPDATE_CHECK",
            "LLM_HARNESSES_DISABLE_UPDATE_CHECK",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
        || std::env::current_exe()?
            .file_stem()
            .is_some_and(|n| n == "vibe-acp")
        || quiet(&std::env::args().skip(1).collect::<Vec<_>>())
    {
        return Ok(());
    }
    let cache = HarnessPaths::resolve().cache_dir.join("wrappers");
    let _lock = FileLock::acquire(&cache.join("notice.lock"))?;
    let file = cache.join("notice.json");
    let mut state: Notice = fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let now = installer::now_secs() as u64;
    if !state.due(now) {
        return Ok(());
    }
    state.checked = now;
    platform::write_json_pretty(&file, &state, 0o600)?;
    let r = Release::fetch(None, 2)?;
    r.bundle(Platform::current()?)?;
    let latest = r.stable()?;
    if state.record(latest)? {
        platform::write_json_pretty(&file, &state, 0o600)?;
        eprintln!(
            "[notice] llm-harnesses {VERSION} → {latest} available. Run llm-harnesses self-update"
        );
    }
    Ok(())
}

fn names(p: Platform) -> BTreeSet<String> {
    BINS.iter().map(|n| p.exe_name(n)).collect()
}
fn recognized(path: &Path, os: Os) -> Result<bool> {
    if !path.try_exists()?
        || !path.symlink_metadata()?.is_file()
        || path.metadata()?.len() > 128 * 1024 * 1024
        || platform::verify_executable_magic(path, os).is_err()
    {
        return Ok(false);
    }
    let bytes = fs::read(path)?;
    let contains = |s: &str| bytes.windows(s.len()).any(|w| w == s.as_bytes());
    Ok(contains(MARK)
        || [
            "LLM_HARNESSES_ROOT",
            "LLM_HARNESS_HOME",
            "LLM_GATEWAY_URL",
            "LLM_CATALOG_FILE",
        ]
        .into_iter()
        .all(contains))
}
fn extract(path: &Path, stage: &Path, p: Platform, ver: &str) -> Result<()> {
    let mut expected = names(p);
    if version(ver)? < [0, 6, 0] {
        expected.remove(&p.exe_name("openmuse"));
    }
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(path)?));
    for entry in tar.entries()? {
        let mut e = entry?;
        let name = String::from_utf8(e.path_bytes().to_vec())
            .map_err(|_| Error::msg("Invalid asset name"))?;
        if !expected.remove(&name)
            || !e.header().entry_type().is_file()
            || e.size() > 128 * 1024 * 1024
        {
            return Err(Error::msg("Unexpected wrapper archive member"));
        }
        let dest = stage.join(name);
        let mut out = fs::File::create_new(&dest)?;
        if io::copy(&mut e, &mut out)? != e.size() {
            return Err(Error::msg("Truncated wrapper"));
        }
        drop(out);
        platform::chmod_executable(&dest)?;
        if !recognized(&dest, p.os)? {
            return Err(Error::msg("Invalid wrapper binary"));
        }
        let check = std::process::Command::new(&dest)
            .arg("--wrapper-version")
            .output()?;
        if !check.status.success()
            || String::from_utf8_lossy(&check.stdout).trim() != format!("{MARK}{ver}")
        {
            return Err(Error::msg("Wrapper release version mismatch"));
        }
    }
    if !expected.is_empty() {
        return Err(Error::msg("Incomplete wrapper bundle"));
    }
    Ok(())
}
#[derive(Serialize, Deserialize)]
struct CopyRecord {
    name: String,
    mirror: bool,
    old: String,
    new: String,
}
fn mirror_path(p: Platform) -> PathBuf {
    crate::paths::user_home_dir()
        .join(".opencode/bin")
        .join(p.exe_name("opencode"))
}
fn destination(dir: &Path, p: Platform, r: &CopyRecord) -> Result<PathBuf> {
    if !names(p).contains(&r.name) || (r.mirror && r.name != p.exe_name("opencode")) {
        return Err(Error::msg("Invalid rollback entry"));
    }
    Ok(if r.mirror {
        mirror_path(p)
    } else {
        dir.join(&r.name)
    })
}
fn replace(src: &Path, dest: &Path) -> Result<()> {
    #[cfg(windows)]
    if dest.canonicalize()? == std::env::current_exe()?.canonicalize()? {
        self_replace::self_replace(src)?;
        return Ok(());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dest.parent().unwrap())?;
    io::copy(&mut fs::File::open(src)?, &mut tmp)?;
    platform::chmod_executable(tmp.path())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest).map_err(|e| e.error)?;
    Ok(())
}
fn activate(
    dir: &Path,
    p: Platform,
    from: &Path,
    records: &[CopyRecord],
    reverse: bool,
) -> Result<()> {
    let mut changes = Vec::new();
    let undo = tempfile::tempdir_in(dir)?;
    for (index, r) in records.iter().enumerate() {
        let dest = destination(dir, p, r)?;
        let src = from.join(&r.name);
        let (before, after) = if reverse {
            (&r.new, &r.old)
        } else {
            (&r.old, &r.new)
        };
        if !recognized(&dest, p.os)?
            || !recognized(&src, p.os)?
            || installer::sha256_file(&dest)? != *before
            || installer::sha256_file(&src)? != *after
        {
            return Err(Error::msg(format!(
                "Wrapper changed or unrecognized: {}",
                r.name
            )));
        }
        let saved = undo.path().join(index.to_string());
        fs::copy(&dest, &saved)?;
        changes.push((dest, src, saved));
    }
    for (i, (dest, src, _)) in changes.iter().enumerate() {
        if let Err(err) = replace(src, dest) {
            for (prev, _, saved) in changes[..i].iter().rev() {
                if replace(saved, prev).is_err() {
                    return Err(Error::msg(format!(
                        "{err}. Recovery copies retained in {}",
                        undo.keep().display()
                    )));
                }
            }
            return Err(err);
        }
    }
    Ok(())
}
fn apply(dir: &Path, p: Platform, stage: &Path, state: &Path) -> Result<()> {
    let backup = tempfile::Builder::new()
        .prefix("previous-")
        .tempdir_in(state)?;
    let mut rows = vec![];
    for name in names(p) {
        let dest = dir.join(&name);
        // A pinned pre-OpenMuse archive has no replacement for that wrapper.
        if !stage.join(&name).is_file() || !recognized(&dest, p.os)? {
            continue;
        }
        let old = installer::sha256_file(&dest)?;
        let new = installer::sha256_file(&stage.join(&name))?;
        if old == new {
            continue;
        }
        fs::copy(&dest, backup.path().join(&name))?;
        if name == p.exe_name("opencode")
            && recognized(&mirror_path(p), p.os)?
            && installer::sha256_file(&mirror_path(p))? == old
        {
            rows.push(CopyRecord {
                name: name.clone(),
                mirror: true,
                old: old.clone(),
                new: new.clone(),
            });
        }
        rows.push(CopyRecord {
            name,
            mirror: false,
            old,
            new,
        });
    }
    if rows.is_empty() {
        println!("No installed wrappers need replacement.");
        return Ok(());
    }
    platform::write_json_pretty(&backup.path().join("manifest.json"), &rows, 0o600)?;
    let backup = backup.keep();
    let pointer = state.join("previous");
    let prior = fs::read_to_string(&pointer).ok();
    platform::atomic_write_str(
        &pointer,
        backup.file_name().unwrap().to_str().unwrap(),
        0o600,
    )?;
    if let Err(err) = activate(dir, p, stage, &rows, false) {
        if let Some(old) = prior {
            platform::atomic_write_str(&pointer, &old, 0o600)?
        } else {
            fs::remove_file(pointer)?
        }
        return Err(err);
    }
    println!(
        "Updated {} wrapper binaries. Use self-rollback to restore them.",
        rows.len()
    );
    Ok(())
}
fn rollback(dir: &Path, p: Platform, state: &Path) -> Result<()> {
    let pointer = state.join("previous");
    let name =
        fs::read_to_string(&pointer).map_err(|_| Error::msg("No previous wrapper installation"))?;
    if !name.starts_with("previous-") || name.contains(['/', '\\']) {
        return Err(Error::msg("Invalid backup name"));
    }
    let backup = state.join(name);
    let rows: Vec<CopyRecord> = serde_json::from_slice(&fs::read(backup.join("manifest.json"))?)?;
    activate(dir, p, &backup, &rows, true)?;
    fs::remove_file(pointer)?;
    println!("Restored {} wrapper binaries.", rows.len());
    Ok(())
}
fn verify(path: &Path, size: u64, digest: &str) -> Result<()> {
    if path.metadata()?.len() != size || installer::sha256_file(path)? != digest {
        return Err(Error::msg("Wrapper bundle size or SHA-256 mismatch"));
    }
    Ok(())
}
// Use the verified incoming umbrella binary so the new release supplies the
// browser pins. Never bootstrap an unrequested browser during a wrapper update.
fn refresh_browser(paths: &HarnessPaths, stage: &Path, p: Platform, ver: &str) -> Result<()> {
    if version(ver)? < [0, 5, 0]
        || !paths.playwright_home()?.join(".local/share/agent-playwright/managed.json").is_file()
    {
        return Ok(());
    }
    let status = std::process::Command::new(stage.join(p.exe_name("llm-harnesses")))
        .args(["update", "playwright"])
        .env("LLM_HARNESSES_NO_UPDATE_CHECK", "1")
        .status()?;
    if !status.success() {
        return Err(Error::msg(
            "Wrappers updated, but Playwright refresh failed. Retry with llm-harnesses update playwright.",
        ));
    }
    Ok(())
}

fn command(args: &[String]) -> Result<i32> {
    let p = Platform::current()?;
    if args[0] == "--wrapper-version" {
        println!("{MARK}{VERSION}");
        return Ok(0);
    }
    let exe = std::env::current_exe()?;
    let dir = exe.parent().unwrap();
    let state = dir.join(".llm-harnesses-updates");
    if args[0] == "self-rollback" {
        if args.len() != 1 {
            return Err(Error::msg("Usage: self-rollback"));
        }
        let _lock = FileLock::acquire(&state.join("update.lock"))?;
        rollback(dir, p, &state)?;
        return Ok(0);
    }
    let (check, pin) = match &args[1..] {
        [] => (false, None),
        [flag] if flag == "--check" => (true, None),
        [flag, v] if flag == "--version" => (false, Some(v.strip_prefix('v').unwrap_or(v))),
        _ => {
            return Err(Error::msg(
                "Usage: self-update [--check | --version VERSION]",
            ));
        }
    };
    let release = Release::fetch(pin, 10)?;
    let ver = release.stable()?;
    println!(
        "llm-harnesses {VERSION}, {} {ver}",
        if pin.is_some() {
            "requested"
        } else {
            "latest stable"
        }
    );
    if check || (pin.is_none() && version(ver)? < version(VERSION)?) {
        return Ok(0);
    }
    let (asset, digest) = release.bundle(p)?;
    let _lock = FileLock::acquire(&state.join("update.lock"))?;
    let url = format!(
        "https://github.com/{REPO}/releases/download/v{ver}/{}",
        asset.name
    );
    let file = state.join(format!("{digest}.tar.gz"));
    installer::download_resumable(&url, &file, Some(asset.size))?;
    if let Err(e) = verify(&file, asset.size, digest) {
        if file.metadata()?.len() >= asset.size {
            fs::remove_file(file)?
        }
        return Err(e);
    }
    let stage = tempfile::tempdir_in(&state)?;
    extract(&file, stage.path(), p, ver)?;
    apply(dir, p, stage.path(), &state)?;
    fs::remove_file(file)?;
    refresh_browser(&HarnessPaths::resolve(), stage.path(), p, ver)?;
    Ok(0)
}
pub(crate) fn run(f: impl FnOnce() -> Result<i32>) -> Result<i32> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if matches!(
        args.first().map(String::as_str),
        Some("self-update" | "self-rollback" | "--wrapper-version")
    ) {
        return command(&args);
    }
    let code = f()?;
    if code == 0 {
        let _ = notice();
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Run explicitly in CI after building the host wrappers. Use the real packager
    // and updater without consulting a live release or installing into a user home.
    #[test]
    #[ignore = "requires cargo build --workspace and Python 3.11 or newer"]
    fn standalone_install_update_and_rollback() {
        use crate::fixture::{FixtureConfig, FixtureServer};
        use std::process::Command;

        let p = Platform::current().unwrap();
        let host = target(p).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        // Cargo can place the test itself several levels below the deliverables.
        // Package the host binaries from the explicit build output directory.
        let binaries = std::env::var_os("LAUNCHER_TEST_BIN_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("target/debug"));
        fs::copy(repo.join("Cargo.toml"), tmp.path().join("Cargo.toml")).unwrap();
        let python = if cfg!(windows) { "python" } else { "python3" };
        assert!(
            Command::new(python)
                .current_dir(tmp.path())
                .arg("-I")
                .arg(repo.join("scripts/package-release.py"))
                .arg(&host)
                .arg(binaries)
                .status()
                .unwrap()
                .success()
        );
        let archive = tmp.path().join("dist").join(bundle_name(p, VERSION).unwrap());
        let stage = tempfile::tempdir_in(tmp.path()).unwrap();
        extract(&archive, stage.path(), p, VERSION).unwrap();

        let bin = tmp.path().join("user bin");
        let profile = tmp.path().join("portable home");
        let state = bin.join(".llm-harnesses-updates");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir(&profile).unwrap();
        let launcher = bin.join(p.exe_name("llm-harnesses"));
        let qwen = bin.join(p.exe_name("qwen"));
        fs::copy(stage.path().join(p.exe_name("llm-harnesses")), &launcher).unwrap();
        // The umbrella also handles catalog. Use it to simulate a different prior
        // wrapper while keeping both executable images intact on macOS.
        fs::copy(&launcher, &qwen).unwrap();
        let prior = installer::sha256_file(&qwen).unwrap();
        let next = installer::sha256_file(&stage.path().join(p.exe_name("qwen"))).unwrap();
        assert_ne!(prior, next);

        let run = |exe: &Path, args: &[&str]| {
            let mut cmd = Command::new(exe);
            cmd.current_dir(&profile)
                .env_clear()
                .env("HOME", &profile)
                .env("LLM_HARNESS_HOME", &profile)
                .env("LLM_HARNESSES_NO_UPDATE_CHECK", "1");
            #[cfg(windows)]
            cmd.env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
                .env("USERPROFILE", &profile);
            let output = cmd.args(args).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        run(&launcher, &["config", "init"]);
        run(&launcher, &["config", "show"]);
        let muse = stage.path().join(p.exe_name("openmuse"));
        let status = run(&muse, &["status"]);
        assert_eq!(run(&launcher, &["launch", "openmuse", "status"]), status);
        let row: serde_json::Value = serde_json::from_slice(&status).unwrap();
        assert_eq!(row["harness"], "openmuse");
        assert_eq!(row["installed"], false);
        let paths = HarnessPaths::from_root(&profile);
        assert!(paths.config_file().is_file());
        let endpoint = |model: &str, key: &str| {
            let mut fixture = FixtureConfig::openai(model, Some(key.into()));
            fixture.models_payload = Some(serde_json::json!({"data": [{"id": model}]}));
            FixtureServer::start(fixture).unwrap()
        };
        let first = endpoint("first", "one");
        let second = endpoint("second", "two");
        let config = format!(
            r#"default_endpoint = "alpha"
[endpoints.alpha]
base_url = "{}"
auth = {{ mode = "file", path = "first-key" }}
[endpoints.beta]
base_url = "{}"
auth = {{ mode = "file", path = "second-key" }}
"#,
            first.base_url(),
            second.base_url()
        );
        let home = paths.harness_home("qwencode");
        let saved = [
            (paths.config_file(), config.as_str()),
            (paths.config_dir.join("first-key"), "one"),
            (paths.config_dir.join("second-key"), "two"),
            (home.join("settings.json"), r#"{"theme":"dark"}"#),
            (home.join("session.json"), r#"{"id":"saved"}"#),
        ];
        for (path, contents) in &saved {
            platform::atomic_write_str(path, contents, 0o600).unwrap();
        }
        let check = |expected: &str| {
            assert_eq!(installer::sha256_file(&qwen).unwrap(), expected);
            let a = run(&launcher, &["catalog", "--refresh"]);
            let b = run(&qwen, &["catalog", "--refresh", "--endpoint", "beta"]);
            for (bytes, model) in [(a, "first"), (b, "second")] {
                let catalog: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(catalog["models"][0]["id"], model);
            }
            assert!(first.errors().is_empty() && second.errors().is_empty());
            for (path, contents) in &saved {
                assert_eq!(fs::read_to_string(path).unwrap(), *contents);
            }
        };
        check(&prior);
        apply(&bin, p, stage.path(), &state).unwrap();
        check(&next);
        run(&launcher, &["self-rollback"]);
        check(&prior);
    }

    #[test]
    fn wrapper_updates_leave_absent_browsers_and_old_releases_alone() {
        let dir = tempfile::tempdir().unwrap();
        let paths = HarnessPaths::from_root(dir.path());
        let p = Platform::current().unwrap();
        refresh_browser(&paths, dir.path(), p, "0.5.0").unwrap();
        let state = paths.playwright_home().unwrap().join(".local/share/agent-playwright");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("managed.json"), "{}").unwrap();
        refresh_browser(&paths, dir.path(), p, "0.4.1").unwrap();
        // A managed install must try to run the incoming launcher, absent in this fixture.
        assert!(refresh_browser(&paths, dir.path(), p, "0.5.0").is_err());
    }

    #[test]
    fn checks_once_per_day_and_notices_once_per_release() {
        let mut n = Notice::default();
        assert!(n.due(100));
        n.checked = 100;
        assert!(!n.due(86499));
        assert!(n.due(86500));
        assert!(!n.record(VERSION).unwrap());
        assert!(n.record("99.10.0").unwrap());
        assert!(!n.record("99.10.0").unwrap());
        assert!(n.record("99.11.0").unwrap());
        assert!(version("0.10.0").unwrap() > version("0.9.0").unwrap());
        for v in [
            "v1.0.0",
            "4.5",
            "01.0.0",
            "1.1.2-rc.1",
            "1.2.3/path",
            "latest",
        ] {
            assert!(version(v).is_err())
        }
        for flag in [
            "--orca-models-json",
            "--acp",
            "--output-format=stream-json",
            "catalog",
            "-p",
            "self-update",
        ] {
            assert!(quiet(&[flag.into()]))
        }
        assert!(!quiet(&["help".into()]));
    }
    #[test]
    fn releases_must_be_stable_and_hash_verified() {
        let p = Platform::current().unwrap();
        let mut r = Release {
            tag_name: "v1.2.3".into(),
            prerelease: true,
            draft: false,
            assets: vec![],
        };
        assert!(r.stable().is_err());
        r.prerelease = false;
        r.draft = true;
        assert!(r.stable().is_err());
        r.draft = false;
        assert_eq!(r.stable().unwrap(), "1.2.3");
        assert!(r.bundle(p).is_err());
        assert_eq!(
            bundle_name(p, "0.5.1").unwrap(),
            format!("llm-harnesses-bundle-{}.tar.gz", target(p).unwrap())
        );
        assert_eq!(
            bundle_name(p, "0.6.0").unwrap(),
            format!("llm-harnesses-bundle-v2-{}.tar.gz", target(p).unwrap())
        );
        r.assets.push(Asset {
            name: bundle_name(p, "1.2.3").unwrap(),
            size: 2,
            digest: None,
        });
        assert!(r.bundle(p).is_err());
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("asset");
        fs::write(&file, b"hi").unwrap();
        let hash = installer::sha256_file(&file).unwrap();
        r.assets[0].digest = Some(format!("sha256:{hash}"));
        verify(&file, 2, r.bundle(p).unwrap().1).unwrap();
        assert!(verify(&file, 1, &hash).is_err());
        fs::write(&file, b"no").unwrap();
        assert!(verify(&file, 2, &hash).is_err());
    }
    #[test]
    fn rollback_preserves_unrelated_binaries_and_refuses_drift() {
        let p = Platform::current().unwrap();
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        let stage = dir.join("stage");
        fs::create_dir(&stage).unwrap();
        let state = dir.join("history");
        fs::create_dir(&state).unwrap();
        let wrapper = dir.join(p.exe_name("qwen"));
        let other = dir.join(p.exe_name("pi"));
        let mut old = match p.os {
            Os::Linux => b"\x7fELF".to_vec(),
            Os::Windows => b"MZ00".to_vec(),
            Os::Macos => vec![0xcf, 0xfa, 0xed, 0xfe],
        };
        old.extend_from_slice(MARK.as_bytes());
        let mut new = old.clone();
        new.push(1);
        fs::write(&wrapper, &old).unwrap();
        fs::write(&other, b"foreign").unwrap();
        fs::write(stage.join(p.exe_name("qwen")), &new).unwrap();
        apply(dir, p, &stage, &state).unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"foreign");
        assert_eq!(fs::read(&wrapper).unwrap(), new);
        fs::write(&wrapper, b"drift").unwrap();
        assert!(rollback(dir, p, &state).is_err());
        assert_eq!(fs::read(&wrapper).unwrap(), b"drift");
        fs::write(&wrapper, &new).unwrap();
        rollback(dir, p, &state).unwrap();
        assert_eq!(fs::read(&wrapper).unwrap(), old);
        assert!(!dir.join(p.exe_name("qwencode")).exists());
    }
    #[test]
    fn reject_links_and_unknown_archive_members() {
        let p = Platform::current().unwrap();
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("archive");
        for (kind, name) in [
            (tar::EntryType::Symlink, p.exe_name("qwen")),
            (tar::EntryType::Regular, "unknown".into()),
        ] {
            let out = flate2::write::GzEncoder::new(
                fs::File::create(&file).unwrap(),
                flate2::Compression::fast(),
            );
            let mut tar = tar::Builder::new(out);
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(kind);
            h.set_size(0);
            h.set_mode(0o755);
            tar.append_data(&mut h, name, io::empty()).unwrap();
            tar.into_inner().unwrap().finish().unwrap();
            assert!(extract(&file, t.path(), p, VERSION).is_err());
        }
    }
}
