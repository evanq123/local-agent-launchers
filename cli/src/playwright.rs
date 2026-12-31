//! Install the pinned browser tool without relying on a system Node, npm or browser.
use harness_core::{
    Error, Result, installer,
    paths::HarnessPaths,
    platform::{self, Arch, FileLock, Libc, Os, Platform},
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

macro_rules! embedded {
    ($file:literal) => {
        include_str!(concat!("../../tools/playwright/", $file))
    };
}

const SCRIPTS: &[(&str, &str)] = &[
    ("launch.cjs", embedded!("launch.cjs")),
    ("install.cjs", embedded!("install.cjs")),
    ("smoke.cjs", embedded!("smoke.cjs")),
    ("SKILL.md", embedded!("SKILL.md")),
    ("package.json", embedded!("package.json")),
    ("package-lock.json", embedded!("package-lock.json")),
];

fn target(p: Platform) -> Option<(&'static str, &'static str, &'static str)> {
    match (p.os, p.arch) {
        (Os::Linux, Arch::X64) if p.libc == Libc::Gnu => Some(("linux-x64", "linux64", "linux")),
        (Os::Macos, Arch::Arm64) => Some(("darwin-arm64", "mac-arm64", "mac-arm64")),
        (Os::Windows, Arch::X64) => Some(("win-x64", "win64", "win64")),
        _ => None,
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| Error::msg(format!("Missing Playwright pin: {key}")))
}

fn fetch(cache: &Path, name: &str, url: &str, hash: &str) -> Result<PathBuf> {
    let file = cache.join(name);
    let validate = || -> Result<()> {
        if hash.starts_with("sha512-") {
            installer::verify_sri(&file, hash)
        } else if installer::sha256_file(&file)? == hash {
            Ok(())
        } else {
            Err(Error::msg(format!("SHA-256 mismatch for {name}")))
        }
    };
    if file.is_file() && validate().is_ok() {
        return Ok(file);
    }
    eprintln!("Downloading {name}");
    installer::download_resumable(url, &file, None)?;
    if let Err(e) = validate() {
        fs::remove_file(file)?;
        return Err(e);
    }
    Ok(file)
}

// Only copy the runtime and license. Node distributions also contain npm and symlinks.
fn unpack_node(file: &Path, prefix: &str, root: &Path, windows: bool) -> Result<()> {
    if windows {
        let mut archive =
            zip::ZipArchive::new(fs::File::open(file)?).map_err(|e| Error::msg(e.to_string()))?;
        for name in ["node.exe", "LICENSE"] {
            let mut entry = archive
                .by_name(&format!("{prefix}/{name}"))
                .map_err(|e| Error::msg(e.to_string()))?;
            std::io::copy(&mut entry, &mut fs::File::create_new(root.join(name))?)?;
        }
    } else {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(file)?));
        for entry in archive.entries()? {
            let mut entry = entry?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let path = entry.path()?;
            let name = if path == Path::new(prefix).join("bin/node") {
                "node"
            } else if path == Path::new(prefix).join("LICENSE") {
                "LICENSE"
            } else {
                continue;
            };
            std::io::copy(&mut entry, &mut fs::File::create_new(root.join(name))?)?;
        }
        platform::chmod_executable(&root.join("node"))?;
    }
    Ok(())
}

fn modules(cache: &Path, root: &Path) -> Result<()> {
    let lock: Value = serde_json::from_str(embedded!("package-lock.json"))?;
    for name in [
        "@playwright/cli",
        "@playwright/mcp",
        "playwright",
        "playwright-core",
    ] {
        let dest = format!("node_modules/{name}");
        let package = &lock["packages"][&dest];
        let url = field(package, "resolved")?;
        let key = format!(
            "{}-{}.tgz",
            name.replace('/', "-"),
            field(package, "version")?
        );
        let file = fetch(cache, &key, url, field(package, "integrity")?)?;
        let tmp = tempfile::tempdir_in(root)?;
        installer::extract_tar_gz(&file, tmp.path())?;
        let dest = root.join(dest);
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::rename(tmp.path().join("package"), dest)?;
    }
    Ok(())
}

