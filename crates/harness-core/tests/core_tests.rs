use std::collections::BTreeMap;
use std::fs;

use harness_core::auth::{resolve_auth, KEYLESS_PLACEHOLDER};
use harness_core::cloud::{CloudConfig, CloudCredential, CloudMode, CloudPolicy};
use harness_core::config::{AuthConfig, EndpointConfig, ModelDefaults, ModelOverrideRule, WorkspaceConfig};
use harness_core::contract::build_orca_picker_payload;
use harness_core::discovery::{discover_catalog, ModelInfo};
use harness_core::fixture::{FixtureConfig, FixtureServer};
use harness_core::installer::{activate, create_stage_dir, current_binary, rollback, Receipt};
use harness_core::paths::HarnessPaths;
use harness_core::platform::{atomic_write_str, Arch, Libc, Os, Platform};
use harness_core::privacy::build_private_env;
use harness_core::reasoning::{resolve_effort, ReasoningOption, ReasoningProfile};
use serde_json::json;

#[test]
fn keyless_plain_openai_discovery_works_without_catalog_or_key_file() {
    let mut cfg = FixtureConfig::openai("qwen3:32b", None);
    cfg.models_payload = Some(json!({
        "object": "list",
        "data": [
            {"id": "qwen3:32b", "object": "model", "max_model_len": 262144},
            {"id": "Qwen/Qwen3-Coder", "object": "model"}
        ]
    }));
    let server = FixtureServer::start(cfg).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());

    let ep = EndpointConfig {
        name: "ollama".into(),
        base_url: server.base_url(),
        auth: AuthConfig::None,
        ..Default::default()
    };
    let auth = resolve_auth(&ep, &paths).unwrap();
    assert!(auth.is_keyless());
    assert_eq!(auth.client_key(), KEYLESS_PLACEHOLDER);

    let overrides = vec![ModelOverrideRule {
        pattern: "*Qwen3-Coder*".into(),
        context_window: Some(196_608),
        claude_profile: Some("claude-opus-4-7".into()),
        ..Default::default()
    }];

    let catalog = discover_catalog(
        &ep,
        &auth,
        &ModelDefaults::default(),
        &overrides,
        &paths,
        true,
    )
    .unwrap();
    assert_eq!(catalog.gateway_status, "ready");
    assert_eq!(catalog.models.len(), 2);
    assert_eq!(catalog.models[0].id, "qwen3:32b");
    assert_eq!(catalog.models[0].context_window, 262_144);
    assert_eq!(catalog.models[1].id, "Qwen/Qwen3-Coder");
    assert_eq!(catalog.models[1].context_window, 196_608);
    assert_eq!(
        catalog.models[1].claude_profile.as_deref(),
        Some("claude-opus-4-7")
    );
}

#[test]
fn stale_catalog_file_from_different_gateway_is_ignored() {
    let server = FixtureServer::start(FixtureConfig::openai("fresh-model", None)).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());

    let stale_cat = tmp.path().join("stale-catalog.json");
    fs::write(
        &stale_cat,
        serde_json::to_string(&json!({
            "gateway_url": "http://127.0.0.1:4000/v1",
            "gateway_status": "ready",
            "models": [{"id": "stale/model-a", "available": true, "kind": "generation"}]
        }))
        .unwrap(),
    )
    .unwrap();

    let ep = EndpointConfig {
        name: "other".into(),
        base_url: server.base_url(),
        auth: AuthConfig::None,
        catalog_file: Some(stale_cat.display().to_string()),
        ..Default::default()
    };
    let auth = resolve_auth(&ep, &paths).unwrap();
    let catalog = discover_catalog(&ep, &auth, &ModelDefaults::default(), &[], &paths, false).unwrap();
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.models[0].id, "fresh-model");
}

