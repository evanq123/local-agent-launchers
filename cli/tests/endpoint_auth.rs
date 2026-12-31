//! Real launcher discovery against disposable loopback endpoints, no client installations.
use harness_core::config::{AuthConfig, EndpointConfig, WorkspaceConfig};
use harness_core::fixture::{FixtureConfig, FixtureServer};
use harness_core::paths::HarnessPaths;
use harness_core::platform::atomic_write_str;
use harness_core::privacy::build_private_env;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

fn catalog(root: &Path, harness: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-harnesses"));
    cmd.env_clear()
        .env("LLM_HARNESS_HOME", root)
        .args([harness, "catalog", "--refresh"]);
    // Winsock needs the system directory even for a numeric loopback address.
    // Do not inherit the rest of the runner's environment or any profile keys.
    #[cfg(windows)]
    cmd.env(
        "SystemRoot",
        std::env::var_os("SystemRoot").expect("Windows SystemRoot"),
    );
    cmd
}

fn check(cmd: &mut Command, server: &FixtureServer, bearer: Option<&str>) {
    let start = server.all_requests().len();
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = server.all_requests();
    assert!(requests.len() > start);
    for req in &requests[start..] {
        assert_eq!(req.headers.get("authorization").map(String::as_str), bearer);
    }
}

#[test]
fn changing_url_never_forwards_inherited_or_saved_credentials() {
    let root = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(root.path());
    let server = FixtureServer::start(FixtureConfig::openai("fixture", None)).unwrap();
    let url = server.base_url();
    let key = paths.config_dir.join("gateway-key");
    atomic_write_str(&key, "fixture-saved", 0o600).unwrap();
    for harness in [
        "openclaude",
        "opencodex",
        "openmuse",
        "opencode",
        "pi",
        "omp",
        "vibe",
        "dsh",
        "hermes",
        "qwencode",
    ] {
        check(
            catalog(root.path(), harness).args(["--base-url", &url]),
            &server,
            None,
        );
        check(
            catalog(root.path(), harness)
                .env("LLM_GATEWAY_URL", &url)
                .env("LLM_GATEWAY_API_KEY", "fixture-inherited")
                .env("LLM_API_KEY", "fixture-alias")
                .env("LLM_GATEWAY_KEY_FILE", &key),
            &server,
            None,
        );
    }
    check(
        catalog(root.path(), "pi")
            .env("LLM_BASE_URL", &url)
            .env("LLM_GATEWAY_KEY_FILE", &key)
            .env("DEST_KEY", "fixture-chosen")
            .args(["--api-key-env", "DEST_KEY"]),
        &server,
        Some("Bearer fixture-chosen"),
    );
}

#[test]
fn automatic_keys_stay_with_the_default_and_never_override_explicit_profiles() {
    let root = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(root.path());
    let server = FixtureServer::start(FixtureConfig::openai("fixture", None)).unwrap();
    let url = server.base_url();
    let key = paths.config_dir.join("gateway-key");
    atomic_write_str(&key, "fixture-saved", 0o600).unwrap();
    atomic_write_str(&paths.config_dir.join("other-key"), "fixture-file", 0o600).unwrap();
    let config = format!(
        r#"
        default_endpoint = "primary"
        [endpoints.primary]
        base_url = "{url}/"
        [endpoints.secondary]
        base_url = "{url}"
        [endpoints.keyless]
        base_url = "{url}"
        auth = {{ mode = "none" }}
        [endpoints.from_env]
        base_url = "{url}"
        auth = {{ mode = "env", var = "PRIVATE_ENDPOINT_KEY" }}
        [endpoints.from_file]
        base_url = "{url}"
        auth = {{ mode = "file", path = "other-key" }}
        "#
    );
    atomic_write_str(&paths.config_file(), &config, 0o600).unwrap();
    check(
        catalog(root.path(), "pi").env("LLM_BASE_URL", &url),
        &server,
        Some("Bearer fixture-saved"),
    );
    for (profile, expected) in [
        ("secondary", None),
        ("keyless", None),
        ("from_env", Some("Bearer fixture-profile")),
        ("from_file", Some("Bearer fixture-file")),
    ] {
        check(
            catalog(root.path(), "pi")
                .env("LLM_ENDPOINT", profile)
                .env("LLM_API_KEY", "fixture-alias")
                .env("LLM_GATEWAY_KEY_FILE", &key)
                .env("PRIVATE_ENDPOINT_KEY", "fixture-profile"),
            &server,
            expected,
        );
    }
}

#[test]
fn a_nested_router_reuses_only_the_key_for_its_exact_destination() {
    let root = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(root.path());
    let cfg = WorkspaceConfig::load(&paths).unwrap();
    let a = FixtureServer::start(FixtureConfig::openai("first", None)).unwrap();
    let b = FixtureServer::start(FixtureConfig::openai("second", None)).unwrap();
    let ep = EndpointConfig {
        base_url: a.base_url(),
        auth: AuthConfig::Env {
            var: "DEST_KEY".into(),
        },
        ..Default::default()
    };
    let policy = cfg.launch_policy("opencode", &["all".into()], &ep);
    let vars = BTreeMap::from([
        ("LLM_GATEWAY_API_KEY".into(), "fixture-old".into()),
        ("LLM_GATEWAY_KEY_FILE".into(), "not-a-real-file".into()),
        ("llm_api_key".into(), "fixture-alias".into()),
        ("DEST_KEY".into(), "fixture-current".into()),
    ]);
    let mut child = build_private_env("opencode", &vars, &policy, &paths, &[]).unwrap();
    assert!(vars.keys().all(|k| !child.contains_key(k)));
    child.insert("LLM_GATEWAY_API_KEY".into(), "fixture-current".into());
    child.insert("LLM_GATEWAY_URL".into(), a.base_url());
    child.insert("LLM_ENDPOINT".into(), "local".into());
    check(
        catalog(root.path(), "opencode").envs(&child),
        &a,
        Some("Bearer fixture-current"),
    );
    check(
        catalog(root.path(), "opencode")
            .envs(&child)
            .env("LLM_GATEWAY_URL", b.base_url()),
        &b,
        None,
    );
    check(catalog(root.path(), "pi").envs(&child), &a, None);
    atomic_write_str(
        &paths.config_file(),
        &format!(
            "[endpoints.local]\nbase_url='{}'\nanthropic_base_url='{}'",
            a.base_url(),
            b.base_url()
        ),
        0o600,
    )
    .unwrap();
    check(catalog(root.path(), "opencode").envs(&child), &a, None);
}
