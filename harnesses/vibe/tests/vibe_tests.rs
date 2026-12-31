use std::fs;

use harness_core::cloud::{CloudConfig, CloudMode, CloudPolicy};
use harness_core::config::{EndpointConfig, ModelDefaults};
use harness_core::discovery::ModelInfo;
use harness_core::paths::HarnessPaths;
use vibe_harness::{configure, native_selection};

#[test]
fn vibe_preserves_user_prefs_and_gates_mistral_cloud_by_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("vibe");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        "enable_mcp = true\nenable_auto_approve = false\ncustom_user_flag = \"keep-me\"\n",
    )
    .unwrap();

    let m = ModelInfo::synthetic("devstral-local", &ModelDefaults::default(), &[]);
    let ep = EndpointConfig {
        headers: [("X-Workload".into(), "interactive".into())].into(),
        name: "local".into(),
        base_url: "http://127.0.0.1:8080/v1".into(),
        ..Default::default()
    };

    let cfg_path = configure(
        &home,
        std::slice::from_ref(&m),
        Some("devstral-local"),
        &ep,
        &CloudPolicy::default(),
    )
    .unwrap();
    assert_eq!(native_selection(&home).as_deref(), Some("devstral-local"));
    let text = fs::read_to_string(&cfg_path).unwrap();
    assert!(text.contains("enable_mcp = true"));
    let config: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(
        config["providers"][0]["extra_headers"]["X-Workload"].as_str(),
        Some("interactive")
    );
    assert!(text.contains("enable_auto_approve = false"));
    assert!(text.contains("custom_user_flag = \"keep-me\""));
    assert!(text.contains("enable_model_catalog = false"));
    assert!(text.contains("enable_telemetry = false"));

    let cloud = CloudPolicy::resolve(
        &CloudConfig {
            mode: CloudMode::Allowlist,
            providers: vec!["mistral".into()],
            ..Default::default()
        },
        None,
        &[],
    );
    configure(&home, &[m], Some("devstral-local"), &ep, &cloud).unwrap();
    let text2 = fs::read_to_string(&cfg_path).unwrap();
    assert!(text2.contains("enable_model_catalog = true"));
    assert!(text2.contains("enable_connectors = false"));
    assert!(!text2.contains("allowed_models"));
    assert!(text2.contains("enable_mcp = true"));
    assert!(text2.contains("enable_telemetry = false"));
}

#[test]
fn saved_providers_and_models_must_be_allowed_and_survive_restricted_launches() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let file = home.join("config.toml");
    let model = ModelInfo::synthetic("local", &Default::default(), &[]);
    let launch = |provider: &str| {
        let cloud = CloudPolicy::resolve(&CloudConfig::default(), None, &[provider.into()]);
        configure(
            home,
            std::slice::from_ref(&model),
            Some("local"),
            &Default::default(),
            &cloud,
        )
    };
    for config in [
        r#"
providers = [{ name = "anthropic", api_key_env_var = "EXAMPLE_ENV" }]
models = [{ name = "native", provider = "anthropic" }]
utility_models = { title = "native" }
"#,
        r#"
[[providers]]
name = "anthropic"
api_key_env_var = "EXAMPLE_ENV"
[[models]]
name = "native"
provider = "anthropic"
[utility_models]
title = "native"
"#,
    ] {
        fs::write(&file, config).unwrap();
        for denied in ["none", "mistral"] {
            assert!(launch(denied).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), config);
        }
        launch("claude").unwrap();
        launch("claude").unwrap();
        let saved = fs::read_to_string(&file).unwrap();
        let parsed: toml::Value = toml::from_str(&saved).unwrap();
        assert_eq!(parsed["providers"].as_array().unwrap().len(), 2);
        assert_eq!(
            parsed["providers"][0]["api_key_env_var"].as_str(),
            Some("EXAMPLE_ENV")
        );
        assert_eq!(parsed["models"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["models"][0]["name"].as_str(), Some("native"));
        assert_eq!(parsed["utility_models"]["title"].as_str(), Some("native"));
        assert_eq!(
            parsed["utility_models"]["smart_approve"].as_str(),
            Some("active")
        );
        assert!(launch("none").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), saved);
    }
}

#[test]
fn malformed_configs_conflicting_routes_and_roles_are_never_overwritten() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let file = home.join("config.toml");
    let model = ModelInfo::synthetic("local", &Default::default(), &[]);
    for raw in [
        "providers = [",
        "models = ['invalid']",
        "models = [{name = 'native', provider = 'openai'}]",
        "providers = [{name = 'llm', api_key_env_var = 'OTHER'}]",
        "utility_models = { title = 'cloud-only' }",
        "allowed_models = ['other']",
    ] {
        fs::write(&file, raw).unwrap();
        assert!(
            configure(
                home,
                std::slice::from_ref(&model),
                Some("local"),
                &Default::default(),
                &CloudPolicy::default()
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), raw);
    }
}

#[test]
fn user_model_restrictions_apply_even_after_cloud_opt_in() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let file = home.join("config.toml");
    fs::write(
        &file,
        "allowed_models = ['one']\n[utility_models]\ntitle = 'one'\n",
    )
    .unwrap();
    let models = ["one", "two"].map(|id| ModelInfo::synthetic(id, &Default::default(), &[]));
    let launch =
        |name, cloud: &CloudPolicy| configure(home, &models, Some(name), &Default::default(), cloud);
    configure(
        home,
        &models[..1],
        Some("one"),
        &Default::default(),
        &CloudPolicy::default(),
    )
    .unwrap();
    launch("one", &CloudPolicy::default()).unwrap();
    let all = CloudPolicy::resolve(&CloudConfig::default(), None, &["all".into()]);
    launch("one", &all).unwrap();
    let body = fs::read_to_string(&file).unwrap();
    let parsed: toml::Value = toml::from_str(&body).unwrap();
    assert_eq!(parsed["allowed_models"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["utility_models"]["title"].as_str(), Some("one"));
    assert!(launch("two", &all).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), body);
}
