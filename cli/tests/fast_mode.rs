//! Exercise the actual wrapper dispatch without installed clients or a gateway.
use harness_core::fixture::{FixtureConfig, FixtureServer};
use harness_core::paths::HarnessPaths;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn run(root: &Path, harness: &str, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-harnesses"));
    cmd.env_clear();
    #[cfg(windows)]
    cmd.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    cmd.env("LLM_HARNESS_HOME", root)
        .env("LLM_HARNESS_NODE", root.join("missing-node"))
        .arg(harness)
        .args(args)
        .output()
        .unwrap()
}

fn successful(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn fixture(root: &Path) -> FixtureServer {
    let mut config = FixtureConfig::openai("normal", None);
    let rows = json!([
        {"id":"normal", "reasoning":{"options":{"none":{},"high":{}}}},
        {"id":"quick", "fast_mode":true},
        {"id":"disabled", "fast_mode":false},
        {"id":"invalid", "fast_mode":"true"},
        {"id":"duplicate", "fast_mode":true},
        {"id":"duplicate", "catalog_visible":false},
        {"id":"stale", "stale":true, "fast_mode":true},
        {"id":"offline", "available":false, "fast_mode":true},
        {"id":"vector", "kind":"embedding", "fast_mode":true}
    ]);
    let mut live = rows.clone();
    // The published catalog supplies the capability for a plain HTTP listing.
    live[1].as_object_mut().unwrap().remove("fast_mode");
    config.models_payload = Some(json!({"data":live}));
    let server = FixtureServer::start(config).unwrap();
    let paths = HarnessPaths::from_root(root);
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(
        paths.config_file(),
        format!(
            "[endpoints.local]\nbase_url = \"{}\"\ncatalog_file = \"models.json\"\nauth = {{mode = \"none\"}}",
            server.base_url()
        ),
    ).unwrap();
    fs::write(
        paths.config_dir.join("models.json"),
        json!({"gateway_url":server.base_url(), "models":rows}).to_string(),
    )
    .unwrap();
    server
}

#[test]
fn only_supported_pickers_emit_an_explicit_boolean_opt_in() {
    let tmp = tempfile::tempdir().unwrap();
    let server = fixture(tmp.path());
    for harness in ["openclaude", "opencodex", "vibe"] {
        let out = successful(run(tmp.path(), harness, &["--orca-models-json"]));
        let payload: Value = serde_json::from_str(&out).unwrap();
        let rows = payload["models"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        for row in rows {
            if row["id"] == "quick" && harness != "vibe" {
                assert_eq!(row["fast_mode"], true);
            } else {
                assert!(row.get("fast_mode").is_none(), "{row}");
            }
        }
        assert!(payload.get("fast_mode").is_none());
        assert!(payload.get("capabilities").is_none());
    }
    assert!(server.all_requests().is_empty());
}

#[test]
fn terminal_wrappers_advertise_flags_without_rewriting_native_model_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let server = fixture(tmp.path());
    for (harness, id) in [
        ("dsh", r#"["llm","normal"]"#),
        ("opencode", "llm/normal"),
        ("opencode2", "llm/normal"),
    ] {
        let out = successful(run(tmp.path(), harness, &["--orca-models-json"]));
        let payload: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            payload["capabilities"],
            json!({"terminal_launch": {"model":true, "effort":true}})
        );
        assert!(
            payload["models"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == id)
        );
    }
    let out = run(tmp.path(), "opencode", &["--effort", "high"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--effort requires --model"));
    assert!(server.all_requests().is_empty());
}

#[test]
fn invalid_requests_fail_before_client_setup_including_acp() {
    let tmp = tempfile::tempdir().unwrap();
    let _server = fixture(tmp.path());
    let paths = HarnessPaths::from_root(tmp.path());
    for harness in ["openclaude", "opencodex"] {
        for acp in [true, false] {
            let check = |args: &[&str], expected: &str| {
                let mut all = if acp { vec!["--acp"] } else { vec![] };
                all.extend_from_slice(args);
                let out = run(tmp.path(), harness, &all);
                let err = String::from_utf8_lossy(&out.stderr);
                assert!(
                    !out.status.success() && err.contains(expected),
                    "{all:?} {err}"
                );
            };
            for id in [
                "normal",
                "disabled",
                "invalid",
                "duplicate",
                "unknown",
                "QUICK",
            ] {
                check(
                    &["--fast", "--allow-unknown-model", "--model", id],
                    "--fast",
                );
            }
            for id in ["offline", "stale", "vector"] {
                check(
                    &["--fast", "--allow-unknown-model", "--model", id],
                    "unavailable",
                );
            }
            check(&["--effort", "FaSt"], "--fast");
            check(&["--effort=fast"], "--effort none");
            check(&["--fast=false"], "takes no value");
            check(
                &["--model", "quick", "--fast", "--effort", "invalid"],
                "Unsupported reasoning",
            );
            assert!(!paths.harness_home(harness).exists());
            assert!(!paths.acp_install_root(harness).exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn terminal_overrides_are_per_launch_and_preserve_explicit_effort() {
    use harness_core::platform::chmod_executable;
    let tmp = tempfile::tempdir().unwrap();
    let _server = fixture(tmp.path());
    let paths = HarnessPaths::from_root(tmp.path());
    for harness in ["openclaude", "opencodex"] {
        let install = paths.install_root(harness);
        let dir = install.join("fixture");
        fs::create_dir_all(&dir).unwrap();
        fs::write(install.join("state.json"), r#"{"current":"fixture"}"#).unwrap();
        fs::write(
            dir.join("receipt.json"),
            r#"{"version":"1","binary":"print-args"}"#,
        )
        .unwrap();
        let script = dir.join("print-args");
        fs::write(&script, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        chmod_executable(&script).unwrap();
        let launch = |args: &[&str]| successful(run(tmp.path(), harness, args));
        let out = launch(&["--model=quick", "--effort", "high", "--fast", "prompt"]);
        let home = paths.harness_home(harness);
        assert!(out.contains("--model\nquick\n"));
        assert!(!out.lines().any(|s| s == "--fast"));
        let speed = if harness == "openclaude" {
            assert!(out.contains("--effort\nhigh\n"));
            assert!(
                !fs::read_to_string(home.join("settings.json"))
                    .unwrap()
                    .contains("fastMode")
            );
            "--fast-mode\non\n"
        } else {
            assert!(out.contains("-c\nmodel_reasoning_effort=\"high\"\n"));
            assert!(
                !fs::read_to_string(home.join("config.toml"))
                    .unwrap()
                    .contains("service_tier")
            );
            let catalog: Value =
                serde_json::from_slice(&fs::read(home.join("models.json")).unwrap()).unwrap();
            let models = catalog["models"].as_array().unwrap();
            let quick = models.iter().find(|m| m["slug"] == "quick").unwrap();
            assert_eq!(quick["service_tiers"][0]["id"], "priority");
            assert!(models.iter().any(|m| m["slug"] == "normal"));
            assert!(models.iter().filter(|m| m["slug"] != "quick").all(|m| m.get("service_tiers").is_none()));
            "-c\nservice_tier=\"fast\"\n"
        };
        assert!(out.contains(speed), "{out}");
        if harness == "openclaude" {
            let custom = launch(&["--fast", "--effort", "high", "--settings", "custom.json"]);
            assert!(custom.contains(speed) && custom.contains("--settings\ncustom.json\n"));
            assert_eq!(custom.matches("--settings").count(), 1);
        }
        let speed_only = launch(&["--fast", "prompt"]);
        assert!(speed_only.contains(speed) && !speed_only.contains("effort"));
        let normal = launch(&["--model", "normal", "--", "--fast"]);
        assert!(!normal.contains(speed) && normal.ends_with("--\n--fast\n"));
    }
}
