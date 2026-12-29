use std::collections::BTreeMap;
use std::fs;

use harness_core::cloud::{CloudConfig, CloudMode, CloudPolicy};
use harness_core::config::EndpointConfig;
use harness_core::paths::HarnessPaths;
use opencode_harness::{build_env, configure, ensure_router_plugin};

#[test]
fn opencode2_isolates_xdg_home_and_honors_cloud_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("opencode");
    let plugin_dir = ensure_router_plugin(&paths).unwrap();
    let cfg_file = configure(&home, &plugin_dir, None).unwrap();

    assert!(cfg_file.starts_with(&home));
    let ep = EndpointConfig {
        headers: [("X-Workload".into(), "interactive".into())].into(),
        name: "ollama".into(),
        base_url: "http://127.0.0.1:11434/v1".into(),
        ..Default::default()
    };

    let cloud = CloudPolicy::resolve(
        &CloudConfig {
            mode: CloudMode::Allowlist,
            providers: vec!["anthropic".into(), "openrouter".into()],
            ..Default::default()
        },
        None,
        &[],
    );
    let env = build_env(
        &BTreeMap::from([
            ("ANTHROPIC_API_KEY".into(), "sk-ant".into()),
            ("OPENAI_API_KEY".into(), "sk-oai".into()),
        ]),
        &home,
        &cfg_file,
        &ep,
        "local-no-key",
        &cloud,
        &paths,
        None,
    )
    .unwrap();

    assert_eq!(env["XDG_CONFIG_HOME"], home.join("config").display().to_string());
    assert!(env.contains_key("ANTHROPIC_API_KEY"));
    let headers: serde_json::Value =
        serde_json::from_str(&env["OPENCODE_HARNESS_HEADERS"]).unwrap();
    assert_eq!(headers["X-Workload"], "interactive");
    assert_eq!(env["LLM_ENDPOINT"], ep.name);
    assert_eq!(env["LLM_GATEWAY_URL"], ep.base_url);
    assert!(!env.contains_key("OPENAI_API_KEY"));
    let policy: serde_json::Value =
        serde_json::from_str(&env["OPENCODE_HARNESS_CLOUD_POLICY"]).unwrap();
    assert_eq!(policy["mode"], "allowlist");
    assert!(policy["allowed"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "anthropic"));

    let js = fs::read_to_string(plugin_dir.join("index.mjs")).unwrap();
    assert!(js.contains("OPENCODE_HARNESS_CLOUD_POLICY"));
    assert!(!js.contains(".runtime/credentials/gateway/client-key"));
}

#[test]
fn plugin_uri_escapes_reserved_characters_and_unicode() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("plugin #1 % λ");
    fs::create_dir(&dir).unwrap();
    let uri = opencode_harness::file_uri(&fs::canonicalize(&dir).unwrap()).unwrap();
    assert!(uri.starts_with("file:///"));
    assert!(uri.ends_with("/plugin%20%231%20%25%20%CE%BB"), "{uri}");
    assert!(!uri.contains('?'));
}

#[cfg(windows)]
#[test]
fn plugin_uri_handles_verbatim_drive_and_network_paths() {
    use opencode_harness::file_uri;
    use std::path::Path;
    assert_eq!(
        file_uri(Path::new(r"\\?\C:\Plugins\router-v2")).unwrap(),
        "file:///C:/Plugins/router-v2"
    );
    for path in [r"\\server\share\router-v2", r"\\?\UNC\server\share\router-v2"] {
        assert_eq!(file_uri(Path::new(path)).unwrap(), "file://server/share/router-v2");
    }
}

#[test]
fn plugin_registers_headers_on_the_provider_itself() {
    let Some(node) = harness_core::platform::which("node") else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let plugin = ensure_router_plugin(&HarnessPaths::from_root(tmp.path())).unwrap();
    fs::write(
        plugin.join("catalog.json"),
        r#"{"gateway_status":"ready","gateway_url":"https://example.com/v1","models":[]}"#,
    )
    .unwrap();
    let out = std::process::Command::new(node)
        .current_dir(plugin)
        .env_remove("LLM_GATEWAY_API_KEY")
        .env("LLM_GATEWAY_URL", "https://example.com/v1")
        .env(
            "OPENCODE_HARNESS_HEADERS",
            r#"{"X-Workload":"interactive"}"#,
        )
        .args([
            "--input-type=module",
            "-e",
            r#"
            import router from './index.mjs'
            import assert from 'node:assert/strict'
            let info
            await router.setup({
              options: {catalogFile: 'catalog.json'},
              provider: {transform: fn => fn({list: () => [], add: v => {info = v.info}})}
            })
            assert.deepEqual(info.headers, {'X-Workload': 'interactive'})
            assert.equal(info.settings.headers, undefined)
            info = undefined
            process.env.LLM_GATEWAY_URL = 'https://example.com/another-tenant'
            await router.setup({
              options: {catalogFile: 'catalog.json'},
              provider: {transform: fn => fn({list: () => [], add: v => {info = v.info}})}
            })
            assert.equal(info, undefined)
        "#,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn opencode_preserves_custom_plugins_and_incompatible_config() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("opencode.json");
    let plugin = tmp.path().join("local-router");
    for contents in ["{", r#"{"plugins":{"custom":true}}"#] {
        fs::write(&file, contents).unwrap();
        assert!(configure(tmp.path(), &plugin, None).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), contents);
    }
    fs::write(&file, r#"{"plugins":["file:///custom/router-v2"]}"#).unwrap();
    configure(tmp.path(), &plugin, None).unwrap();
    configure(tmp.path(), &plugin, None).unwrap();
    let config: serde_json::Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(config["plugins"][0], "file:///custom/router-v2");
    assert_eq!(config["plugins"].as_array().unwrap().len(), 2);
}
