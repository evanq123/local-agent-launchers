//! Pi (`@earendil-works/pi-coding-agent`) — isolated, endpoint-agnostic harness.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use harness_core::auth::resolve_auth;
use harness_core::cloud::CloudPolicy;
use harness_core::config::{EndpointConfig, WorkspaceConfig};
use harness_core::contract::{
    build_orca_picker_payload, handle_common_subcommand, select_model, LaunchContext,
};
use harness_core::discovery::ModelInfo;
use harness_core::flags::{is_meta_flag, parse_wrapper_flags, WrapperFlags};
use harness_core::installer::{
    activate, create_stage_dir, current_binary, current_receipt, now_secs,
    npm_install_into, npm_package_info, sync_embedded_file, Receipt,
};
use harness_core::node::Node;
use harness_core::paths::HarnessPaths;
use harness_core::platform::{
    current_env, ensure_private_dir, exec_replace, write_json_pretty, FileLock,
};
use harness_core::privacy::build_private_env;
use harness_core::reasoning::{resolve_effort, to_thinking_tier};
use harness_core::{Error, Result};
use serde_json::{json, Value};

pub const HARNESS_NAME: &str = "pi";
pub const PI_PROVIDER: &str = "llm-local";
const PI_PACKAGE: &str = "@earendil-works/pi-coding-agent";

const EMBEDDED_PERM_CFG: &str = include_str!("../assets/pi-permission-system.config.json");

/// Sync the embedded Pi permission config without clobbering user edits.
pub fn sync_extensions(home: &Path) -> Result<Vec<PathBuf>> {
    let ext_root = home.join("extensions");
    ensure_private_dir(&ext_root)?;
    let perm_cfg = ext_root.join("pi-permission-system/config.json");
    if sync_embedded_file(&perm_cfg, EMBEDDED_PERM_CFG, 0o600, false)? {
        return Ok(vec![perm_cfg]);
    }
    Ok(Vec::new())
}