#[test]
fn cloud_policy_local_by_default_and_opt_in_allowlist_or_all() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let key_file = tmp.path().join("openai.key");
    atomic_write_str(&key_file, "sk-test-from-file\n", 0o600).unwrap();

    let mut inherited = BTreeMap::new();
    inherited.insert("PATH".into(), "/usr/bin".into());
    inherited.insert("OTEL_EXPORTER_OTLP_ENDPOINT".into(), "https://otel.invalid".into());
    inherited.insert("OPENAI_API_KEY".into(), "sk-inherited-openai".into());
    inherited.insert("ANTHROPIC_API_KEY".into(), "sk-inherited-anthropic".into());
    inherited.insert("GEMINI_API_KEY".into(), "ai-inherited-gemini".into());
    inherited.insert("HF_TOKEN".into(), "hf_secret".into());

    inherited.insert("MUSE_API_KEY".into(), "fixture".into());
    inherited.insert("OPENMUSE_BIN".into(), "fixture".into());

    // 1. Default (local-only): strips all cloud keys AND telemetry.
    let local_policy = CloudPolicy::default();
    assert!(local_policy.is_local_only());
    let env_local = build_private_env("opencode", &inherited, &local_policy, &paths, &[]).unwrap();
    assert!(!env_local.contains_key("OTEL_EXPORTER_OTLP_ENDPOINT"));
    assert!(!env_local.contains_key("OPENAI_API_KEY"));
    assert!(!env_local.contains_key("ANTHROPIC_API_KEY"));
    assert!(!env_local.contains_key("GEMINI_API_KEY"));
    assert!(!env_local.contains_key("HF_TOKEN"));
    assert!(!env_local.contains_key("MUSE_API_KEY"));
    assert!(!env_local.contains_key("OPENMUSE_BIN"));
    assert_eq!(env_local.get("DO_NOT_TRACK").map(String::as_str), Some("1"));

    // 2. Allowlist (anthropic + openai from key file): keeps only those, still strips gemini/hf/otel.
    let mut creds = BTreeMap::new();
    creds.insert(
        "openai".into(),
        CloudCredential {
            key_file: Some(key_file.display().to_string()),
            env_var: None,
        },
    );
    let allow_cfg = CloudConfig {
        mode: CloudMode::Allowlist,
        providers: vec!["anthropic".into(), "openai".into()],
        credentials: creds,
    };
    let allow_policy = CloudPolicy::resolve(&allow_cfg, None, &[]);
    assert!(!allow_policy.is_local_only());
    assert!(allow_policy.allows("openai-api"));
    assert!(allow_policy.allows("anthropic"));
    assert!(!allow_policy.allows("gemini"));
    let env_allow = build_private_env("opencode", &inherited, &allow_policy, &paths, &[]).unwrap();
    assert_eq!(
        env_allow.get("OPENAI_API_KEY").map(String::as_str),
        Some("sk-test-from-file")
    );
    assert_eq!(
        env_allow.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("sk-inherited-anthropic")
    );
    assert!(!env_allow.contains_key("GEMINI_API_KEY"));
    assert!(!env_allow.contains_key("HF_TOKEN"));
    assert!(!env_allow.contains_key("OTEL_EXPORTER_OTLP_ENDPOINT"));

    // 3. Mode All: preserves all cloud keys, STILL strips OTEL & sets telemetry opt-out.
    let all_policy = CloudPolicy::resolve(&CloudConfig::default(), None, &["all".into()]);
    assert!(all_policy.is_all_allowed());
    let env_all = build_private_env("pi", &inherited, &all_policy, &paths, &[]).unwrap();
    assert!(env_all.contains_key("OPENAI_API_KEY"));
    assert!(env_all.contains_key("GEMINI_API_KEY"));
    assert!(env_all.contains_key("HF_TOKEN"));
    assert!(!env_all.contains_key("OTEL_EXPORTER_OTLP_ENDPOINT"));
    assert!(!env_all.contains_key("PI_OFFLINE"));
    assert_eq!(env_all.get("PI_TELEMETRY").map(String::as_str), Some("0"));
}

#[test]
fn harness_homes_use_native_defaults_and_dedicated_wrapper_dirs() {
    let fake_home = std::path::Path::new("/example/user");
    if std::env::var_os("OPENCLAUDE_HOME").is_none()
        && std::env::var_os("OPENCLAUDE_CONFIG_DIR").is_none()
    {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "openclaude"),
            fake_home.join(".openclaude")
        );
    }
    if std::env::var_os("OPENCODEX_HOME").is_none() {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "opencodex"),
            fake_home.join(".opencodex")
        );
    }
    if std::env::var_os("OPENMUSE_HOME").is_none() {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "openmuse"),
            fake_home.join(".openmuse")
        );
    }
    assert_eq!(
        HarnessPaths::default_harness_home_for(fake_home, "omp"),
        fake_home.join(".omp/agent")
    );
    if std::env::var_os("QWEN_HOME").is_none() {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "qwencode"),
            fake_home.join(".qwen")
        );
    }
    if std::env::var_os("DSH_HOME").is_none() {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "dsh"),
            fake_home.join(".dsh")
        );
    }
    if std::env::var_os("HERMES_HOME").is_none() {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "hermes"),
            fake_home.join(".hermes")
        );
    }
    if std::env::var_os("VIBE_HOME").is_none() {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "vibe"),
            fake_home.join(".vibe")
        );
    }
    if std::env::var_os("PI_CODING_AGENT_DIR").is_none() {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "pi"),
            fake_home.join(".pi/agent")
        );
    }
    if std::env::var_os("XDG_CONFIG_HOME").is_none() {
        assert_eq!(
            HarnessPaths::default_harness_home_for(fake_home, "opencode"),
            fake_home.join(".config/opencode")
        );
    }

    // Portable/test mode (LLM_HARNESS_HOME / from_root) isolates all homes under data/homes/.
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    for name in [
        "openclaude",
        "opencodex",
        "openmuse",
        "opencode",
        "qwencode",
        "pi",
        "omp",
        "dsh",
        "hermes",
        "vibe",
    ] {
        assert_eq!(
            paths.harness_home(name),
            tmp.path().join("data").join("homes").join(name)
        );
    }
}

