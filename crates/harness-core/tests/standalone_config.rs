//! Configuration and credentials must be independent of the launcher source checkout.

use std::process::Command;

use harness_core::auth::resolve_auth;
use harness_core::config::{
    AuthConfig, EndpointConfig, MetadataMode, ModelDefaults, WorkspaceConfig,
};
use harness_core::discovery::discover_catalog;
use harness_core::fixture::{FixtureConfig, FixtureServer};
use harness_core::paths::HarnessPaths;
use harness_core::platform::atomic_write_str;
use serde_json::json;

#[test]
fn portable_home_ignores_old_checkout_and_resolves_relative_paths_from_config() {
    // Run the assertions in their own process to avoid sharing environment changes
    // with other tests or picking up a developer's real credentials.
    if std::env::var_os("HARNESS_CONFIG_TEST_CHILD").is_none() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        atomic_write_str(
            &checkout.join("config/gateway.local.json"),
            r#"{"gateway_url":"https://legacy.invalid/v1","catalog_file":"models.json"}"#,
            0o600,
        )
        .unwrap();
        for name in [
            ".runtime/credentials/gateway/client-key",
            "key",
            "models.json",
        ] {
            atomic_write_str(&checkout.join(name), "old", 0o600).unwrap();
        }

        let home = root.path().join("portable");
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--nocapture",
                "--exact",
                "portable_home_ignores_old_checkout_and_resolves_relative_paths_from_config",
            ])
            .stdout(std::process::Stdio::null())
            .env_clear()
            .env("HARNESS_CONFIG_TEST_CHILD", "empty")
            .env("LLM_HARNESS_HOME", &home)
            .env("LLM_HARNESSES_ROOT", &checkout)
            .current_dir(checkout);
        #[cfg(windows)]
        child.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
        assert!(child.status().unwrap().success());

        atomic_write_str(&home.join("config/gateway-key"), "configured", 0o600).unwrap();
        atomic_write_str(&home.join("config/key"), "named", 0o600).unwrap();
        child.env("HARNESS_CONFIG_TEST_CHILD", "configured");
        assert!(child.status().unwrap().success());
        return;
    }

    let paths = HarnessPaths::resolve();
    assert!(paths.isolated_homes);
    let cfg = WorkspaceConfig::load(&paths).unwrap();
    let ep = cfg.resolve_endpoint("pi", None, None, None, None).unwrap();
    assert_eq!(ep.base_url, EndpointConfig::default().base_url);
    assert_eq!(ep.catalog_file, None);
    for name in ["key", "models.json"] {
        assert_eq!(paths.resolve_path(name), paths.config_dir.join(name));
    }
    let explicit = EndpointConfig {
        auth: AuthConfig::File { path: "key".into() },
        ..Default::default()
    };
    if std::env::var("HARNESS_CONFIG_TEST_CHILD").unwrap() == "empty" {
        assert!(resolve_auth(&ep, &paths).unwrap().is_keyless());
        assert!(resolve_auth(&explicit, &paths).is_err());
        return;
    }
    let key = paths.config_dir.join("gateway-key");
    assert_eq!(paths.resolve_path(key.to_str().unwrap()), key);
    assert_eq!(
        resolve_auth(&ep, &paths).unwrap().client_key(),
        "configured"
    );
    assert_eq!(
        resolve_auth(&explicit, &paths).unwrap().client_key(),
        "named"
    );
}

#[test]
fn extra_metadata_requests_require_a_known_mode_and_a_matching_profile_url() {
    for (name, mode) in [
        ("none", MetadataMode::None),
        ("litellm", MetadataMode::Litellm),
        ("llamacpp", MetadataMode::LlamaCpp),
        ("all", MetadataMode::All),
    ] {
        let cfg: WorkspaceConfig = toml::from_str(&format!(
            "[endpoints.test]\nbase_url='https://example.invalid/v1'\nmetadata='{name}'"
        ))
        .unwrap();
        let resolve = |url| {
            cfg.resolve_endpoint("pi", Some("test"), Some(url), None, None)
                .unwrap()
        };
        let same = resolve("https://example.invalid/v1/");
        assert_eq!(same.metadata, mode);
        assert_eq!(serde_json::to_value(&same).unwrap()["metadata"], name);
        assert_eq!(
            resolve("https://example.invalid/v2").metadata,
            MetadataMode::None
        );
        assert_eq!(
            resolve("https://other.invalid/v1").metadata,
            MetadataMode::None
        );
    }
    let plain: EndpointConfig = toml::from_str("").unwrap();
    assert_eq!(plain.metadata, MetadataMode::None);
    assert!(toml::from_str::<EndpointConfig>("metadata='typo'").is_err());
    for example in [
        WorkspaceConfig::sample_toml(),
        include_str!("../../../examples/config.example.toml"),
    ] {
        let cfg: WorkspaceConfig = toml::from_str(example).unwrap();
        assert_eq!(
            cfg.endpoints[&cfg.default_endpoint].metadata,
            MetadataMode::None
        );
    }
}

#[test]
fn discovery_only_calls_the_enabled_metadata_routes() {
    let defaults = ModelDefaults::default();
    for (metadata, litellm, llama) in [
        (MetadataMode::None, false, false),
        (MetadataMode::Litellm, true, false),
        (MetadataMode::LlamaCpp, false, true),
        (MetadataMode::All, true, true),
    ] {
        let mut fixture = FixtureConfig::openai("chat", None);
        fixture.models_payload = Some(json!({"data":[{"id":"chat"}]}));
        fixture.metadata.insert(
            "/v1/model/info".into(),
            json!({"data":[{"model_name":"chat","model_info":{"max_output_tokens":2048}}]}),
        );
        fixture.metadata.insert(
            "/props".into(),
            json!({"default_generation_settings":{"n_ctx":32768}}),
        );
        let server = FixtureServer::start(fixture).unwrap();
        let home = tempfile::tempdir().unwrap();
        let paths = HarnessPaths::from_root(home.path());
        let ep = EndpointConfig {
            base_url: server.base_url(),
            auth: AuthConfig::None,
            metadata,
            ..Default::default()
        };
        let auth = resolve_auth(&ep, &paths).unwrap();
        let catalog = discover_catalog(&ep, &auth, &defaults, &[], &paths, true).unwrap();
        let chat = &catalog.models[0];
        assert_eq!(chat.max_output_tokens == 2048, litellm);
        assert_eq!(chat.context_window == 32768, llama);

        let extra: Vec<_> = server
            .all_requests()
            .into_iter()
            .map(|r| r.path)
            .filter(|path| path != "/v1/models")
            .collect();
        assert_eq!(extra.len(), usize::from(litellm) + usize::from(llama));
        assert_eq!(extra.iter().any(|path| path == "/v1/model/info"), litellm);
        assert_eq!(extra.iter().any(|path| path == "/props"), llama);
    }
}
