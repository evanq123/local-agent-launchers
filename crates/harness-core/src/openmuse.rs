//! Install the native Muse Code binary from Meta's public stable channel.

use crate::{
    Error, Result,
    config::WorkspaceConfig,
    http_client,
    installer::{self, Receipt},
    paths::HarnessPaths,
    platform::{self, Arch, FileLock, Os, Platform},
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const HARNESS: &str = "openmuse";
const CHANNEL: &str = "https://api.meta.ai/muse-code/channels/muse-stable";
const DOWNLOAD: &str = "https://lookaside.facebook.com/lookaside/muse/download/";

#[derive(Deserialize)]
struct Channel {
    channel: String,
    state: String,
    version: String,
    manifest_url: String,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    checksum_algorithm: String,
    artifacts: BTreeMap<String, Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    url: String,
    size: u64,
    checksum: String,
}

fn release_url(version: &str, file: &str) -> String {
    format!("{DOWNLOAD}?channel=muse&version={version}&file={file}")
}

impl Channel {
    // Match the complete URLs, including the channel, version and filenames.
    // Neither response can redirect the installer to a different download.
    fn manifest_url(&self) -> Result<&str> {
        if self.channel != "muse-stable"
            || self.state != "public"
            || self.version.is_empty()
            || !self
                .version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            || self.manifest_url != release_url(&self.version, "manifest.json")
        {
            return Err(Error::msg("Invalid Muse stable channel or manifest URL"));
        }
        Ok(&self.manifest_url)
    }

    fn artifact(&self, mut manifest: Manifest, p: Platform) -> Result<Artifact> {
        if manifest.version != self.version || manifest.checksum_algorithm != "sha256" {
            return Err(Error::msg(
                "Unexpected Muse manifest version or checksum algorithm",
            ));
        }
        let arch = match p.arch {
            Arch::X64 => "x86",
            Arch::Arm64 => "aarch64",
        };
        let os = match p.os {
            Os::Macos => "macos",
            Os::Linux => "linux",
            Os::Windows => "windows",
        };
        let key = format!("{arch}_{os}");
        let file = p.exe_name(&format!("muse-{arch}-{os}"));
        let mut asset = manifest
            .artifacts
            .remove(&key)
            .ok_or_else(|| Error::msg(format!("Missing Muse artifact for {key}")))?;
        if asset.url != release_url(&self.version, &file)
            || !(1..=1024 * 1024 * 1024).contains(&asset.size)
            || asset.checksum.len() != 64
            || !asset.checksum.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::msg("Invalid Muse download URL, size or SHA-256"));
        }
        asset.checksum.make_ascii_lowercase();
        Ok(asset)
    }
}

impl Artifact {
    fn verify(&self, path: &Path, os: Os) -> Result<()> {
        let meta = path.symlink_metadata()?;
        if !meta.is_file()
            || meta.len() != self.size
            || installer::sha256_file(path)? != self.checksum
        {
            return Err(Error::msg("Muse size or SHA-256 mismatch"));
        }
        platform::verify_executable_magic(path, os)
    }
}

/// Only use a managed installation or an explicitly selected absolute executable.
pub fn resolve_binary(paths: &HarnessPaths) -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("OPENMUSE_BIN") {
        return override_binary(PathBuf::from(path));
    }
    Ok(std::path::absolute(installer::current_binary(
        &paths.install_root(HARNESS),
        HARNESS,
    )?)?)
}

fn override_binary(path: PathBuf) -> Result<PathBuf> {
    if !path.is_absolute() || !platform::is_executable_file(&path) {
        return Err(Error::msg(
            "OPENMUSE_BIN must be an absolute path to an executable file",
        ));
    }
    Ok(path)
}

fn check_version(binary: &Path, expected: &str) -> Result<()> {
    // Never let the candidate see a user's client profile, project or API credentials.
    let home = tempfile::tempdir()?;
    let mut cmd = Command::new(binary);
    cmd.env_clear()
        .current_dir(home.path())
        .env("MUSE_NO_AUTO_UPDATE", "1")
        .env("MUSE_LOGIN", "0")
        .env("DO_NOT_TRACK", "1")
        .arg("--version");
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
    ] {
        cmd.env(key, home.path());
    }
    #[cfg(windows)]
    if let Some(system) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", system);
    }
    let output = cmd.output()?;
    // The stable channel identifies the build in parentheses after the short version.
    if !output.status.success()
        || !String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .any(|s| s.trim_matches(['(', ')']) == expected)
    {
        return Err(Error::msg("Muse candidate failed --version check"));
    }
    Ok(())
}