#[test]
fn atomic_activate_and_rollback_without_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("install");

    let s1 = create_stage_dir(&root).unwrap();
    atomic_write_str(&s1.join("tool"), "v1", 0o755).unwrap();
    activate(
        &root,
        &s1,
        &Receipt {
            version: "1.0.0".into(),
            binary: "tool".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(current_binary(&root, "tool").unwrap(), s1.join("tool"));

    let s2 = create_stage_dir(&root).unwrap();
    atomic_write_str(&s2.join("tool"), "v2", 0o755).unwrap();
    activate(
        &root,
        &s2,
        &Receipt {
            version: "2.0.0".into(),
            binary: "tool".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(current_binary(&root, "tool").unwrap(), s2.join("tool"));

    let rolled = rollback(&root, "tool").unwrap();
    assert_eq!(rolled.version, "1.0.0");
    assert_eq!(current_binary(&root, "tool").unwrap(), s1.join("tool"));
}

#[test]
fn reasoning_effort_passthrough_and_profile_validation() {
    // No profile (raw OpenAI server): standard efforts pass through cleanly.
    assert_eq!(
        resolve_effort(Some("high"), None, "llama3").unwrap().as_deref(),
        Some("high")
    );
    assert_eq!(
        resolve_effort(Some("off"), None, "llama3").unwrap().as_deref(),
        Some("none")
    );

    // Explicit profile: validates against advertised options.
    let mut opts = BTreeMap::new();
    opts.insert("low".into(), ReasoningOption::default());
    opts.insert("high".into(), ReasoningOption::default());
    let profile = ReasoningProfile {
        range: None,
        default: Some("high".into()),
        options: opts,
    };
    assert_eq!(
        resolve_effort(Some("default"), Some(&profile), "m").unwrap().as_deref(),
        Some("high")
    );
    assert!(resolve_effort(Some("xhigh"), Some(&profile), "m").is_err());
    let mut misleading = profile;
    misleading.options.insert("fast".into(), ReasoningOption::default());
    misleading.default = Some("fast".into());
    for level in ["fast", " FAST ", "default"] {
        let err = resolve_effort(Some(level), Some(&misleading), "m").unwrap_err();
        assert!(err.to_string().contains("--fast"));
    }
}

#[test]
fn exact_effort_requires_a_valid_range_and_an_opted_in_client() {
    use harness_core::reasoning::{ReasoningProfile, resolve_launch_effort};
    let mut wire = serde_json::json!({
        "default": "high",
        "options": {"none": {}, "high": {}},
        "range": {
            "min": 1, "max": 99, "step": 2, "default": 75, "disabled": 0,
            "presets": {"none": 0, "high": 75}
        }
    });
    let profile: ReasoningProfile = serde_json::from_value(wire.clone()).unwrap();
    let resolve = |effort| resolve_launch_effort(effort, Some(&profile), "example", true);
    for value in ["0", "1", "37", "63", "99", "high"] {
        assert_eq!(resolve(Some(value)).unwrap().as_deref(), Some(value));
    }
    for value in ["-1", "1.5", "00", "38", "100", "101", "true"] {
        assert!(resolve(Some(value)).is_err());
    }
    assert_eq!(resolve(None).unwrap().as_deref(), Some("75"));
    assert_eq!(resolve(Some("default")).unwrap().as_deref(), Some("75"));
    assert!(resolve_launch_effort(Some("37"), Some(&profile), "example", false).is_err());
    assert!(resolve_launch_effort(Some("37"), None, "example", true).is_err());
    for invalid in [
        serde_json::json!(true),
        serde_json::json!(0),
        serde_json::json!(1.5),
    ] {
        wire["range"]["step"] = invalid;
        let bad: ReasoningProfile = serde_json::from_value(wire.clone()).unwrap();
        assert!(bad.exact_range().is_none());
        assert!(resolve_launch_effort(Some("37"), Some(&bad), "example", true).is_err());
        assert_eq!(
            resolve_launch_effort(Some("high"), Some(&bad), "example", true)
                .unwrap()
                .as_deref(),
            Some("high")
        );
    }
}

#[test]
fn exact_effort_can_come_from_an_explicit_catalog_but_not_an_old_cache() {
    let mut cfg = FixtureConfig::openai("fixture", None);
    cfg.models_payload = Some(json!({"data":[{"id":"fixture"}]}));
    let server = FixtureServer::start(cfg).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let file = tmp.path().join("catalog-for-fixture.json");
    let ep = EndpointConfig {
        base_url: server.base_url(),
        auth: AuthConfig::None,
        catalog_file: Some(file.display().to_string()),
        ..Default::default()
    };
    let auth = resolve_auth(&ep, &paths).unwrap();
    let row = json!({"id":"fixture","reasoning":{
        "default":"low", "options":{"off":{},"low":{}},
        "range":{"min":1,"max":100,"step":1,"disabled":0,"default":32,"presets":{"off":0,"low":32}}
    }});
    let exact = || {
        let catalog =
            discover_catalog(&ep, &auth, &ModelDefaults::default(), &[], &paths, true).unwrap();
        let payload = build_orca_picker_payload(&catalog.models, None, str::to_owned, true)
            .with_exact_terminal_effort(true);
        payload.models[0].numeric_terminal_effort
    };
    fs::write(&file, json!({"models":[row]}).to_string()).unwrap();
    assert!(exact());
    fs::remove_file(&file).unwrap();
    assert!(!exact());
    fs::write(&file, json!({"models":[row,row]}).to_string()).unwrap();
    assert!(!exact());
}

#[test]
fn cross_platform_asset_matrix_covers_linux_macos_windows() {
    let cases = [
        (Os::Linux, Arch::X64, Libc::Gnu, true, "linux-x64", "omp-linux-x64", "@opencode/cli-linux-x64"),
        (Os::Linux, Arch::Arm64, Libc::Musl, false, "linux-arm64-musl", "omp-linux-arm64", "@opencode/cli-linux-arm64-musl"),
        (Os::Macos, Arch::Arm64, Libc::Other, false, "darwin-arm64", "omp-darwin-arm64", "@opencode/cli-darwin-arm64"),
        (Os::Macos, Arch::X64, Libc::Other, false, "darwin-x64", "omp-darwin-x64", "@opencode/cli-darwin-x64-baseline"),
        (Os::Windows, Arch::X64, Libc::Other, true, "win32-x64", "omp-windows-x64.exe", "@opencode/cli-windows-x64"),
        (Os::Windows, Arch::Arm64, Libc::Other, false, "win32-arm64", "omp-windows-arm64.exe", "@opencode/cli-windows-arm64"),
    ];
    for (os, arch, libc, avx2, claude, omp, opencode) in cases {
        let p = Platform { os, arch, libc, avx2 };
        assert_eq!(p.claude_target(), claude);
        assert_eq!(p.omp_asset_candidates()[0], omp);
        assert_eq!(p.opencode_v2_packages()[0], opencode);
        assert!(!p.codex_target_triples().is_empty());
    }
}

#[test]
fn sample_config_parses_cleanly_and_orca_picker_accepts_arbitrary_ids() {
    let cfg: WorkspaceConfig = toml::from_str(WorkspaceConfig::sample_toml()).unwrap();
    assert_eq!(cfg.default_endpoint, "local");
    assert_eq!(cfg.cloud.mode, CloudMode::None);
    assert!(cfg.endpoints.contains_key("ollama"));

    let mut models = vec![
        ModelInfo::synthetic("qwen3:32b", &ModelDefaults::default(), &[]),
        ModelInfo::synthetic("Qwen/Qwen3-Coder", &ModelDefaults::default(), &[]),
    ];
    models[0].name = "Example 32B · East · vLLM · BF16".into();
    models[0].engine = Some("vllm".into());
    models[0].quant = Some("bf16".into());
    models[1].name.clear();
    let payload = build_orca_picker_payload(&models, Some("qwen3:32b"), |id| format!("llm/{id}"), true);
    assert_eq!(payload.selected, "llm/qwen3:32b");
    assert_eq!(payload.models[0].id, payload.selected);
    assert_eq!(payload.models[0].name, models[0].name);
    assert_eq!(payload.models[0].engine.as_deref(), Some("vllm"));
    assert_eq!(payload.models[0].quant.as_deref(), Some("bf16"));
    assert_eq!(payload.models[1].name, "Qwen/Qwen3-Coder");
    assert_eq!(payload.models.len(), 2);
}

#[test]
fn endpoint_exclusions_apply_to_cached_and_live_catalogs() {
    let mut cfg = FixtureConfig::openai("chat", None);
    cfg.models_payload = Some(json!({
        "data": [{"id": "chat"}, {"id": "Embed-v1"}, {"id": "vendor/rerank"}]
    }));
    let server = FixtureServer::start(cfg).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let mut ep = EndpointConfig {
        base_url: server.base_url(),
        auth: AuthConfig::None,
        ..Default::default()
    };
    let auth = resolve_auth(&ep, &paths).unwrap();
    let discover = |endpoint: &EndpointConfig, refresh| {
        discover_catalog(endpoint, &auth, &ModelDefaults::default(), &[], &paths, refresh).unwrap()
    };
    assert_eq!(discover(&ep, true).models.len(), 3);
    ep.compat.exclude_models = vec!["*embed*".into(), "*rerank*".into()];
    for refresh in [false, true] {
        let catalog = discover(&ep, refresh);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].id, "chat");
    }
    drop(server);
    assert!(discover_catalog(&ep, &auth, &ModelDefaults::default(), &[], &paths, true).is_err());
    assert_eq!(discover(&ep, false).models.len(), 1);
    ep.compat.exclude_models.clear();
    assert_eq!(discover(&ep, false).models.len(), 3);

    let file = tmp.path().join("published.json");
    fs::write(&file, json!({
        "gateway_url": ep.base_url,
        "models": [{"id": "published"}, {"id": "Embed-v2"}]
    }).to_string()).unwrap();
    ep.catalog_file = Some(file.display().to_string());
    ep.compat.exclude_models = vec!["embed-v?".into()];
    let catalog = discover(&ep, false);
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.models[0].id, "published");
    assert_eq!(catalog.source, Some("file"));
    assert!(discover_catalog(&ep, &auth, &ModelDefaults::default(), &[], &paths, true).is_err());
}

