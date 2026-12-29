//! Oh My Pi (`omp`) — isolated, cross-platform, endpoint-agnostic harness.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use harness_core::auth::{resolve_auth, KEYLESS_PLACEHOLDER};
use harness_core::cloud::CloudPolicy;
use harness_core::config::{EndpointConfig, WorkspaceConfig};
use harness_core::contract::{handle_common_subcommand, select_model, LaunchContext};
use harness_core::discovery::ModelInfo;
use harness_core::fixture::{FixtureConfig, FixtureServer};
use harness_core::flags::is_meta_flag;
use harness_core::http_client::get_json_follow;
use harness_core::installer::{
    activate, create_stage_dir, current_binary, current_receipt, download_resumable, now_secs,
    sha256_file, Receipt,
};
use harness_core::paths::HarnessPaths;
use harness_core::platform::{
    atomic_write_str, chmod_executable, current_env, ensure_private_dir, exec_replace,
    verify_executable_magic, FileLock, Platform,
};
use harness_core::privacy::build_private_env;
use harness_core::reasoning::{resolve_effort, to_thinking_tier, ReasoningProfile};
use harness_core::{Error, Result};
use serde_json::{json, Value};

pub const HARNESS_NAME: &str = "omp";
pub const OMP_PROVIDER: &str = "llm";
const RELEASES_API: &str = "https://api.github.com/repos/can1357/oh-my-pi/releases/latest";

fn strip_provider(model_id: &str) -> &str {
    model_id
        .trim()
        .strip_prefix("llm/")
        .unwrap_or(model_id.trim())
}

fn managed_default(role: Option<&Value>) -> bool {
    role.is_none_or(|v| v.as_str().is_some_and(|s| s.starts_with("llm/") && !s.contains(',')))
}

pub fn native_selection(home: &Path) -> Option<String> {
    let text = fs::read_to_string(home.join("config.yml")).ok()?;
    let val: Value = serde_yaml_ng::from_str(&text).ok()?;
    let role = val.get("modelRoles")?.get("default")?;
    if !managed_default(Some(role)) {
        return None;
    }
    let raw = role.as_str()?;
    let bare = strip_provider(raw.strip_suffix(":off").unwrap_or(raw));
    (!bare.is_empty()).then(|| bare.to_string())
}

fn thinking_config(profile: &ReasoningProfile) -> Option<Value> {
    let mut effort_map = serde_json::Map::new();
    if profile.options.contains_key("thinking") && !profile.options.contains_key("high") {
        effort_map.insert("high".into(), json!("thinking"));
    }
    let efforts: Vec<String> = ["minimal", "low", "medium", "high", "xhigh", "max"]
        .iter()
        .filter(|t| profile.options.contains_key(**t) || effort_map.contains_key(**t))
        .map(|s| (*s).to_string())
        .collect();
    if efforts.is_empty() {
        return None;
    }
    let mut obj = json!({
        "mode": "effort",
        "efforts": efforts,
        "requiresEffort": !profile.has_disable(),
    });
    if let Some(ref def) = profile.default {
        let mapped = to_thinking_tier(def);
        if efforts.contains(&mapped) {
            obj["defaultLevel"] = json!(mapped);
        }
    }
    if !effort_map.is_empty() {
        obj["effortMap"] = Value::Object(effort_map);
    }
    Some(obj)
}

fn model_selector(model: &ModelInfo) -> String {
    let mut sel = format!("{OMP_PROVIDER}/{}", model.id);
    if model
        .reasoning
        .as_ref()
        .and_then(|r| r.default.as_deref())
        == Some("none")
    {
        sel.push_str(":off");
    }
    sel
}

fn read_profile(path: &Path) -> Result<Value> {
    if path.is_symlink() {
        return Err(Error::msg("OMP settings are linked. Use a separate LLM_HARNESS_HOME."));
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(e.into()),
    };
    let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text)
        .map_err(|_| Error::msg(format!("Invalid OMP YAML in {}. Settings unchanged.", path.display())))?;
    serde_json::to_value(value).map_err(|_| Error::msg("Unsupported OMP YAML. Settings unchanged."))
}

