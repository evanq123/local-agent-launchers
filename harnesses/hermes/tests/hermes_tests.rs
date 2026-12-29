use harness_core::cloud::{CloudConfig, CloudMode, CloudPolicy};
use harness_core::config::{EndpointConfig, ModelDefaults};
use harness_core::discovery::ModelInfo;
use harness_core::paths::HarnessPaths;
use hermes_harness::{configure, native_selection};

#[test]
fn hermes_is_local_by_default_and_gates_cloud_providers_by_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("hermes");

    let m = ModelInfo::synthetic("local-model", &ModelDefaults::default(), &[]);
    let ep = EndpointConfig {
        headers: [("X-Workload".into(), "interactive".into())].into(),
        name: "local".into(),
        base_url: "http://127.0.0.1:8080/v1".into(),
        ..Default::default()
    };

    // Cloud provider rejected by default.
    let err = configure(
        &home,
        std::slice::from_ref(&m),
        Some("openai:gpt-4.1"),
        None,
        None,
        &ep,
        &CloudPolicy::default(),
    );
    assert!(err.is_err());

    // Local model succeeds by default.
    configure(
        &home,
        std::slice::from_ref(&m),
        Some("local-model"),
        None,
        None,
        &ep,
        &CloudPolicy::default(),
    )
    .unwrap();
    assert_eq!(native_selection(&home).as_deref(), Some("local-model"));
    let config: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(home.join("config.yaml")).unwrap())
            .unwrap();
    assert_eq!(
        config["providers"]["llm"]["extra_headers"]["X-Workload"],
        "interactive"
    );

    // Opt-in allowlist unlocks openai cleanly without hardcoded lists.
    let cloud = CloudPolicy::resolve(
        &CloudConfig {
            mode: CloudMode::Allowlist,
            providers: vec!["openai".into()],
            ..Default::default()
        },
        None,
        &[],
    );
    configure(
        &home,
        &[m],
        Some("openai:gpt-4.1"),
        None,
        None,
        &ep,
        &cloud,
    )
    .unwrap();
    assert_eq!(native_selection(&home).as_deref(), Some("openai-api:gpt-4.1"));
}

#[test]
fn hermes_keeps_authorized_routes_and_rejects_conflicting_profiles_before_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let path = home.join("config.yaml");
    let model = ModelInfo::synthetic("fixture", &ModelDefaults::default(), &[]);
    let apply = |cloud: &CloudPolicy| {
        configure(home, std::slice::from_ref(&model), Some("fixture"), None, None,
                  &EndpointConfig::default(), cloud)
    };
    let native = "model:\n  default: cloud-model\n  provider: openai-api\n  context_length: 2048\nproviders:\n  other:\n    api: https://example.invalid/v1\nfallback_model:\n  provider: openai-api\n  model: fallback\ncredential_pool_strategies:\n  other: ordered\n";
    for s in [native, "providers: [", "providers: {llm: {api: https://example.invalid}}",
              "fallback_providers: [other]", "custom_providers: [{name: other}]",
              "model: {api_key: fixture}", "fallback_model: {provider: other}"] {
        std::fs::write(&path, s).unwrap();
        assert!(apply(&CloudPolicy::default()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), s);
    }
    let allowed = CloudPolicy::resolve(&CloudConfig {
        mode: CloudMode::Allowlist,
        providers: vec!["openai".into(), "other".into()],
        ..Default::default()
    }, None, &[]);
    std::fs::write(&path, native).unwrap();
    apply(&allowed).unwrap();
    apply(&allowed).unwrap();
    let saved: serde_json::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(saved["model"]["provider"], "custom:llm");
    assert_eq!(saved["model"]["context_length"], 2048);
    assert_eq!(saved["providers"]["other"]["api"], "https://example.invalid/v1");
    assert_eq!(saved["fallback_model"]["provider"], "openai-api");
    assert_eq!(saved["credential_pool_strategies"]["other"], "ordered");
}