#[test]
fn basic_input_limit_fills_only_missing_context_and_survives_cache_round_trip() {
    use harness_core::config::MetadataMode;
    for metadata in [MetadataMode::None, MetadataMode::Litellm] {
        let mut cfg = FixtureConfig::openai("chat", None);
        cfg.models_payload = Some(json!({"data": [
            {"id":"chat","max_input_tokens":1048576,"max_output_tokens":65536},
            {"id":"explicit","context_window":262144,"max_input_tokens":8192},
            {"id":"rich","max_input_tokens":8192},
            {"id":"context","max_input_tokens":8192},
            {"id":"override","max_input_tokens":8192},
            {"id":"zero","max_input_tokens":0},
            {"id":"negative","max_input_tokens":-1},
            {"id":"fraction","max_input_tokens":1.5},
            {"id":"string","max_input_tokens":"1048576"},
            {"id":"boolean","max_input_tokens":true},
            {"id":"absent"}
        ]}));
        cfg.metadata.insert(
            "/v1/model/info".into(),
            json!({"data":[
                {"model_name":"chat","model_info":{"max_input_tokens":"bad"}},
                {"model_name":"rich","model_info":{"max_input_tokens":524288}},
                {"model_name":"context","model_info":{"context_window":262144,"max_input_tokens":65536}}
            ]}),
        );
        let server = FixtureServer::start(cfg).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let paths = HarnessPaths::from_root(tmp.path());
        let ep = EndpointConfig {
            metadata,
            base_url: server.base_url(),
            auth: AuthConfig::None,
            ..Default::default()
        };
        let auth = resolve_auth(&ep, &paths).unwrap();
        let defaults = ModelDefaults::default();
        let overrides = [ModelOverrideRule {
            pattern: "override".into(),
            context_window: Some(16384),
            ..Default::default()
        }];
        for refresh in [true, false] {
            let cat = discover_catalog(&ep, &auth, &defaults, &overrides, &paths, refresh).unwrap();
            assert_eq!(cat.source, Some(if refresh { "live" } else { "cache" }));
            let model = |id: &str| cat.models.iter().find(|m| m.id == id).unwrap();
            assert_eq!(model("chat").context_window, 1048576);
            assert_eq!(model("chat").max_output_tokens, 65536);
            assert_eq!(model("explicit").context_window, 262144);
            assert_eq!(
                model("rich").context_window,
                if metadata == MetadataMode::None {
                    8192
                } else {
                    524288
                }
            );
            assert_eq!(
                model("context").context_window,
                if metadata == MetadataMode::None {
                    8192
                } else {
                    262144
                }
            );
            assert_eq!(model("override").context_window, 16384);
            for id in ["zero", "negative", "fraction", "string", "boolean", "absent"] {
                assert_eq!(model(id).context_window, defaults.context_window);
            }
        }
    }
}

