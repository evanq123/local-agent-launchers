use std::fs;

use harness_core::cloud::{CloudConfig, CloudMode, CloudPolicy};
use harness_core::config::{EndpointConfig, ModelDefaults};
use harness_core::discovery::ModelInfo;
use harness_core::paths::HarnessPaths;
use omp_harness::{configure, native_selection};

#[test]
fn omp_configures_isolated_home_and_toggles_offline_with_cloud_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("omp");
    let m = ModelInfo::synthetic("qwen3:32b", &ModelDefaults::default(), &[]);
    let ep = EndpointConfig {
        headers: [("X-Workload".into(), "interactive".into())].into(),
        name: "ollama".into(),
        base_url: "http://127.0.0.1:11434/v1".into(),
        ..Default::default()
    };

    configure(&home, std::slice::from_ref(&m), Some("qwen3:32b"), &ep, &CloudPolicy::default()).unwrap();
    assert_eq!(native_selection(&home).as_deref(), Some("qwen3:32b"));
    let local_cfg = fs::read_to_string(home.join("config.yml")).unwrap();
    assert!(local_cfg.contains("offline: true"));
    let models: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&fs::read_to_string(home.join("models.yml")).unwrap()).unwrap();
    assert_eq!(
        models["providers"]["llm"]["headers"]["X-Workload"],
        "interactive"
    );

    let cloud = CloudPolicy::resolve(
        &CloudConfig {
            mode: CloudMode::Allowlist,
            providers: vec!["openai".into()],
            ..Default::default()
        },
        None,
        &[],
    );
    configure(&home, &[m], Some("qwen3:32b"), &ep, &cloud).unwrap();
    let cloud_cfg = fs::read_to_string(home.join("config.yml")).unwrap();
    assert!(cloud_cfg.contains("offline: false"));
}

