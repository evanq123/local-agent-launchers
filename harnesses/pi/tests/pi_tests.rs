use std::collections::BTreeMap;
use std::fs;

use harness_core::cloud::{CloudConfig, CloudMode, CloudPolicy};
use harness_core::config::{EndpointConfig, ModelDefaults};
use harness_core::discovery::ModelInfo;
use harness_core::paths::HarnessPaths;
use pi_harness::{build_env, configure, native_selection, PI_PROVIDER};

#[test]
fn pi_isolates_home_seeds_permissions_and_respects_cloud_opt_in() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("pi");

    let m = ModelInfo::synthetic("llama3.3", &ModelDefaults::default(), &[]);
    let ep = EndpointConfig {
        headers: [("X-Workload".into(), "interactive".into())].into(),
        name: "local".into(),
        base_url: "http://127.0.0.1:8080/v1".into(),
        ..Default::default()
    };

    configure(&home, std::slice::from_ref(&m), &ep, &CloudPolicy::default(), &paths, true).unwrap();
    assert!(home.join("extensions/pi-permission-system/config.json").is_file());
    let models: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join("models.json")).unwrap()).unwrap();
    assert_eq!(
        models["providers"][PI_PROVIDER]["headers"]["X-Workload"],
        "interactive"
    );
    assert!(!home.join("extensions/approve-for-me.ts").exists());
    assert!(!home.join("extensions/approve-for-me/config.json").exists());
    assert_eq!(native_selection(&home).as_deref(), Some("llama3.3"));

    // Opting out of bundled extensions skips writing the permission config.
    let home_no_ext = tmp.path().join("pi-no-ext");
    configure(
        &home_no_ext,
        std::slice::from_ref(&m),
        &ep,
        &CloudPolicy::default(),
        &paths,
        false,
    )
    .unwrap();
    assert!(!home_no_ext.join("extensions/pi-permission-system/config.json").exists());

    // Opt in to all cloud providers: PI_OFFLINE is omitted, cloud keys pass through.
    let all_cloud = CloudPolicy::resolve(
        &CloudConfig {
            mode: CloudMode::All,
            ..Default::default()
        },
        None,
        &[],
    );
    let env = build_env(
        &BTreeMap::from([("OPENAI_API_KEY".into(), "sk-test".into())]),
        &home,
        "local-no-key",
        &all_cloud,
        &paths,
    )
    .unwrap();
    assert_eq!(env["PI_CODING_AGENT_DIR"], home.display().to_string());
    assert!(env.contains_key("OPENAI_API_KEY"));
    assert!(!env.contains_key("PI_OFFLINE"));

    let models_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join("models.json")).unwrap()).unwrap();
    assert!(models_json["providers"][PI_PROVIDER]["models"].is_array());
}

#[test]
fn sync_preserves_custom_permissions_and_preexisting_extensions() {
    let home = tempfile::tempdir().unwrap();
    let perms = home.path().join("extensions/pi-permission-system/config.json");
    assert_eq!(pi_harness::sync_extensions(home.path()).unwrap(), std::slice::from_ref(&perms));
    let legacy = home.path().join("extensions/approve-for-me.ts");
    fs::write(&legacy, "// user extension").unwrap();
    fs::write(&perms, "{}").unwrap();
    assert!(pi_harness::sync_extensions(home.path()).unwrap().is_empty());
    assert_eq!(fs::read_to_string(perms).unwrap(), "{}");
    assert_eq!(fs::read_to_string(legacy).unwrap(), "// user extension");
}

#[test]
fn pi_checks_both_profile_files_before_changing_either() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let home = paths.harness_home("pi");
    fs::create_dir_all(&home).unwrap();
    let catalog = home.join("models.json");
    let settings = home.join("settings.json");
    let allow = CloudPolicy::resolve(&CloudConfig {
        mode: CloudMode::Allowlist,
        providers: vec!["openai".into()],
        ..Default::default()
    }, None, &[]);
    let local = CloudPolicy::default();
    let model = ModelInfo::synthetic("local", &ModelDefaults::default(), &[]);
    let run = |policy| configure(&home, std::slice::from_ref(&model), &EndpointConfig::default(), policy, &paths, true);
    let saved = r#"{"providers":{"openai":{"custom":true}},"keep":42}"#;
    let prefs = r#"{"defaultProvider":"openai","defaultModel":"other","editor":{"theme":"custom"}}"#;
    for (policy, raw, options) in [
        (&local, saved, "{}"),
        (&local, "{}", prefs),
        (&local, "{}", r#"{"enabledModels":["openai/*"]}"#),
        (&allow, r#"{"providers":{"anthropic":{}}}"#, "{}"),
        (&allow, "{}", r#"{"defaultProvider":"anthropic"}"#),
        (&allow, r#"{"providers":{"llm-local":{"baseUrl":"existing"}}}"#, "{}"),
        (&allow, "{", prefs),
        (&allow, saved, "{"),
        (&allow, saved, r#"{"defaultProvider":[]}"#),
    ] {
        fs::write(&catalog, raw).unwrap();
        fs::write(&settings, options).unwrap();
        assert!(run(policy).is_err());
        assert_eq!(fs::read_to_string(&catalog).unwrap(), raw);
        assert_eq!(fs::read_to_string(&settings).unwrap(), options);
        assert!(!home.join("extensions").exists());
    }
    fs::write(&catalog, saved).unwrap();
    fs::write(&settings, prefs).unwrap();
    run(&allow).unwrap();
    let providers: serde_json::Value = serde_json::from_slice(&fs::read(catalog).unwrap()).unwrap();
    let config: serde_json::Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
    assert_eq!(providers["providers"]["openai"]["custom"], true);
    assert_eq!(providers["keep"], 42);
    assert_eq!(config["defaultProvider"], "openai");
    assert_eq!(config["defaultModel"], "other");
    assert_eq!(config["editor"]["theme"], "custom");
}