fn check_provider(provider: &str, cloud: &CloudPolicy) -> Result<()> {
    if provider == OMP_PROVIDER || cloud.allows(provider)
        || cloud.allowed_native_ids(HARNESS_NAME).iter().any(|p| p.eq_ignore_ascii_case(provider))
    {
        return Ok(());
    }
    Err(Error::msg("OMP provider or role conflicts with the cloud policy. Allow trusted providers with --allow-cloud or use a separate LLM_HARNESS_HOME."))
}

fn check_role(role: &Value, cloud: &CloudPolicy, models: &[ModelInfo]) -> Result<()> {
    let selectors = role.as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(role));
    for selector in selectors {
        let value = selector.as_str().ok_or_else(|| Error::msg("Invalid OMP model role. Settings unchanged."))?;
        for choice in value.split(',').map(str::trim) {
            if let Some((provider, _)) = choice.split_once('/') {
                check_provider(provider, cloud)?;
            } else if !cloud.is_all_allowed() && !models.iter().any(|m| m.id == choice) {
                return Err(Error::msg("Cannot verify an unqualified OMP role. Use a provider/model selector or a separate LLM_HARNESS_HOME."));
            }
        }
    }
    Ok(())
}

pub fn configure(
    home: &Path,
    models: &[ModelInfo],
    selected: Option<&str>,
    endpoint: &EndpointConfig,
    cloud: &CloudPolicy,
) -> Result<()> {
    configure_profile(home, models, selected, endpoint, cloud).map(|_| ())
}

// A native-only launch keeps its model catalogue byte-for-byte. It may receive
// a gateway credential only when the managed route still points to this URL.
fn configure_profile(
    home: &Path,
    models: &[ModelInfo],
    selected: Option<&str>,
    endpoint: &EndpointConfig,
    cloud: &CloudPolicy,
) -> Result<bool> {
    let mut entries = Vec::with_capacity(models.len());
    for m in harness_core::order::display_order(models) {
        let thinking = m.reasoning.as_ref().and_then(thinking_config);
        let modalities: Vec<&str> = m
            .input_modalities
            .iter()
            .filter(|x| matches!(x.as_str(), "text" | "image"))
            .map(|s| s.as_str())
            .collect();
        let mut entry = json!({
            "id": m.id,
            "name": m.name,
            "contextWindow": m.context_window,
            "maxTokens": m.max_output_tokens,
            "reasoning": thinking.is_some(),
            "input": if modalities.is_empty() { vec!["text"] } else { modalities },
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        });
        if let Some(t) = thinking {
            entry["thinking"] = t;
        }
        entries.push(entry);
    }

    let models_path = home.join("models.yml");
    let mut models_doc = read_profile(&models_path)?;
    let providers = models_doc.as_object_mut()
        .and_then(|root| root.entry("providers").or_insert_with(|| json!({})).as_object_mut())
        .ok_or_else(|| Error::msg("Invalid OMP models.yml or providers section. Settings unchanged."))?;
    for (provider, entry) in providers.iter() {
        check_provider(provider, cloud)?;
        if !entry.is_object() {
            return Err(Error::msg("Invalid provider settings. Settings unchanged."));
        }
        if provider == OMP_PROVIDER && entry["apiKey"] != "LLM_GATEWAY_API_KEY" {
            return Err(Error::msg("OMP already has a custom llm provider. Use a separate LLM_HARNESS_HOME."));
        }
    }
    let mut local = json!({
        "baseUrl": endpoint.normalized_base_url(),
        "apiKey": "LLM_GATEWAY_API_KEY",
        "api": "openai-completions",
        "compat": {
            "supportsDeveloperRole": endpoint.compat.developer_role,
            "supportsReasoningEffort": true,
            "supportsUsageInStreaming": true,
            "reasoningDisableMode": "none-effort",
        },
        "models": entries,
    });
    if !endpoint.headers.is_empty() {
        local["headers"] = json!(endpoint.headers);
    }
    let models_changed = !models.is_empty() && providers.get(OMP_PROVIDER) != Some(&local);
    if models_changed {
        providers.insert(OMP_PROVIDER.into(), local);
    }
    let gateway_matches = providers.get(OMP_PROVIDER)
        .is_some_and(|p| p["baseUrl"] == endpoint.normalized_base_url());

    let cfg_path = home.join("config.yml");
    let mut cfg = read_profile(&cfg_path)?;
    let original_cfg = cfg.clone();
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| Error::msg("Invalid OMP config.yml"))?;

    // Managed switches are individual fields, not ownership of an entire section.
    obj.entry("setupVersion").or_insert_with(|| json!(1));
    for (section, key, value) in [
        ("startup", "checkUpdate", json!(false)),
        ("update", "auto", json!(false)),
        ("marketplace", "autoUpdate", json!("off")),
        ("usage", "refreshInterval", json!("off")),
        ("telemetry", "otlpExportEnabled", json!(false)),
        ("retry", "modelFallback", json!(false)),
        ("providers", "webKeyless", json!(false)),
        ("models", "offline", json!(cloud.is_local_only())),
        ("models", "noJudge", json!(true)),
        ("models", "noSpotlight", json!(true)),
    ] {
        let settings = obj.entry(section).or_insert_with(|| json!({})).as_object_mut()
            .ok_or_else(|| Error::msg(format!("Invalid OMP {section} section. Settings unchanged.")))?;
        settings.insert(key.into(), value);
    }

    if let Some(chains) = obj["retry"].get("fallbackChains") {
        let chains = chains.as_object().ok_or_else(|| Error::msg("Invalid OMP retry.fallbackChains. Settings unchanged."))?;
        for chain in chains.values() {
            check_role(chain, cloud, models)?;
        }
    }

    let saved = native_selection(home);
    let chosen_model = selected
        .map(strip_provider)
        .and_then(|id| models.iter().find(|m| m.id == id))
        .or_else(|| {
            saved
                .as_deref()
                .and_then(|id| models.iter().find(|m| m.id == id))
        })
        .or_else(|| models.first());

    let roles = obj
        .entry("modelRoles")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| Error::msg("Invalid modelRoles in OMP config.yml"))?;

    for role in roles.values() {
        check_role(role, cloud, models)?;
    }
    // An explicit CLI model is also passed in argv. Preserve an opted-in cloud
    // default or a multi-model default instead of replacing it with our own.
    let managed = managed_default(roles.get("default"));
    if managed && let Some(m) = chosen_model.filter(|_| selected.is_some() || saved.is_none()) {
        roles.insert("default".into(), json!(model_selector(m)));
    }

    let models_yaml = serde_yaml_ng::to_string(&models_doc)
        .map_err(|e| Error::msg(format!("Failed serializing OMP models.yml: {e}")))?;
    let cfg_yaml = serde_yaml_ng::to_string(&cfg)
        .map_err(|e| Error::msg(format!("Failed serializing OMP config.yml: {e}")))?;
    ensure_private_dir(home)?;
    if models_changed {
        atomic_write_str(&models_path, &models_yaml, 0o600)?;
    }
    if cfg != original_cfg {
        atomic_write_str(&cfg_path, &cfg_yaml, 0o600)?;
    }
    Ok(gateway_matches)
}

