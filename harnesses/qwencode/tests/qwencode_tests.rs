use std::fs;

use harness_core::cloud::CloudPolicy;
use harness_core::config::{EndpointConfig, ModelDefaults};
use harness_core::discovery::ModelInfo;
use harness_core::paths::HarnessPaths;
use qwencode_harness::{configure, native_selection};

#[test]
fn exact_effort_follows_the_selected_model_and_clears_after_switching() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("qwencode");
    let models = ["a", "b"].map(|id| {
        let mut model = ModelInfo::synthetic(id, &ModelDefaults::default(), &[]);
        model.reasoning = Some(
            serde_json::from_value(serde_json::json!({
                "default": "high",
                "options": {"none": {}, "high": {}},
                "range": {"min":1, "max":100, "step":1, "disabled":0, "default":75,
                          "presets":{"none":0, "high":75}}
            }))
            .unwrap(),
        );
        model
    });
    for (id, level) in [("a", 37), ("b", 0), ("a", 100)] {
        configure(
            &home,
            &models,
            Some(id),
            Some(&level.to_string()),
            &EndpointConfig::default(),
            &CloudPolicy::default(),
            &paths,
        )
        .unwrap();
        let settings: serde_json::Value =
            serde_json::from_slice(&fs::read(home.join("settings.json")).unwrap()).unwrap();
        let rows = settings["modelProviders"]["llm"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let active = rows.iter().find(|row| row["id"] == id).unwrap();
        let other = rows.iter().find(|row| row["id"] != id).unwrap();
        let params = &active["generationConfig"]["samplingParams"];
        assert_eq!(params["reasoning_effort"], level);
        assert!(params.get("chat_template_kwargs").is_none());
        assert!(
            other["generationConfig"]["samplingParams"]
                .get("reasoning_effort")
                .is_none()
        );
    }
}

#[test]
fn explicit_medium_keeps_named_and_numeric_controls_in_sync() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("qwencode");
    let mut model = ModelInfo::synthetic("example", &ModelDefaults::default(), &[]);
    model.reasoning = Some(serde_json::from_value(serde_json::json!({
        "default": "high",
        "options": {
            "medium": {"chat_template_kwargs": {"reasoning_effort": 62}},
            "high": {"chat_template_kwargs": {"reasoning_effort": 75}}
        }
    })).unwrap());
    configure(&home, &[model], Some("example"), Some("medium"),
              &EndpointConfig::default(), &CloudPolicy::default(), &paths).unwrap();
    let data: serde_json::Value =
        serde_json::from_slice(&fs::read(home.join("settings.json")).unwrap()).unwrap();
    let generation = &data["modelProviders"]["llm"][0]["generationConfig"];
    assert_eq!(generation["reasoning"]["effort"], "medium");
    let params = &generation["samplingParams"];
    assert_eq!(params["reasoning_effort"], "medium");
    assert_eq!(params["chat_template_kwargs"]["reasoning_effort"], 62);
}

#[test]
fn qwencode_applies_universal_timeouts_without_sparks_prefix_hack() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("qwencode");

    let m = ModelInfo::synthetic("local-qwen-coder", &ModelDefaults::default(), &[]);
    let ep = EndpointConfig {
        headers: [("X-Workload".into(), "interactive".into())].into(),
        name: "local".into(),
        base_url: "http://127.0.0.1:8080/v1".into(),
        disable_client_timeouts: true,
        ..Default::default()
    };
    configure(
        &home,
        &[m],
        Some("local-qwen-coder"),
        Some("high"),
        &ep,
        &CloudPolicy::default(),
        &paths,
    )
    .unwrap();
    assert_eq!(native_selection(&home).as_deref(), Some("local-qwen-coder"));

    let data: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join("settings.json")).unwrap()).unwrap();
    let gen_cfg = &data["modelProviders"]["llm"][0]["generationConfig"];
    assert_eq!(gen_cfg["timeout"], 0);
    assert_eq!(gen_cfg["customHeaders"]["X-Workload"], "interactive");
    assert_eq!(gen_cfg["streamIdleTimeoutMs"], 0);
    assert_eq!(gen_cfg["reasoning"]["effort"], "high");
}

#[test]
fn local_settings_keep_folder_trust_auth_policy_and_unrelated_preferences() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("qwencode");
    fs::create_dir_all(&home).unwrap();
    let path = home.join("settings.json");
    let original = serde_json::json!({
        "security": {
            "folderTrust": {"enabled": true},
            "auth": {"enforcedType":"openai", "useExternal":false},
            "other": "keep"
        },
        "privacy": {"other": "keep"},
        "telemetry": {"enabled": true, "other":"keep"}
    });
    fs::write(&path, original.to_string()).unwrap();
    configure(
        &home,
        &[],
        None,
        None,
        &Default::default(),
        &CloudPolicy::default(),
        &paths,
    )
    .unwrap();
    let mut result: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(result["security"]["auth"]["selectedType"], "openai");
    result["security"]["auth"]
        .as_object_mut()
        .unwrap()
        .remove("selectedType");
    assert_eq!(result["security"], original["security"]);
    assert_eq!(result["privacy"]["other"], "keep");
    assert_eq!(result["telemetry"]["other"], "keep");
    assert_eq!(result["telemetry"]["enabled"], false);
}

#[test]
fn incompatible_policies_and_malformed_settings_fail_without_rewriting_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("qwencode");
    fs::create_dir_all(&home).unwrap();
    let path = home.join("settings.json");
    for original in [
        r#"{"security":{"auth":{"enforcedType":"qwen-oauth"}}}"#,
        r#"{"security":{"auth":{"selectedType":"qwen-oauth"}}}"#,
        r#"{"security":{"auth":{"useExternal":true}}}"#,
        r#"{"security":{"auth":{"baseUrl":"https://old.example.com"}}}"#,
        r#"{"security":{"auth":{"apiKey":"fake-test-value"}}}"#,
        r#"{"security":{"auth":[]}}"#,
        r#"{"security":false}"#,
        r#"{"modelProviders":{"llm":[{"id":"custom"}]}}"#,
        r#"{"providerProtocol":{"other":"openai"}}"#,
        r#"{"telemetry":false}"#,
        r#"{"security":"#,
    ] {
        fs::write(&path, original).unwrap();
        assert!(
            configure(
                &home,
                &[],
                None,
                None,
                &Default::default(),
                &CloudPolicy::default(),
                &paths
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
}

#[test]
fn providers_must_be_allowed_and_survive_a_policy_change() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("qwencode");
    fs::create_dir_all(&home).unwrap();
    let path = home.join("settings.json");
    let original = serde_json::json!({
        "modelProviders": {"anthropic": [{"id":"native"}]},
        "providerProtocol": {"anthropic":"anthropic"}
    });
    fs::write(&path, original.to_string()).unwrap();
    let launch =
        |cloud: &CloudPolicy| configure(&home, &[], None, None, &Default::default(), cloud, &paths);
    let allow = |id: &str| CloudPolicy::resolve(&Default::default(), None, &[id.into()]);
    for id in ["none", "openai"] {
        assert!(launch(&allow(id)).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original.to_string());
    }
    launch(&allow("claude")).unwrap();
    let after = fs::read_to_string(&path).unwrap();
    let cfg: serde_json::Value = serde_json::from_str(&after).unwrap();
    assert_eq!(
        cfg["modelProviders"]["anthropic"],
        original["modelProviders"]["anthropic"]
    );
    assert_eq!(cfg["providerProtocol"]["anthropic"], "anthropic");
    assert!(launch(&allow("none")).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), after);
}