#[test]
fn refresh_replaces_stale_context_but_keeps_it_if_input_limit_is_invalid() {
    let mut cfg = FixtureConfig::openai("chat", None);
    cfg.models_payload = Some(json!({"data":[
        {"id":"chat","max_input_tokens":1048576,"max_output_tokens":65536},
        {"id":"invalid","max_input_tokens":0}
    ]}));
    let server = FixtureServer::start(cfg).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let ep = EndpointConfig {
        metadata: harness_core::config::MetadataMode::Litellm,
        base_url: server.base_url(),
        auth: AuthConfig::None,
        ..Default::default()
    };
    let auth = resolve_auth(&ep, &paths).unwrap();
    let defaults = ModelDefaults::default();
    let previous = [ModelOverrideRule {
        pattern: "*".into(),
        context_window: Some(32768),
        ..Default::default()
    }];
    discover_catalog(&ep, &auth, &defaults, &previous, &paths, true).unwrap();
    let refreshed = discover_catalog(&ep, &auth, &defaults, &[], &paths, true).unwrap();
    assert_eq!(refreshed.models[0].context_window, 1048576);
    assert_eq!(refreshed.models[0].max_output_tokens, 65536);
    assert_eq!(refreshed.models[1].context_window, 32768);

    let snapshot = fs::read_dir(paths.cache_dir.join("catalogs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(snapshot, "{").unwrap();
    let rebuilt = discover_catalog(&ep, &auth, &defaults, &[], &paths, false).unwrap();
    assert_eq!(rebuilt.source, Some("live"));
    assert_eq!(rebuilt.models[0].context_window, 1048576);
    assert_eq!(rebuilt.models[1].context_window, defaults.context_window);
}

#[test]
fn metadata_prefers_versioned_route_and_falls_back_for_missing_or_invalid_data() {
    let info = |limit: u64| json!({
        "data": [{"model_name": "chat", "model_info": {"max_output_tokens": limit}}]
    });
    for (versioned, expected) in [
        (Some(info(4096)), 4096),
        (None, 2048),
        (Some(json!({"data": [{"error": "unsupported"}]})), 2048),
    ] {
        let mut cfg = FixtureConfig::openai("chat", None);
        cfg.models_payload = Some(json!({"data": [{"id": "chat"}]}));
        cfg.metadata.insert("/model/info".into(), info(2048));
        if let Some(payload) = versioned {
            cfg.metadata.insert("/v1/model/info".into(), payload);
        }
        let server = FixtureServer::start(cfg).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let paths = HarnessPaths::from_root(tmp.path());
        let ep = EndpointConfig {
            metadata: harness_core::config::MetadataMode::Litellm,
            base_url: server.base_url(),
            auth: AuthConfig::None,
            ..Default::default()
        };
        let auth = resolve_auth(&ep, &paths).unwrap();
        let cat = discover_catalog(&ep, &auth, &ModelDefaults::default(), &[], &paths, true).unwrap();
        assert_eq!(cat.models[0].max_output_tokens, expected);
        let requested_legacy = server.requests().iter().any(|r| r.path == "/model/info");
        assert_eq!(requested_legacy, expected == 2048);
    }
}

#[test]
fn optional_ca_files_respect_overrides_and_codex_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let build = |name, inherited: &BTreeMap<String, String>| {
        build_private_env(name, inherited, &CloudPolicy::default(), &paths, &["CODEX_"]).unwrap()
    };
    let empty = BTreeMap::new();
    assert!(!build("opencodex", &empty).contains_key("SSL_CERT_FILE"));
    fs::create_dir_all(&paths.config_dir).unwrap();
    let extra = paths.config_dir.join("local-ca.pem");
    let bundle = paths.config_dir.join("ca-bundle.pem");
    fs::write(&extra, "").unwrap();
    fs::write(&bundle, "").unwrap();
    let env = build("opencodex", &empty);
    assert_eq!(env["NODE_EXTRA_CA_CERTS"], extra.display().to_string());
    for key in ["SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CODEX_CA_CERTIFICATE"] {
        assert_eq!(env[key], bundle.display().to_string());
    }
    let inherited = BTreeMap::from([
        ("CODEX_HOME".into(), "unrelated".into()),
        ("CODEX_CA_CERTIFICATE".into(), "existing.pem".into()),
        ("SSL_CERT_FILE".into(), "existing.pem".into()),
        ("NODE_EXTRA_CA_CERTS".into(), "extra.pem".into()),
        ("REQUESTS_CA_BUNDLE".into(), "requests.pem".into()),
    ]);
    let env = build("opencodex", &inherited);
    assert_eq!(env["CODEX_CA_CERTIFICATE"], "existing.pem");
    assert_eq!(env["SSL_CERT_FILE"], "existing.pem");
    assert_eq!(env["NODE_EXTRA_CA_CERTS"], "extra.pem");
    assert_eq!(env["REQUESTS_CA_BUNDLE"], "requests.pem");
    assert!(!env.contains_key("CODEX_HOME"));
    assert!(!build("pi", &inherited).contains_key("CODEX_CA_CERTIFICATE"));
}

#[test]
fn endpoint_headers_reach_metadata_and_partition_discovery_cache() {
    let server = FixtureServer::start(FixtureConfig::openai("fixture", None)).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let mut ep = EndpointConfig {
        base_url: server.base_url(),
        headers: BTreeMap::from([("X-Workload".into(), "interactive".into())]),
        metadata: harness_core::config::MetadataMode::All,
        auth: AuthConfig::None,
        ..Default::default()
    };
    let auth = resolve_auth(&ep, &paths).unwrap();
    let discover = |ep: &EndpointConfig| {
        discover_catalog(ep, &auth, &ModelDefaults::default(), &[], &paths, false).unwrap()
    };
    let catalog = discover(&ep);
    assert!(
        !serde_json::to_string(&catalog)
            .unwrap()
            .contains("interactive")
    );
    let first = server.requests();
    assert!(!first.is_empty());
    assert!(
        first
            .iter()
            .all(|r| r.headers["x-workload"] == "interactive")
    );
    discover(&ep);
    assert_eq!(server.requests().len(), first.len());
    ep.headers.clear();
    discover(&ep);
    let requests = server.requests();
    assert!(requests.len() > first.len());
    assert!(
        requests[first.len()..]
            .iter()
            .all(|r| !r.headers.contains_key("x-workload"))
    );
}

#[test]
fn endpoint_headers_stay_with_the_selected_url() {
    let cfg: WorkspaceConfig = toml::from_str(
        r#"
        [endpoints.demo]
        base_url = "https://example.com/v1"
        anthropic_base_url = "https://example.com/messages"
        [endpoints.demo.headers]
        X-Workload = "interactive"
    "#,
    )
    .unwrap();
    let resolve = |url| {
        cfg.resolve_endpoint("pi", Some("demo"), Some(url), None, None)
            .unwrap()
    };
    let selected = resolve("https://example.com/v1/");
    assert_eq!(selected.headers["X-Workload"], "interactive");
    let other = resolve("https://other.example/v1");
    assert!(other.headers.is_empty());
    assert!(other.anthropic_base_url.is_none());
    assert_eq!(other.auth, AuthConfig::None);
}

#[test]
fn endpoint_key_sources_require_independent_permission_to_reach_a_native_client() {
    let root = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(root.path());
    let cfg: WorkspaceConfig = toml::from_str(
        r#"
        [endpoints.local]
        auth = { mode = "env", var = "OPENAI_API_KEY" }
        [endpoints.second]
        auth = { mode = "env", var = "SECOND_KEY" }
        [cloud.credentials.other]
        env_var = "CUSTOM_SOURCE"
        "#,
    ).unwrap();
    let inherited = BTreeMap::from([
        ("OPENAI_API_KEY".into(), "fixture-native".into()),
        ("SECOND_KEY".into(), "fixture-inactive".into()),
        ("CUSTOM_SOURCE".into(), "fixture-custom".into()),
        ("Gemini_Api_Key".into(), "fixture-mixed".into()),
        ("OtEl_Exporter_Endpoint".into(), "fixture-telemetry".into()),
    ]);
    let env = |allowed: &str| {
        let policy = cfg.launch_policy("pi", &[allowed.into()], &cfg.endpoints["local"]);
        build_private_env("pi", &inherited, &policy, &paths, &[]).unwrap()
    };
    for allowed in ["none", "openai", "other", "all"] {
        let child = env(allowed);
        assert!(!child.contains_key("SECOND_KEY"));
        assert!(!child.contains_key("OtEl_Exporter_Endpoint"));
        assert_eq!(child.contains_key("OPENAI_API_KEY"), matches!(allowed, "openai" | "all"));
        assert_eq!(child.contains_key("CUSTOM_SOURCE"), matches!(allowed, "other" | "all"));
        assert_eq!(
            child.keys().any(|key| key.eq_ignore_ascii_case("GEMINI_API_KEY")),
            allowed == "all"
        );
    }
}

#[test]
fn reject_reserved_duplicate_or_interpreted_headers_without_echoing_values() {
    for (name, value) in [
        ("AUTHORIZATION", "private"),
        ("x-Api-Key", "private"),
        ("Cookie", "private"),
        ("Host", "private"),
        ("Transfer-Encoding", "private"),
        ("Content-Length", "private"),
        ("X-Bad:Name", "private"),
        ("x-note", "private\r\nOther: injected"),
        ("X-Note", "!private"),
        ("X-Note", "$private"),
        ("x-workload", "private"),
    ] {
        let mut cfg = WorkspaceConfig::default();
        let ep = cfg.endpoints.get_mut("local").unwrap();
        ep.headers.insert("X-Workload".into(), "interactive".into());
        ep.headers.insert(name.into(), value.into());
        let err = cfg
            .resolve_endpoint(
                "pi",
                Some("local"),
                Some("http://127.0.0.1:4000/v1"),
                None,
                None,
            )
            .unwrap_err();
        assert!(!err.to_string().contains("private"));
    }
}

#[test]
fn hidden_routes_survive_refresh_for_exact_launch_only() {
    use harness_core::contract::{LaunchContext, select_model};
    let mut fixture = FixtureConfig::openai("visible", None);
    fixture.models_payload = Some(json!({"data": [
        {"id":"alias","catalog_visible":true},
        {"id":"direct","catalog_visible":false},
        {"id":"visible","catalog_visible":"false"},
        {"id":"offline","catalog_visible":false,"available":false},
        {"id":"vector","kind":"embedding"}
    ]}));
    fixture.metadata.insert("/v1/model/info".into(), json!({"data":[
        {"model_name":"alias","model_info":{"catalog_visible":false,"max_input_tokens":98432}},
        {"model_name":"direct","model_info":{"catalog_visible":true}}
    ]}));
    let server = FixtureServer::start(fixture).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let config = WorkspaceConfig::default();
    let mut ctx = LaunchContext {
        paths: HarnessPaths::from_root(tmp.path()),
        endpoint: EndpointConfig {
            metadata: harness_core::config::MetadataMode::Litellm,
            base_url: server.base_url(),
            auth: AuthConfig::None,
            ..Default::default()
        },
        cloud: config.resolve_cloud_policy("fixture", &[]),
        config,
        flags: Default::default(),
    };
    let public = ctx.discover(true).unwrap();
    assert_eq!(public.models.len(), 2);
    assert_eq!(public.generation_models()[0].id, "visible");
    let shared = fs::read_dir(ctx.paths.cache_dir.join("catalogs"))
        .unwrap().next().unwrap().unwrap().path();
    ctx.endpoint.catalog_file = Some(shared.display().to_string());
    for refresh in [true, false] {
        let json = fs::read_to_string(&shared).unwrap();
        assert!(!json.contains("alias") && !json.contains("direct"));
        let all = ctx.launch_inventory(refresh).unwrap();
        let picker = build_orca_picker_payload(&all, Some("alias"), str::to_string, true);
        assert_eq!(picker.selected, "visible");
        assert_eq!(picker.models.len(), 1);
        for (saved, explicit) in [(Some("alias"), None), (None, Some("alias"))] {
            let mut models = all.clone();
            let id = select_model(&mut models, saved, explicit, false, false, &ctx.config.defaults, &[]).unwrap();
            assert_eq!(id, "alias");
            assert_eq!(models.len(), 2);
            assert_eq!(models.iter().find(|m| m.id == id).unwrap().context_window, 98432);
        }
        for blocked in ["offline", "vector"] {
            assert!(select_model(&mut all.clone(), None, Some(blocked), false, true, &ctx.config.defaults, &[]).is_err());
        }
        assert!(select_model(&mut all.clone(), Some("offline"), None, false, false, &ctx.config.defaults, &[]).is_err());
        let mut hidden: Vec<_> = all.into_iter().filter(|m| !m.listed()).collect();
        assert!(select_model(&mut hidden, Some("alias"), None, true, false, &ctx.config.defaults, &[]).is_err());
    }
    drop(server);
    assert!(ctx.discover(true).is_err());
    assert_eq!(ctx.discover(false).unwrap().models.len(), 2);
    assert_eq!(ctx.launch_inventory(false).unwrap().len(), 5);
    ctx.endpoint.headers.insert("X-Scope".into(), "other".into());
    assert!(!ctx.launch_inventory(false).unwrap().iter().any(|m| m.id == "alias"));
}

#[test]
fn published_visibility_and_staleness_are_independent() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = HarnessPaths::from_root(tmp.path());
    let file = tmp.path().join("published.json");
    let payload = json!({"models": [
        {"id":"hidden","catalog_visible":false},
        {"id":"default"},
        {"id":"legacy","catalog_visible":0},
        {"id":"stale","stale":true,"catalog_visible":true}
    ]}).to_string();
    fs::write(&file, &payload).unwrap();
    let ep = EndpointConfig {
        catalog_file: Some(file.display().to_string()),
        auth: AuthConfig::None,
        ..Default::default()
    };
    let auth = resolve_auth(&ep, &paths).unwrap();
    let cat = discover_catalog(&ep, &auth, &ModelDefaults::default(), &[], &paths, false).unwrap();
    assert_eq!(cat.models.len(), 3);
    assert_eq!(cat.generation_models().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["default", "legacy"]);
    assert_eq!(fs::read_to_string(file).unwrap(), payload);
}