#[test]
fn orca_picker_uses_the_catalog_without_an_omp_install_or_config_writes() {
    use serde_json::{Value, json};
    use std::process::Command;

    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("omp");
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(paths.config_file(), r#"
[endpoints.local]
catalog_file = "models.json"
auth = { mode = "none" }
[endpoints.local.compat]
exclude_models = ["hidden-*"]
"#).unwrap();
    let saved = "modelRoles:\n  default: llm/vendor/b:off\n";
    fs::write(home.join("config.yml"), saved).unwrap();
    let picker = |models: Value| {
        fs::write(paths.config_dir.join("models.json"), json!({"models": models}).to_string()).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_omp"))
            .env_clear()
            .env("LLM_HARNESS_HOME", tmp.path())
            .arg("--orca-models-json")
            .output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let result = picker(json!([
        {"id":"a"}, {"id":"vendor/b"}, {"id":"hidden-x"},
        {"id":"offline","available":false}, {"id":"embed","kind":"embedding"}
    ]));
    assert_eq!(result["selected"], "llm/vendor/b");
    assert_eq!(result["models"].as_array().unwrap().len(), 2);
    assert_eq!(result["models"][0]["id"], "llm/a");
    assert_eq!(picker(json!([])), json!({"selected":"","models":[]}));
    assert_eq!(fs::read_to_string(home.join("config.yml")).unwrap(), saved);
    assert!(!home.join("models.yml").exists());
}

#[test]
fn omp_checks_roles_and_providers_before_writing_and_retains_allowed_profiles() {
    let home = tempfile::tempdir().unwrap();
    let catalog = home.path().join("models.yml");
    let settings = home.path().join("config.yml");
    let allow = CloudPolicy::resolve(&CloudConfig {
        mode: CloudMode::Allowlist,
        providers: vec!["openai".into()],
        ..Default::default()
    }, None, &[]);
    let local = CloudPolicy::default();
    let model = ModelInfo::synthetic("local", &ModelDefaults::default(), &[]);
    let run = |policy| configure(home.path(), std::slice::from_ref(&model), Some("local"), &EndpointConfig::default(), policy);
    let saved = "providers:\n  openai:\n    custom: true\nkeep: 42\n";
    let prefs = "setupVersion: 3\nmodelRoles:\n  default: openai/example\n  task: llm/local\nstartup:\n  keep: true\n";
    for (policy, raw, options) in [
        (&local, saved, "{}"),
        (&local, "{}", prefs),
        (&allow, saved, "retry: {fallbackChains: {default: [llm/local, anthropic/other]}}"),
        (&allow, "providers: {anthropic: {}}", prefs),
        (&allow, saved, "modelRoles: {task: 'openai/example,anthropic/other'}"),
        (&allow, saved, "modelRoles: {task: [openai/example, anthropic/other]}"),
        (&allow, "providers: {llm: {baseUrl: existing}}", prefs),
        (&allow, "invalid: [", prefs),
        (&allow, saved, "invalid: ["),
        (&allow, saved, "models: 7"),
    ] {
        fs::write(&catalog, raw).unwrap();
        fs::write(&settings, options).unwrap();
        assert!(run(policy).is_err());
        assert_eq!(fs::read_to_string(&catalog).unwrap(), raw);
        assert_eq!(fs::read_to_string(&settings).unwrap(), options);
    }
    fs::write(&catalog, saved).unwrap();
    fs::write(&settings, prefs).unwrap();
    run(&allow).unwrap();
    let providers: serde_yaml_ng::Value = serde_yaml_ng::from_slice(&fs::read(catalog).unwrap()).unwrap();
    let config: serde_yaml_ng::Value = serde_yaml_ng::from_slice(&fs::read(settings).unwrap()).unwrap();
    assert_eq!(providers["providers"]["openai"]["custom"], true);
    assert_eq!(providers["keep"], 42);
    assert_eq!(config["modelRoles"]["default"], "openai/example");
    assert_eq!(config["modelRoles"]["task"], "llm/local");
    assert_eq!(config["startup"]["keep"], true);
    assert_eq!(config["setupVersion"], 3);
}

#[test]
fn native_defaults_delegate_without_gateway_discovery_or_local_effort() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("omp");
    let root = paths.install_root("omp");
    let stage = root.join("stub");
    fs::create_dir_all(&stage).unwrap();
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::create_dir_all(&home).unwrap();
    // This test executable accepts --list on all platforms, but rejects
    // unexpected --model/--thinking overrides. No native client is needed.
    fs::write(root.join("state.json"), r#"{"current":"stub"}"#).unwrap();
    fs::write(stage.join("receipt.json"), serde_json::json!({
        "version":"stub", "binary":std::env::current_exe().unwrap()
    }).to_string()).unwrap();
    fs::write(paths.config_file(), r#"
[endpoints.local]
auth = {mode="env", var="MISSING_GATEWAY_KEY"}
"#).unwrap();
    let saved = "providers:\n  openai: {custom: true}\n  llm: {apiKey: LLM_GATEWAY_API_KEY, baseUrl: 'https://old.example/v1'}\n";
    fs::write(home.join("models.yml"), saved).unwrap();
    let launch = |args: &[&str]| std::process::Command::new(env!("CARGO_BIN_EXE_omp"))
        .env_clear()
        .env("LLM_HARNESS_HOME", tmp.path())
        .args(["--allow-cloud", "openai", "--effort", "default", "--list"])
        .args(args)
        .output().unwrap();
    for role in ["openai/example", "[openai/example, llm/fallback]", "'llm/local,openai/example'"] {
        let text = format!("modelRoles:\n  default: {role}\n");
        fs::write(home.join("config.yml"), &text).unwrap();
        let out = launch(&[]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("native_defaults_delegate"));
        assert_eq!(fs::read_to_string(home.join("models.yml")).unwrap(), saved);
        let cfg = fs::read_to_string(home.join("config.yml")).unwrap();
        for args in [&["--model", "llm/explicit"][..], &["--pick-model"]] {
            let out = launch(args);
            assert!(!out.status.success());
            assert!(String::from_utf8_lossy(&out.stderr).contains("MISSING_GATEWAY_KEY"));
            assert_eq!(fs::read_to_string(home.join("models.yml")).unwrap(), saved);
            assert_eq!(fs::read_to_string(home.join("config.yml")).unwrap(), cfg);
        }
    }
    let denied = "modelRoles:\n  default: anthropic/example\n";
    fs::write(home.join("config.yml"), denied).unwrap();
    let out = launch(&[]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cloud policy"));
    assert_eq!(fs::read_to_string(home.join("config.yml")).unwrap(), denied);
}