pub fn native_selection(home: &Path) -> Option<String> {
    let text = fs::read_to_string(home.join("settings.json")).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    if val.get("defaultProvider").and_then(|v| v.as_str()) == Some(PI_PROVIDER) {
        return val
            .get("defaultModel")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    None
}

// PI_CODING_AGENT_DIR contains sessions and extensions too. Never prune its
// provider list to enforce a temporary launch policy.
fn read_profile(path: &Path) -> Result<Value> {
    if path.is_symlink() {
        return Err(Error::msg("Pi settings are linked. Use a separate LLM_HARNESS_HOME."));
    }
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|_| Error::msg(format!("Invalid Pi JSON in {}. Settings unchanged.", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.into()),
    }
}

fn check_provider(provider: &str, cloud: &CloudPolicy) -> Result<()> {
    if provider == PI_PROVIDER || cloud.allows(provider)
        || cloud.allowed_native_ids(HARNESS_NAME).iter().any(|p| p.eq_ignore_ascii_case(provider))
    {
        return Ok(());
    }
    Err(Error::msg("Pi provider conflicts with the cloud policy. Allow trusted providers with --allow-cloud or use a separate LLM_HARNESS_HOME."))
}

pub fn configure(
    home: &Path,
    models: &[ModelInfo],
    endpoint: &EndpointConfig,
    cloud: &CloudPolicy,
    _paths: &HarnessPaths,
    sync_bundled_extensions: bool,
) -> Result<()> {
    configure_inner(home, models, endpoint, cloud, sync_bundled_extensions, false)
}

fn configure_inner(
    home: &Path,
    models: &[ModelInfo],
    endpoint: &EndpointConfig,
    cloud: &CloudPolicy,
    sync_bundled_extensions: bool,
    preserve_default: bool,
) -> Result<()> {
    let mut entries = Vec::with_capacity(models.len());
    for m in harness_core::order::display_order(models) {
        let modalities: Vec<&str> = m
            .input_modalities
            .iter()
            .filter(|x| matches!(x.as_str(), "text" | "image"))
            .map(|s| s.as_str())
            .collect();
        let has_reasoning = m
            .reasoning
            .as_ref()
            .map(|r| !r.options.is_empty())
            .unwrap_or(false);
        let mut entry = json!({
            "id": m.id,
            "name": m.display_name(),
            "contextWindow": m.context_window,
            "maxTokens": m.max_output_tokens,
            "reasoning": has_reasoning,
            "input": if modalities.is_empty() { vec!["text"] } else { modalities },
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
        });
        if let Some(ref prof) = m.reasoning
            && !prof.options.is_empty() {
                let mut tmap = serde_json::Map::new();
                for tier in ["minimal", "low", "medium", "high", "xhigh", "max"] {
                    if prof.options.contains_key(tier) {
                        tmap.insert(tier.into(), json!(tier));
                    } else {
                        tmap.insert(tier.into(), Value::Null);
                    }
                }
                tmap.insert(
                    "off".into(),
                    if prof.options.contains_key("none") {
                        json!("none")
                    } else {
                        Value::Null
                    },
                );
                if prof.options.contains_key("thinking") && !prof.options.contains_key("high") {
                    tmap.insert("high".into(), json!("thinking"));
                }
                entry["thinkingLevelMap"] = Value::Object(tmap);
            }
        entries.push(entry);
    }

    let models_path = home.join("models.json");
    let mut data = read_profile(&models_path)?;
    let providers = data.as_object_mut()
        .and_then(|root| root.entry("providers").or_insert_with(|| json!({})).as_object_mut())
        .ok_or_else(|| Error::msg("Invalid Pi models.json or providers section. Settings unchanged."))?;
    for (provider, entry) in providers.iter() {
        check_provider(provider, cloud)?;
        if !entry.is_object() {
            return Err(Error::msg("Invalid provider settings. Settings unchanged."));
        }
        if provider == PI_PROVIDER && entry["apiKey"] != "$LLM_GATEWAY_API_KEY" {
            return Err(Error::msg("Pi already has a custom llm-local provider. Use a separate LLM_HARNESS_HOME."));
        }
    }

    let mut local_provider = json!({
        "api": "openai-completions",
        "baseUrl": endpoint.normalized_base_url(),
        "apiKey": "$LLM_GATEWAY_API_KEY",
        "compat": {
            "supportsDeveloperRole": endpoint.compat.developer_role,
            "supportsUsageInStreaming": true,
            "supportsReasoningEffort": true,
        },
        "models": entries,
    });

    if !endpoint.headers.is_empty() {
        local_provider["headers"] = json!(endpoint.headers);
    }
    let models_changed = providers.get(PI_PROVIDER) != Some(&local_provider);
    providers.insert(PI_PROVIDER.into(), local_provider);

    let settings_path = home.join("settings.json");
    let mut settings = read_profile(&settings_path)?;
    let original_settings = settings.clone();
    let s_obj = settings
        .as_object_mut()
        .ok_or_else(|| Error::msg("Invalid pi settings.json"))?;
    s_obj.insert("enableInstallTelemetry".into(), json!(false));

    let valid_ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    let prev_prov = s_obj
        .get("defaultProvider")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let prev_model = s_obj
        .get("defaultModel")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    if s_obj.get("defaultProvider").is_some_and(|v| !v.is_string())
        || s_obj.get("defaultModel").is_some_and(|v| !v.is_string())
    {
        return Err(Error::msg("Invalid Pi model selection. Settings unchanged."));
    }
    if let Some(provider) = &prev_prov {
        check_provider(provider, cloud)?;
    }
    if let Some(patterns) = s_obj.get("enabledModels").and_then(Value::as_array) {
        for pattern in patterns.iter().filter_map(Value::as_str) {
            if let Some((provider, _)) = pattern.split_once('/') {
                check_provider(provider, cloud)?;
            }
        }
    }
    let keep_cloud_default = prev_prov.as_deref().is_some_and(|p| p != PI_PROVIDER);

    if !preserve_default && !keep_cloud_default && let Some(default) = models.iter().find(|m| m.listed()) {
        let still_valid = prev_prov.as_deref() == Some(PI_PROVIDER)
            && prev_model
                .as_deref()
                .map(|m| valid_ids.contains(&m))
                .unwrap_or(false);
        if !still_valid {
            s_obj.insert("defaultProvider".into(), json!(PI_PROVIDER));
            s_obj.insert("defaultModel".into(), json!(default.id));
        }
    }
    // Validate both files and every policy decision before writing either one.
    ensure_private_dir(home)?;
    if sync_bundled_extensions {
        sync_extensions(home)?;
    }
    if models_changed {
        write_json_pretty(&models_path, &data, 0o600)?;
    }
    if settings != original_settings {
        write_json_pretty(&settings_path, &settings, 0o600)?;
    }
    Ok(())
}

pub fn build_env(
    inherited: &BTreeMap<String, String>,
    home: &Path,
    api_key: &str,
    cloud: &CloudPolicy,
    paths: &HarnessPaths,
) -> Result<BTreeMap<String, String>> {
    let mut env = build_private_env(HARNESS_NAME, inherited, cloud, paths, &[])?;
    env.insert("PI_CODING_AGENT_DIR".into(), home.display().to_string());
    env.insert("LLM_GATEWAY_API_KEY".into(), api_key.to_string());
    Ok(env)
}

pub fn install(paths: &HarnessPaths, _cfg: &WorkspaceConfig) -> Result<()> {
    let _lock = FileLock::acquire(&paths.lock_file("install-pi"))?;
    let info = npm_package_info(PI_PACKAGE, "latest")?;
    let version = info
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::msg("Pi npm metadata missing version"))?
        .to_string();

    let root = paths.install_root(HARNESS_NAME);
    if let Some(cur) = current_receipt(&root)
        && cur.version == version && current_binary(&root, HARNESS_NAME).is_ok() {
            println!("Pi already includes {version}");
            return Ok(());
        }

    let runtime = Node::for_package(&info)?;
    let stage = create_stage_dir(&root)?;
    let spec = format!("{PI_PACKAGE}@{version}");
    println!("Installing {spec}...");
    if let Err(err) = npm_install_into(&runtime, &stage, std::slice::from_ref(&spec), &["--install-strategy=nested"]) {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    let rel_bin = format!("node_modules/{PI_PACKAGE}/dist/cli.js");
    let bin = stage.join(&rel_bin);
    if !bin.is_file() {
        let _ = fs::remove_dir_all(&stage);
        return Err(Error::msg(format!("Pi install missing {rel_bin}")));
    }

    let tmp = tempfile::Builder::new().prefix("pi-check-").tempdir()?;
    let mut check_env = build_env(
        &current_env(),
        tmp.path(),
        "fixture-key",
        &CloudPolicy::default(),
        paths,
    )?;
    runtime.apply(&mut check_env);
    let out = Command::new(&runtime.binary)
        .args([bin.to_string_lossy().as_ref(), "--version"])
        .env_clear()
        .envs(&check_env)
        .output()?;
    if !out.status.success() || !String::from_utf8_lossy(&out.stdout).contains(&version) {
        let _ = fs::remove_dir_all(&stage);
        return Err(Error::msg("Pi candidate failed --version check"));
    }

    let receipt = Receipt {
        version: version.clone(),
        source: Some("npm".into()),
        integrity: info
            .get("dist")
            .and_then(|d| d.get("integrity"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        binary: rel_bin,
        installed_at: now_secs(),
        validation: Some("npm-version-check".into()),
        ..Default::default()
    };
    activate(&root, &stage, &receipt)?;
    println!("Pi {version} verified and activated");
    Ok(())
}

// A qualified model can name a native provider. Never invent a local model
// that would change that routing decision. Use --provider llm-local for a
// qualified unlisted ID, or use the llm-local/ prefix.
fn explicit_endpoint_model(native: &WrapperFlags) -> Option<&str> {
    let id = native.model.as_deref()?;
    match native.provider.as_deref() {
        Some(PI_PROVIDER) => Some(id),
        Some(_) => None,
        None => match id.split_once('/') {
            Some((PI_PROVIDER, bare)) => Some(bare),
            Some(_) => None,
            None => Some(id),
        },
    }
}

// Pi accepts both --provider NAME --model vendor/id and --model NAME/id.
// An explicit provider owns the entire model string, including any slashes.
fn native_route(
    native: &WrapperFlags,
    models: &[ModelInfo],
    cloud: &CloudPolicy,
    passthrough: &mut Vec<String>,
) -> Result<bool> {
    if let Some(provider) = &native.provider {
        check_provider(provider, cloud)?;
        return Ok(provider != PI_PROVIDER);
    }
    if let Some(id) = native.model.as_deref() && let Some((prefix, _)) = id.split_once('/') {
        if models.iter().any(|m| m.id == id) {
            // A qualified local model ID might also look like a cloud route.
            passthrough.splice(..0, ["--provider".to_owned(), PI_PROVIDER.to_owned()]);
        } else {
            check_provider(prefix, cloud)?;
            return Ok(prefix != PI_PROVIDER);
        }
    }
    Ok(false)
}

fn apply_effort(args: &mut Vec<String>, raw: &str, models: &[ModelInfo], home: &Path) -> Result<()> {
    // Pi owns --model. Inspect it without removing it from the native CLI.
    let native = parse_wrapper_flags(args, true, true)?;
    let selected = native.model.or_else(|| native_selection(home)).unwrap_or_default();
    let id = selected.strip_prefix(PI_PROVIDER)
        .and_then(|s| s.strip_prefix('/')).unwrap_or(&selected);
    let profile = if native.provider.as_deref().is_some_and(|p| p != PI_PROVIDER) {
        None
    } else {
        models.iter().find(|m| m.id == id).and_then(|m| m.reasoning.as_ref())
    };
    if let Some(level) = resolve_effort(Some(raw), profile, id)? {
        args.splice(..0, ["--thinking".to_owned(), to_thinking_tier(&level)]);
    }
    Ok(())
}

#[test]
fn explicit_provider_owns_qualified_model_and_effort() {
    let mut args = ["--provider", "openrouter", "--model", "vendor/model"].map(String::from).to_vec();
    let native = parse_wrapper_flags(&args, true, true).unwrap();
    let policy = CloudPolicy::resolve(&Default::default(), None, &["openrouter".into()]);
    assert_eq!(explicit_endpoint_model(&native), None);
    assert!(native_route(&native, &[], &policy, &mut args).unwrap());
    assert!(native_route(&native, &[], &CloudPolicy::default(), &mut args).is_err());

    let mut local = ModelInfo::synthetic("vendor/model", &Default::default(), &[]);
    local.reasoning = Some(harness_core::reasoning::ReasoningProfile {
        range: None,
        default: Some("low".into()),
        options: [("low".into(), Default::default())].into(),
    });
    let models = [local];
    apply_effort(&mut args, "high", &models, Path::new(".")).unwrap();
    assert_eq!(args, ["--thinking", "high", "--provider", "openrouter", "--model", "vendor/model"]);

    let mut local_args = vec!["--model".into(), "vendor/model".into()];
    let native = parse_wrapper_flags(&local_args, true, true).unwrap();
    assert_eq!(explicit_endpoint_model(&native), None);
    assert_eq!(explicit_endpoint_model(&WrapperFlags {
        provider: Some(PI_PROVIDER.into()), ..native.clone()
    }), Some("vendor/model"));
    assert!(native_route(&native, &[], &policy, &mut local_args).is_err());
    assert!(!native_route(&native, &models, &policy, &mut local_args).unwrap());
    assert_eq!(local_args, ["--provider", PI_PROVIDER, "--model", "vendor/model"]);
    assert!(apply_effort(&mut local_args, "high", &models, Path::new(".")).is_err());
}

#[test]
fn effort_preserves_native_model_and_prompt() {
    for (level, expected) in [("none", "off"), ("thinking", "high"), ("medium", "medium")] {
        let mut args = vec!["--model".into(), "vendor/model".into(), "-p".into(), "hello".into()];
        apply_effort(&mut args, level, &[], Path::new(".")).unwrap();
        assert_eq!(args, ["--thinking", expected, "--model", "vendor/model", "-p", "hello"]);
    }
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
        let home = ctx.paths.harness_home(HARNESS_NAME);
        let current = native_selection(&home);
        let payload = build_orca_picker_payload(
            &models,
            current.as_deref(),
            |id| format!("{PI_PROVIDER}/{id}"),
            true,
        );
        println!("{}", serde_json::to_string(&payload)?);
        return Ok(0);
    }

    if args.first().map(|s| s.as_str()) == Some("sync-extensions") {
        let paths = HarnessPaths::resolve();
        let home = paths.harness_home(HARNESS_NAME);
        let synced = sync_extensions(&home)?;
        if synced.is_empty() {
            println!("Pi permission config already exists in {}", home.join("extensions").display());
        } else {
            for p in synced {
                println!("synced {}", p.display());
            }
        }
        return Ok(0);
    }

    if let Some(code) = handle_common_subcommand(HARNESS_NAME, args, install)? {
        return Ok(code);
    }

    let ctx = LaunchContext::load(HARNESS_NAME, args, false, false)?;
    let home = ctx.paths.harness_home(HARNESS_NAME);
    let cli_js = current_binary(&ctx.paths.install_root(HARNESS_NAME), HARNESS_NAME)?;
    let runtime = Node::installed(&ctx.paths, HARNESS_NAME, PI_PACKAGE)?;
    let auth = resolve_auth(&ctx.endpoint, &ctx.paths)?;

    let mut passthrough = ctx.flags.passthrough.clone();
    if !is_meta_flag(&passthrough) {
        let sync_ext = ctx
            .config
            .harnesses
            .get(HARNESS_NAME)
            .and_then(|h| h.sync_extensions)
            .unwrap_or(true);
        let native = parse_wrapper_flags(&passthrough, true, true)?;
        let explicit = explicit_endpoint_model(&native);
        let mut models = ctx.launch_inventory_for(true, explicit)?;
        let native_provider = native_route(&native, &models, &ctx.cloud, &mut passthrough)?;
        if native_provider && ctx.flags.pick_model {
            return Err(Error::msg("Pi's local picker cannot select a native cloud model."));
        }
        let saved = native_selection(&home);
        let requested = native.model.as_deref().or(saved.as_deref())
            .map(|id| id.strip_prefix(PI_PROVIDER).and_then(|s| s.strip_prefix('/')).unwrap_or(id));
        let listing = passthrough.iter().any(|arg| arg == "--list-models");
        let requested = requested.filter(|_| !native_provider && !ctx.flags.pick_model && !listing);
        let preserve_default = models.iter().any(|m| !m.listed() && saved.as_ref() == Some(&m.id));
        harness_core::contract::retain_launch_models(&mut models, requested)?;
        configure_inner(&home, &models, &ctx.endpoint, &ctx.cloud, sync_ext, preserve_default)?;
        if ctx.flags.pick_model {
            let sel = select_model(
                &mut models,
                native_selection(&home).as_deref(),
                None,
                true,
                ctx.flags.allow_unknown_model,
                &ctx.config.defaults,
                &ctx.config.model_overrides,
            )?;
            let mut next = vec![
                "--provider".into(),
                PI_PROVIDER.into(),
                "--model".into(),
                sel,
            ];
            next.extend(passthrough);
            passthrough = next;
        }
        if let Some(raw) = ctx.flags.effort.as_deref() {
            apply_effort(&mut passthrough, raw, &models, &home)?;
        }
    } else {
        ensure_private_dir(&home)?;
    }

    let mut env = build_env(
        &current_env(),
        &home,
        auth.client_key(),
        &ctx.cloud,
        &ctx.paths,
    )?;

    let mut node_args = vec![cli_js.display().to_string()];
    node_args.extend(passthrough);
    runtime.apply(&mut env);
    exec_replace(&runtime.binary, &node_args, &env)
}