pub fn build_env(
    inherited: &BTreeMap<String, String>,
    home: &Path,
    api_key: &str,
    cloud: &CloudPolicy,
    paths: &HarnessPaths,
) -> Result<BTreeMap<String, String>> {
    let mut env = build_private_env(HARNESS_NAME, inherited, cloud, paths, &["OMP_PROFILE"])?;
    env.insert("PI_CODING_AGENT_DIR".into(), home.display().to_string());
    env.insert("LLM_GATEWAY_API_KEY".into(), api_key.to_string());
    Ok(env)
}

fn validate_candidate(binary: &Path, expected_version: &str, paths: &HarnessPaths) -> Result<()> {
    let server = FixtureServer::start(FixtureConfig::openai(
        "fixture-model",
        Some("fixture-not-a-secret".into()),
    ))?;
    let tmp = tempfile::Builder::new().prefix("omp-check-").tempdir()?;
    let home = tmp.path().join("omp-home");
    let ep = EndpointConfig {
        name: "fixture".into(),
        base_url: server.base_url(),
        ..Default::default()
    };
    let model = ModelInfo::synthetic("fixture-model", &Default::default(), &[]);
    configure(&home, &[model], Some("fixture-model"), &ep, &CloudPolicy::default())?;
    let env = build_env(
        &current_env(),
        &home,
        "fixture-not-a-secret",
        &CloudPolicy::default(),
        paths,
    )?;

    let ver = Command::new(binary)
        .arg("--version")
        .current_dir(tmp.path())
        .env_clear()
        .envs(&env)
        .output()?;
    if !ver.status.success() || !String::from_utf8_lossy(&ver.stdout).contains(expected_version) {
        return Err(Error::msg("OMP candidate reported unexpected version"));
    }

    let res = Command::new(binary)
        .args([
            "-p",
            "--no-session",
            "--no-tools",
            "--offline",
            "--model",
            "llm/fixture-model",
            "Reply OK.",
        ])
        .current_dir(tmp.path())
        .env_clear()
        .envs(&env)
        .output()?;
    if !res.status.success()
        || !String::from_utf8_lossy(&res.stdout).contains("OK")
        || server.requests().is_empty()
    {
        return Err(Error::msg(
            "OMP local OpenAI fixture validation failed; existing installation preserved",
        ));
    }
    Ok(())
}