pub fn install(paths: &HarnessPaths, bulk: bool) -> Result<i32> {
    let p = Platform::current()?;
    let Some((platform, chrome, ffmpeg)) = target(p) else {
        if bulk {
            eprintln!("Skipping Playwright on this platform.");
            return Ok(0);
        }
        return Err(Error::msg(
            "Playwright supports Linux x64 (glibc), macOS arm64 and Windows x64",
        ));
    };
    let home = paths.playwright_home()?;
    let _lock = FileLock::acquire(&home.join(".local/share/agent-playwright/install.lock"))?;
    let pins: Value = serde_json::from_str(embedded!("pins.json"))?;
    let cache = std::path::absolute(paths.cache_dir.join("playwright"))?;
    platform::ensure_private_dir(&cache)?;
    let tmp = tempfile::tempdir_in(&cache)?;
    let root = tmp.path().join("kit");
    fs::create_dir(&root)?;
    let raw = |name: &str, url: String| {
        let hash = field(&pins["sha256"], name)?;
        // Browser archive names are reused across versions.
        fetch(&cache, &format!("{hash}-{name}"), &url, hash)
    };
    let version = field(&pins, "node")?;
    let prefix = format!("node-v{version}-{platform}");
    let windows = p.os == Os::Windows;
    let name = format!("{prefix}.{}", if windows { "zip" } else { "tar.gz" });
    let file = raw(&name, format!("https://nodejs.org/dist/v{version}/{name}"))?;
    unpack_node(&file, &prefix, &root, windows)?;
    let browser = field(&pins, "chrome")?;
    let shell = format!("chrome-headless-shell-{chrome}");
    let file = raw(
        &format!("{chrome}.zip"),
        format!("https://cdn.playwright.dev/builds/cft/{browser}/{chrome}/{shell}.zip"),
    )?;
    let browsers = root.join("browsers");
    installer::extract_zip(&file, &browsers)?;
    fs::rename(browsers.join(shell), browsers.join("shell"))?;
    platform::chmod_executable(
        &browsers
            .join("shell")
            .join(p.exe_name("chrome-headless-shell")),
    )?;
    let rev = field(&pins, "ffmpeg")?;
    let name = format!("ffmpeg-{ffmpeg}.zip");
    let file = raw(
        &name,
        format!(
            "https://cdn.playwright.dev/dbazure/download/playwright/builds/ffmpeg/{rev}/{name}"
        ),
    )?;
    installer::extract_zip(&file, &browsers.join(format!("ffmpeg-{rev}")))?;
    modules(&cache, &root)?;
    for &(name, data) in SCRIPTS {
        fs::write(root.join(name), data)?;
    }
    let mut cmd = Command::new(root.join(p.exe_name("node")));
    cmd.current_dir(&root)
        .arg("install.cjs")
        .arg("--launcher")
        .arg(&home)
        .arg(std::path::absolute(paths.harness_home("openclaude"))?);
    if paths.isolated_homes {
        for harness in ["opencodex", "openmuse"] {
            cmd.arg(std::path::absolute(paths.harness_home(harness))?);
        }
    }
    if !cmd
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .status()?
        .success()
    {
        return Err(Error::msg("Playwright installation failed"));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_browsers_have_complete_pins() {
        let pins: Value = serde_json::from_str(embedded!("pins.json")).unwrap();
        let node = field(&pins, "node").unwrap();
        for (os, arch) in [
            (Os::Linux, Arch::X64),
            (Os::Macos, Arch::Arm64),
            (Os::Windows, Arch::X64),
        ] {
            let (name, browser, ffmpeg) = target(Platform {
                os,
                arch,
                libc: Libc::Gnu,
                avx2: false,
            })
            .unwrap();
            let ext = if os == Os::Windows { "zip" } else { "tar.gz" };
            for k in [
                format!("node-v{node}-{name}.{ext}"),
                format!("{browser}.zip"),
                format!("ffmpeg-{ffmpeg}.zip"),
            ] {
                let hash = field(&pins["sha256"], &k).unwrap();
                assert!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
        assert!(
            target(Platform {
                os: Os::Linux,
                arch: Arch::Arm64,
                libc: Libc::Gnu,
                avx2: false
            })
            .is_none()
        );
    }

    #[test]
    fn cached_downloads_are_verified_without_network_or_local_tools() {
        let cache = tempfile::tempdir().unwrap();
        let file = cache.path().join("runtime");
        fs::write(&file, b"fixture").unwrap();
        let expected = installer::sha256_file(&file).unwrap();
        assert_eq!(
            fetch(cache.path(), "runtime", "invalid:", &expected).unwrap(),
            file
        );
        fs::write(&file, b"damaged").unwrap();
        assert!(fetch(cache.path(), "runtime", "invalid:", &expected).is_err());
    }
}