pub fn install(paths: &HarnessPaths, _cfg: &WorkspaceConfig) -> Result<()> {
    let _lock = FileLock::acquire(&paths.lock_file("install-openmuse"))?;
    let p = Platform::current()?;
    let channel: Channel = serde_json::from_value(http_client::get_json(CHANNEL, None, 30)?)?;
    let manifest = http_client::get_json(channel.manifest_url()?, None, 30)?;
    let asset = channel.artifact(serde_json::from_value(manifest)?, p)?;
    install_asset(paths, p, channel, asset)
}

fn install_asset(
    paths: &HarnessPaths,
    p: Platform,
    channel: Channel,
    asset: Artifact,
) -> Result<()> {
    let root = std::path::absolute(paths.install_root(HARNESS))?;
    let binary = p.exe_name("muse");
    if let Some(receipt) = installer::current_receipt(&root)
        && receipt.version == channel.version
        && receipt.binary == binary
        && receipt.sha256.as_ref() == Some(&asset.checksum)
        && let Ok(current) = installer::current_binary(&root, HARNESS)
        && platform::is_executable_file(&current)
        && asset.verify(&current, p.os).is_ok()
    {
        println!("OpenMuse already includes {}", channel.version);
        return Ok(());
    }

    println!("Downloading Muse {}...", channel.version);
    platform::ensure_private_dir(&root)?;
    let partial = root.join(format!("{}.part", asset.checksum));
    if partial.is_symlink() {
        return Err(Error::msg("Refusing a symlink at the Muse download path"));
    }
    installer::download_resumable_with_agent(&asset.url, &partial, Some(asset.size), || {
        http_client::api_agent(1800)
    })?;
    if let Err(err) = asset.verify(&partial, p.os) {
        fs::remove_file(&partial)?;
        return Err(err);
    }
    let stage = tempfile::tempdir_in(&root)?;
    let target = stage.path().join(&binary);
    fs::rename(partial, &target)?;
    platform::chmod_executable(&target)?;
    check_version(&target, &channel.version)?;
    let receipt = Receipt {
        version: channel.version,
        tag: Some(channel.channel),
        source: Some(asset.url),
        sha256: Some(asset.checksum),
        binary,
        installed_at: installer::now_secs(),
        validation: Some("sha256-native-version-check".into()),
        ..Default::default()
    };
    installer::activate(&root, stage.path(), &receipt)?;
    let _ = stage.keep();
    println!("OpenMuse {} verified and activated", receipt.version);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    fn channel() -> Channel {
        Channel {
            channel: "muse-stable".into(),
            state: "public".into(),
            version: "1.2.3-R100.1".into(),
            manifest_url: release_url("1.2.3-R100.1", "manifest.json"),
        }
    }

    fn manifest(key: &str, file: &str) -> Manifest {
        serde_json::from_value(json!({
            "version": channel().version,
            "checksum_algorithm": "sha256",
            "artifacts": { (key): {
                "url": release_url(&channel().version, file),
                "checksum": "ab".repeat(32),
                "size": 512
            }}
        }))
        .unwrap()
    }

    #[test]
    fn selects_only_native_artifacts_for_all_six_platforms() {
        let channel = channel();
        channel.manifest_url().unwrap();
        for (os, arch, key, file) in [
            (Os::Linux, Arch::X64, "x86_linux", "muse-x86-linux"),
            (
                Os::Linux,
                Arch::Arm64,
                "aarch64_linux",
                "muse-aarch64-linux",
            ),
            (Os::Macos, Arch::X64, "x86_macos", "muse-x86-macos"),
            (
                Os::Macos,
                Arch::Arm64,
                "aarch64_macos",
                "muse-aarch64-macos",
            ),
            (
                Os::Windows,
                Arch::X64,
                "x86_windows",
                "muse-x86-windows.exe",
            ),
            (
                Os::Windows,
                Arch::Arm64,
                "aarch64_windows",
                "muse-aarch64-windows.exe",
            ),
        ] {
            let p = Platform {
                os,
                arch,
                ..Platform::current().unwrap()
            };
            assert!(channel.artifact(manifest(key, file), p).is_ok());
            assert!(channel.artifact(manifest(key, "muse.pkg"), p).is_err());
            assert!(
                channel
                    .artifact(manifest("universal_macos_pkg", "muse.pkg"), p)
                    .is_err()
            );
        }
    }

    #[test]
    fn rejects_untrusted_metadata_before_downloading() {
        let mut ch = channel();
        ch.manifest_url = ch
            .manifest_url
            .replace("facebook.com", "facebook.com.invalid");
        assert!(ch.manifest_url().is_err());
        ch.version = "1&file=other".into();
        ch.manifest_url = release_url(&ch.version, "manifest.json");
        assert!(ch.manifest_url().is_err());
        let p = Platform {
            os: Os::Linux,
            arch: Arch::X64,
            ..Platform::current().unwrap()
        };
        for change in 0..6 {
            let mut m = manifest("x86_linux", "muse-x86-linux");
            let a = m.artifacts.get_mut("x86_linux").unwrap();
            match change {
                0 => m.version.push('0'),
                1 => m.checksum_algorithm = "md5".into(),
                2 => a.checksum = "z".repeat(64),
                3 => a.size = 0,
                4 => a.size = u64::MAX,
                _ => a.url = a.url.replace("https://", "http://"),
            }
            assert!(channel().artifact(m, p).is_err());
        }
    }

    #[test]
    fn override_requires_an_absolute_executable_file() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(override_binary(exe.clone()).unwrap(), exe);
        assert!(override_binary(exe.file_name().unwrap().into()).is_err());
        assert!(override_binary(exe.parent().unwrap().into()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn probe_requires_the_expected_build_and_uses_a_disposable_profile() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("muse");
        fs::write(&script, r#"#!/bin/sh
test "$1" = "--version" && test "$HOME" = "$XDG_CONFIG_HOME" && test "$MUSE_NO_AUTO_UPDATE" = 1 || exit 1
echo 'Muse Code 1.2.3 (1.2.3-R100.1)'
"#).unwrap();
        platform::chmod_executable(&script).unwrap();
        check_version(&script, "1.2.3-R100.1").unwrap();
        assert!(check_version(&script, "1.2.3-R100").is_err());
    }

    #[test]
    fn partial_download_resumes_but_rejects_redirects() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("download.part");
        fs::write(&part, b"abc").unwrap();
        for redirect in [true, false] {
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/file", server.local_addr().unwrap());
            let responder = std::thread::spawn(move || {
                let (mut socket, _) = server.accept().unwrap();
                let headers = BufReader::new(&socket)
                    .lines()
                    .map_while(std::result::Result::ok)
                    .take_while(|s| !s.is_empty())
                    .collect::<Vec<_>>();
                assert!(
                    headers
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case("Range: bytes=3-"))
                );
                let response = if redirect {
                    "HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n"
                } else {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Length: 3\r\n\r\ndef"
                };
                socket.write_all(response.as_bytes()).unwrap();
            });
            let result = installer::download_resumable_with_agent(&url, &part, Some(6), || {
                http_client::api_agent(3)
            });
            responder.join().unwrap();
            if redirect {
                assert!(result.unwrap_err().to_string().contains("302"));
                assert_eq!(fs::read(&part).unwrap(), b"abc");
            } else {
                result.unwrap();
                assert_eq!(fs::read(&part).unwrap(), b"abcdef");
            }
        }
    }

    #[test]
    fn corrupt_or_non_native_downloads_leave_the_active_installation_intact() {
        let home = tempfile::tempdir().unwrap();
        let paths = HarnessPaths::from_root(home.path());
        let root = paths.install_root(HARNESS);
        let old = installer::create_stage_dir(&root).unwrap();
        fs::write(old.join("previous"), "existing installation").unwrap();
        installer::activate(
            &root,
            &old,
            &Receipt {
                version: "1".into(),
                binary: "previous".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let bytes = b"not a native executable";
        for checksum in ["ab".repeat(32), format!("{:x}", Sha256::digest(bytes))] {
            let part = root.join(format!("{checksum}.part"));
            fs::write(&part, bytes).unwrap();
            let asset = Artifact {
                checksum,
                size: bytes.len() as u64,
                url: "invalid".into(),
            };
            assert!(install_asset(&paths, Platform::current().unwrap(), channel(), asset).is_err());
            assert!(!part.exists());
            assert_eq!(
                installer::current_binary(&root, HARNESS).unwrap(),
                old.join("previous")
            );
            assert!(installer::read_state(&root).previous.is_none());
        }
    }
}