pub fn install(paths: &HarnessPaths, _cfg: &WorkspaceConfig) -> Result<()> {
    let _lock = FileLock::acquire(&paths.lock_file("install-omp"))?;
    let plat = Platform::current()?;
    let release = get_json_follow(RELEASES_API, 30)?;
    let tag = release
        .get("tag_name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::msg("OMP release is missing tag_name"))?
        .to_string();
    let version = tag.trim_start_matches('v').to_string();
    let assets = release
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| Error::msg("OMP release is missing assets"))?;

    let mut chosen: Option<(String, String, Option<String>, Option<u64>)> = None;
    for candidate_name in plat.omp_asset_candidates() {
        if let Some(asset) = assets
            .iter()
            .find(|a| a.get("name").and_then(|v| v.as_str()) == Some(candidate_name.as_str()))
        {
            let url = asset
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let sha = asset
                .get("digest")
                .and_then(|v| v.as_str())
                .and_then(|d| d.strip_prefix("sha256:"))
                .map(|s| s.to_ascii_lowercase());
            let size = asset.get("size").and_then(|v| v.as_u64());
            if !url.is_empty() {
                chosen = Some((candidate_name, url, sha, size));
                break;
            }
        }
    }
    let (asset_name, url, expected_sha, expected_size) = chosen.ok_or_else(|| {
        Error::msg(format!(
            "No OMP release asset matched {:?} {:?}",
            plat.os, plat.arch
        ))
    })?;

    let root = paths.install_root(HARNESS_NAME);
    if let Some(cur) = current_receipt(&root)
        && cur.version == version && current_binary(&root, HARNESS_NAME).is_ok() {
            println!("OMP already includes v{version}");
            return Ok(());
        }

    let download = root.join("downloads").join(format!("{version}-{asset_name}"));
    println!("Downloading OMP v{version} ({asset_name})...");
    download_resumable(&url, &download, expected_size)?;

    let actual_sha = sha256_file(&download)?;
    if let Some(ref exp) = expected_sha
        && &actual_sha != exp {
            let _ = fs::remove_file(&download);
            return Err(Error::msg("OMP SHA-256 verification failed"));
        }
    verify_executable_magic(&download, plat.os)?;

    let stage = create_stage_dir(&root)?;
    let bin = stage.join(&asset_name);
    fs::copy(&download, &bin)?;
    chmod_executable(&bin)?;

    println!("Validating OMP against local OpenAI fixture...");
    if let Err(err) = validate_candidate(&bin, &version, paths) {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    let receipt = Receipt {
        version: version.clone(),
        tag: Some(tag),
        source: Some(url),
        sha256: Some(actual_sha),
        binary: asset_name,
        installed_at: now_secs(),
        validation: Some("local-openai-fixture".into()),
        ..Default::default()
    };
    activate(&root, &stage, &receipt)?;
    println!("OMP v{version} verified and activated");
    Ok(())
}

pub fn run(raw_args: &[String]) -> Result<i32> {
    let args = if raw_args.first().map(|s| s.as_str()) == Some("--") {
        &raw_args[1..]
    } else {
        raw_args
    };

    if args == ["--orca-models-json"] {
        let ctx = LaunchContext::load(HARNESS_NAME, &[], false, false)?;
        let models = ctx.discover(false)?.generation_models();
        let saved = native_selection(&ctx.paths.harness_home(HARNESS_NAME));
        let payload = harness_core::contract::build_orca_picker_payload(
            &models,
            saved.as_deref(),
            |id| format!("{OMP_PROVIDER}/{id}"),
            true,
        );
        println!("{}", serde_json::to_string(&payload)?);
        return Ok(0);
    }
    if let Some(code) = handle_common_subcommand(HARNESS_NAME, args, install)? {
        return Ok(code);
    }

    let ctx = LaunchContext::load(HARNESS_NAME, args, true, false)?;
    let home = ctx.paths.harness_home(HARNESS_NAME);
    let executable = current_binary(&ctx.paths.install_root(HARNESS_NAME), HARNESS_NAME)?;
    let sub = ctx
        .flags
        .passthrough
        .first()
        .filter(|a| !a.starts_with('-'))
        .map(|s| s.as_str())
        .unwrap_or("");
    if is_meta_flag(&ctx.flags.passthrough) || matches!(sub, "config" | "help" | "toks" | "version") {
        let env = build_env(
            &current_env(),
            &home,
            KEYLESS_PLACEHOLDER,
            &ctx.cloud,
            &ctx.paths,
        )?;
        return exec_replace(&executable, &ctx.flags.passthrough, &env);
    }
    if ctx.cloud.is_local_only() && matches!(sub, "login" | "auth-gateway") {
        return Err(Error::msg(
            "OMP cloud login is disabled in local-only mode. Opt in via [cloud] or --allow-cloud.",
        ));
    }

    if let Some(provider) = harness_core::flags::parse_wrapper_flags(&ctx.flags.passthrough, false, true)?.provider {
        check_provider(&provider, &ctx.cloud)?;
    }

    let mut final_args = Vec::new();
    let mut resolved_eff = None;
    let use_native = ctx.flags.model.is_none() && !ctx.flags.pick_model
        && !managed_default(read_profile(&home.join("config.yml"))?["modelRoles"].get("default"));
    let gateway_matches = if sub == "models" {
        let models = ctx.discover(false)?.generation_models();
        configure_profile(&home, &models, None, &ctx.endpoint, &ctx.cloud)?
    } else if use_native {
        // OMP selects its own native, array or fallback default. Do not prompt
        // for a local model, depend on gateway discovery or infer its effort.
        resolved_eff = resolve_effort(ctx.flags.effort.as_deref(), None, "native OMP default")?;
        configure_profile(&home, &[], None, &ctx.endpoint, &ctx.cloud)?
    } else {
        let explicit_bare = ctx.flags.model.as_deref().map(strip_provider);
        let mut models = ctx.launch_inventory_for(true, explicit_bare)?;
        let saved = native_selection(&home);
        let selected = select_model(
            &mut models,
            saved.as_deref(),
            explicit_bare,
            ctx.flags.pick_model,
            ctx.flags.allow_unknown_model,
            &ctx.config.defaults,
            &ctx.config.model_overrides,
        )?;

        let chosen = models.iter().find(|m| m.id == selected);
        resolved_eff = resolve_effort(
            ctx.flags.effort.as_deref(),
            chosen.and_then(|m| m.reasoning.as_ref()),
            &selected,
        )?;
        if (ctx.flags.model.is_some() || ctx.flags.pick_model) && let Some(m) = chosen {
            final_args.push("--model".into());
            final_args.push(model_selector(m));
        }
        configure_profile(&home, &models, Some(&selected), &ctx.endpoint, &ctx.cloud)?
    };
    if let Some(ref eff) = resolved_eff {
        final_args.push("--thinking".into());
        final_args.push(to_thinking_tier(eff));
    }
    if sub != "models" && ctx.cloud.is_local_only() && !ctx.flags.passthrough.iter().any(|a| a == "--offline") {
        final_args.push("--offline".into());
    }
    final_args.extend(ctx.flags.passthrough.iter().cloned());

    let auth = gateway_matches.then(|| resolve_auth(&ctx.endpoint, &ctx.paths)).transpose()?;
    let env = build_env(
        &current_env(),
        &home,
        auth.as_ref().map_or(KEYLESS_PLACEHOLDER, |a| a.client_key()),
        &ctx.cloud,
        &ctx.paths,
    )?;
    exec_replace(&executable, &final_args, &env)
}
