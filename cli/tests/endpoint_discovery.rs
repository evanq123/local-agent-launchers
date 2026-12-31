//! CLI discovery with a fresh profile and no installed clients or API credentials.
use harness_core::fixture::{FixtureConfig, FixtureServer};
use harness_core::paths::HarnessPaths;
use serde_json::{Value, json};
use std::fs;
use std::process::{Command, Output};

fn server(status: u16) -> FixtureServer {
    let mut config = FixtureConfig::openai("fixture", None);
    config.models_status = status;
    FixtureServer::start(config).unwrap()
}

fn run(paths: &HarnessPaths, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-harnesses"));
    cmd.env_clear()
        .env("LLM_HARNESS_HOME", paths.config_dir.parent().unwrap());
    #[cfg(windows)]
    cmd.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    cmd.args(args).output().unwrap()
}

fn setup(paths: &HarnessPaths, base: &str) {
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_file(),format!(
        "[endpoints.local]\nbase_url='{base}'\nauth={{mode='none'}}\ncatalog_file='published.json'\n[endpoints.local.compat]\nexclude_models=['blocked-*']\n"
    )).unwrap();
}
fn publish(paths: &HarnessPaths, base: &str) {
    fs::write(paths.config_dir.join("published.json"),json!({"gateway_url":base,"models":[
        {"id":"visible"},{"id":"offline","available":false},{"id":"stale","stale":true},{"id":"embedding","kind":"embedding"}
    ]}).to_string()).unwrap();
}
fn response(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn error(out: Output) -> String {
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn refresh_fails_after_disconnect_but_browsing_retains_last_good_result() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let srv = server(200);
    setup(&paths, &srv.base_url());
    let live = response(run(&paths, &["catalog", "--refresh"]));
    assert_eq!(live["source"], "live");
    assert_eq!(live["gateway_status"], "ready");
    assert_eq!(srv.all_requests().len(), 1);
    drop(srv);
    for args in [
        vec!["catalog", "--refresh"],
        vec!["omp", "catalog", "--refresh"],
    ] {
        assert!(error(run(&paths, &args)).contains("Cannot reach API"));
    }
    let offline = response(run(&paths, &["catalog"]));
    assert_eq!(offline["source"], "cache");
    assert_eq!(offline["gateway_status"], "cached");
    assert_eq!(offline["models"], live["models"]);
    assert_eq!(offline["updated_at"], live["updated_at"]);
}

#[test]
fn http_errors_are_not_live_successes_or_missing_discovery() {
    for (status, message) in [
        (401, "Authentication failed"),
        (403, "Access denied"),
        (429, "HTTP 429"),
        (503, "HTTP 503"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let paths = HarnessPaths::from_root(tmp.path());
        let srv = server(status);
        setup(&paths, &srv.base_url());
        publish(&paths, &srv.base_url());
        for args in [
            vec!["catalog", "--refresh"],
            vec![
                "opencode",
                "--router-catalog",
                "manual",
                "--allow-unknown-model",
                "--refresh",
            ],
        ] {
            let err = error(run(&paths, &args));
            assert!(err.contains(message), "{err}");
            assert!(!err.contains("--allow-unknown-model"));
        }
        let saved = response(run(&paths, &["catalog"]));
        assert_eq!(saved["source"], "file");
        assert_eq!(saved["gateway_status"], "published");
    }
}

#[test]
fn unsupported_listing_allows_only_explicit_unrestricted_launches() {
    for status in [404, 405, 501] {
        let tmp = tempfile::tempdir().unwrap();
        let paths = HarnessPaths::from_root(tmp.path());
        let srv = server(status);
        setup(&paths, &srv.base_url());
        let base = ["opencode", "--router-catalog", "manual"];
        assert!(error(run(&paths, &base)).contains("unsupported"));
        let manual = |id| {
            run(
                &paths,
                &["opencode", "--router-catalog", id, "--allow-unknown-model"],
            )
        };
        let doc = response(manual("manual"));
        assert_eq!(doc["source"], "explicit");
        assert_eq!(doc["gateway_status"], "unverified");
        assert_eq!(doc["models"][0]["id"], "manual");
        assert_ne!(doc["models"][0]["fast_mode"], true);
        assert!(error(manual("blocked-one")).contains("excluded"));
        assert!(!paths.cache_dir.join("catalogs").exists());
        assert!(error(run(&paths, &["catalog", "--refresh"])).contains("unsupported"));
        publish(&paths, &srv.base_url());
        for id in ["offline", "stale", "embedding"] {
            assert!(error(manual(id)).contains("unavailable"));
        }
        assert_eq!(response(run(&paths, &base))["models"][0]["id"], "visible");
        let nested = response(run(&paths, &["opencode", "--router-catalog"]));
        assert_eq!(nested["models"][0]["id"], "visible");
        assert_eq!(nested["source"], "file");
    }
}

#[test]
fn invalid_listing_is_not_an_unsupported_route() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let mut config = FixtureConfig::openai("fixture", None);
    config.models_payload = Some(json!({"error":"invalid"}));
    let srv = FixtureServer::start(config).unwrap();
    setup(&paths, &srv.base_url());
    let err = error(run(
        &paths,
        &[
            "opencode",
            "--router-catalog",
            "manual",
            "--allow-unknown-model",
        ],
    ));
    assert!(err.contains("invalid payload"), "{err}");
}

#[test]
fn omitted_denials_are_not_synthesized_on_a_successful_refresh() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let srv = server(200);
    setup(&paths, &srv.base_url());
    publish(&paths, &srv.base_url());
    for id in ["offline", "stale", "embedding"] {
        let err = error(run(
            &paths,
            &[
                "opencode",
                "--router-catalog",
                id,
                "--allow-unknown-model",
                "--refresh",
            ],
        ));
        assert!(err.contains("unavailable"), "{err}");
    }
}

#[test]
fn manual_models_never_enable_fast_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let srv = server(404);
    setup(&paths, &srv.base_url());
    for harness in ["openclaude", "opencodex"] {
        for acp in [true, false] {
            let mut args = vec![harness];
            if acp {
                args.push("--acp");
            }
            args.extend(["--model", "manual", "--allow-unknown-model", "--fast"]);
            let err = error(run(&paths, &args));
            assert!(err.contains("fast_mode"), "{err}");
        }
    }
}

#[cfg(unix)]
#[test]
fn an_explicit_model_reaches_the_client_without_a_listing() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let srv = server(404);
    setup(&paths, &srv.base_url());
    for harness in [
        "openclaude",
        "opencodex",
        "omp",
        "hermes",
        "opencode",
        "vibe",
    ] {
        let install = paths.install_root(harness);
        let dir = install.join("fixture");
        fs::create_dir_all(&dir).unwrap();
        fs::write(install.join("state.json"), r#"{"current":"fixture"}"#).unwrap();
        fs::write(
            dir.join("receipt.json"),
            r#"{"version":"1","binary":"fixture"}"#,
        )
        .unwrap();
        let script = dir.join("fixture");
        fs::write(&script, "#!/bin/sh\necho client-started\n").unwrap();
        harness_core::platform::chmod_executable(&script).unwrap();
        let blocked = run(&paths, &[harness, "--model", "manual"]);
        assert!(error(blocked).contains("unsupported"), "{harness}");
        let launch = run(
            &paths,
            &[harness, "--model", "manual", "--allow-unknown-model"],
        );
        assert!(
            launch.status.success(),
            "{} {}",
            harness,
            String::from_utf8_lossy(&launch.stderr)
        );
        assert!(String::from_utf8_lossy(&launch.stdout).contains("client-started"));
    }
}
