//! Mistral Vibe (`mistral-vibe`) — isolated, cross-platform, endpoint-agnostic harness.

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
use harness_core::fixture::{FixtureConfig, FixtureServer};
use harness_core::flags::is_meta_flag;
use harness_core::http_client::get_json_follow;
use harness_core::installer::{
    activate, create_stage_dir, current_acp_binary, current_binary, current_receipt, now_secs,
    Receipt,
};
use harness_core::paths::HarnessPaths;
use harness_core::platform::{
    atomic_write_str, current_env, ensure_private_dir, exec_replace, which, FileLock,
};
use harness_core::privacy::build_private_env;
use harness_core::reasoning::{resolve_effort, to_thinking_tier, ReasoningProfile};
use harness_core::{Error, Result};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

pub const HARNESS_NAME: &str = "vibe";
pub const VIBE_PROVIDER: &str = "llm";
const VIBE_PACKAGE: &str = "mistral-vibe";
const MAX_AUTO_COMPACT: u64 = 400_000;
const COMPACTION_REASONING_LIMIT: i64 = 8000;

pub fn native_selection(home: &Path) -> Option<String> {
    let text = fs::read_to_string(home.join("config.toml")).ok()?;
    let val: toml::Value = toml::from_str(&text).ok()?;
    val.get("active_model")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn auto_compact_threshold(model: &ModelInfo) -> u64 {
    let ceiling = (model.context_window * 9 / 10).max(1);
    if let Some(hint) = model.auto_compact_threshold
        && hint > 0 {
            return hint.min(ceiling);
        }
    ceiling.min(MAX_AUTO_COMPACT)
}

fn thinking_levels(profile: Option<&ReasoningProfile>) -> (String, Vec<String>) {
    let Some(prof) = profile.filter(|p| !p.options.is_empty()) else {
        return ("off".into(), vec!["off".into()]);
    };
    let mut levels = Vec::new();
    for key in prof.options.keys() {
        let mapped = to_thinking_tier(key);
        if !levels.contains(&mapped) {
            levels.push(mapped);
        }
    }
    let def = prof
        .default
        .as_deref()
        .map(to_thinking_tier)
        .filter(|d| levels.contains(d))
        .unwrap_or_else(|| levels[0].clone());
    (def, levels)
}

fn profile_error() -> Error {
    Error::msg("Invalid Vibe config.toml. Settings unchanged.")
}

fn policy_conflict() -> Error {
    Error::msg(
        "Saved Vibe providers or model preferences conflict with the launch policy. Allow trusted providers explicitly or use an isolated LLM_HARNESS_HOME.",
    )
}

fn take_tables(doc: &mut DocumentMut, key: &str) -> Result<ArrayOfTables> {
    // Native Vibe accepts both inline lists and arrays of tables.
    match doc.remove(key) {
        None => Ok(ArrayOfTables::new()),
        Some(item) if item.as_array().is_some_and(Array::is_empty) => Ok(ArrayOfTables::new()),
        Some(item) => item.into_array_of_tables().map_err(|_| profile_error()),
    }
}

fn update_allowed_models(
    doc: &mut DocumentMut,
    generated: &[&str],
    models: &[ModelInfo],
    effective: Option<&str>,
    cloud: &CloudPolicy,
) -> Result<()> {
    // Mark generated lists so a user list cannot silently turn into a managed
    // list if the endpoint catalog later happens to contain those same names.
    const MANAGED: &str = " # managed by llm-harnesses";
    if let Some(item) = doc.get("allowed_models") {
        let list = item.as_array().ok_or_else(profile_error)?;
        let managed = list.decor().suffix().and_then(|s| s.as_str()) == Some(MANAGED)
            && list
                .iter()
                .map(|v| v.as_str())
                .eq(generated.iter().copied().map(Some));
        if !managed {
            if effective.is_some_and(|id| !list.iter().any(|v| v.as_str() == Some(id))) {
                return Err(policy_conflict());
            }
            return Ok(());
        }
    }
    if cloud.is_local_only() {
        let mut allowed = Array::new();
        for model in models {
            allowed.push(model.id.as_str());
        }
        allowed.decor_mut().set_suffix(MANAGED);
        doc["allowed_models"] = value(allowed);
    } else {
        doc.remove("allowed_models");
    }
    Ok(())
}

fn check_model_policy(
    doc: &mut DocumentMut,
    providers: &mut ArrayOfTables,
    saved_models: &mut ArrayOfTables,
    models: &[ModelInfo],
    effective: Option<&str>,
    cloud: &CloudPolicy,
) -> Result<()> {
    let mut owned = false;
    for table in providers.iter() {
        let name = table
            .get("name")
            .and_then(Item::as_str)
            .ok_or_else(profile_error)?;
        if name == VIBE_PROVIDER {
            if owned
                || table.get("api_key_env_var").and_then(Item::as_str) != Some("LLM_GATEWAY_API_KEY")
            {
                return Err(Error::msg(
                    "Vibe already has a custom 'llm' provider. Use an isolated LLM_HARNESS_HOME.",
                ));
            }
            owned = true;
        } else if !cloud.allows(name) {
            return Err(policy_conflict());
        }
    }

    let mut generated = Vec::new();
    let mut available: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    for table in saved_models.iter() {
        let provider = table
            .get("provider")
            .and_then(Item::as_str)
            .ok_or_else(profile_error)?;
        let name = table
            .get("alias")
            .or_else(|| table.get("name"))
            .and_then(Item::as_str)
            .ok_or_else(profile_error)?;
        if provider == VIBE_PROVIDER {
            if !owned {
                return Err(policy_conflict());
            }
            generated.push(name);
        } else {
            if !cloud.allows(provider) || available.contains(&name) {
                return Err(policy_conflict());
            }
            available.push(name);
        }
    }

    update_allowed_models(doc, &generated, models, effective, cloud)?;

    if !cloud.allows("mistral") {
        let util = doc
            .entry("utility_models")
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or_else(profile_error)?;
        for (_, role) in util.iter() {
            let id = role.as_str().ok_or_else(profile_error)?;
            if id != "active" && !available.contains(&id) {
                return Err(policy_conflict());
            }
        }
        for role in ["title", "smart_approve", "prompt_suggestion"] {
            if !util.contains_key(role) {
                util.insert(role, value("active"));
            }
        }
    }

    providers.retain(|t| t.get("name").and_then(Item::as_str) != Some(VIBE_PROVIDER));
    saved_models.retain(|t| t.get("provider").and_then(Item::as_str) != Some(VIBE_PROVIDER));
    Ok(())
}

pub fn configure(
    home: &Path,
    models: &[ModelInfo],
    selected: Option<&str>,
    endpoint: &EndpointConfig,
    cloud: &CloudPolicy,
) -> Result<PathBuf> {
    ensure_private_dir(home)?;
    let cfg_path = home.join("config.toml");

    // Preserve user preferences in existing config.toml (e.g. enable_mcp, approval modes).
    if cfg_path.is_symlink() {
        return Err(Error::msg(
            "Vibe config.toml is a link. Use an isolated LLM_HARNESS_HOME.",
        ));
    }
    let mut doc = match fs::read_to_string(&cfg_path) {
        Ok(text) => text.parse::<DocumentMut>().map_err(|_| profile_error())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DocumentMut::new(),
        Err(e) => return Err(e.into()),
    };
    let saved = doc
        .get("active_model")
        .and_then(Item::as_str)
        .map(str::to_owned);
    let effective = selected
        .map(|s| s.to_string())
        .or_else(|| saved.filter(|s| models.iter().any(|m| m.id == *s)))
        .or_else(|| models.first().map(|m| m.id.clone()));

    if !doc.contains_key("compaction_reasoning_limit_tokens") {
        doc["compaction_reasoning_limit_tokens"] = value(COMPACTION_REASONING_LIMIT);
    }
    if let Some(ref eff) = effective {
        doc["active_model"] = value(eff.as_str());
    }

    let mut providers = take_tables(&mut doc, "providers")?;
    let mut model_tables = take_tables(&mut doc, "models")?;
    check_model_policy(
        &mut doc,
        &mut providers,
        &mut model_tables,
        models,
        effective.as_deref(),
        cloud,
    )?;

    let allow_mistral_cloud = cloud.allows("mistral");
    doc["enable_model_catalog"] = value(allow_mistral_cloud);
    doc["enable_builtin_models"] = value(allow_mistral_cloud);
    // Provider opt-in must not itself enable remote tools or plugins.
    if !allow_mistral_cloud {
        for key in [
            "enable_connectors",
            "experimental_enable_document_library_connector",
            "experimental_enable_mistral_mcp_connector",
            "experimental_enable_registry_skills",
            "experimental_enable_remote_plugins",
        ] {
            doc[key] = value(false);
        }
    }

    // Always keep vendor telemetry and update checks off.
    doc["enable_telemetry"] = value(false);
    doc["enable_otel"] = value(false);
    doc["enable_update_checks"] = value(false);

    doc.entry("experiments")
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(profile_error)?
        .insert("enable", value(false));

    let mut prov = Table::new();
    prov["name"] = value(VIBE_PROVIDER);
    prov["api_base"] = value(endpoint.normalized_base_url());
    prov["api_key_env_var"] = value("LLM_GATEWAY_API_KEY");
    prov["api_style"] = value("openai");
    prov["backend"] = value("generic");
    if !endpoint.headers.is_empty() {
        let mut headers = toml_edit::InlineTable::new();
        for (k, v) in &endpoint.headers {
            headers.insert(k, v.as_str().into());
        }
        prov["extra_headers"] = value(headers);
    }
    providers.push(prov);
    doc["providers"] = Item::ArrayOfTables(providers);

    for m in harness_core::order::display_order(models) {
        let (thinking, levels) = thinking_levels(m.reasoning.as_ref());
        let mut t = Table::new();
        t["name"] = value(m.id.as_str());
        t["provider"] = value(VIBE_PROVIDER);
        t["alias"] = value(m.id.as_str());
        t["max_context_length"] = value(m.context_window as i64);
        t["max_output_tokens"] = value(m.max_output_tokens as i64);
        t["supports_images"] = value(m.input_modalities.iter().any(|x| x == "image"));
        t["thinking"] = value(thinking);
        let mut lvl_arr = Array::new();
        for l in levels {
            lvl_arr.push(l);
        }
        t["thinking_levels"] = value(lvl_arr);
        t["auto_compact_threshold"] = value(auto_compact_threshold(m) as i64);
        t["input_price"] = value(0.0);
        t["output_price"] = value(0.0);
        if let Some(ref sampling) = m.sampling_defaults {
            for key in ["temperature", "top_p"] {
                if let Some(&v) = sampling.get(key) {
                    t[key] = value(v);
                }
            }
        }
        model_tables.push(t);
    }
    doc["models"] = Item::ArrayOfTables(model_tables);

    let rendered = doc.to_string();
    // Validate serialized TOML round-trips cleanly.
    let _: toml::Value = toml::from_str(&rendered).map_err(|_| profile_error())?;
    atomic_write_str(&cfg_path, &rendered, 0o600)?;
    Ok(cfg_path)
}

pub fn build_env(
    inherited: &BTreeMap<String, String>,
    home: &Path,
    api_key: &str,
    cloud: &CloudPolicy,
    paths: &HarnessPaths,
) -> Result<BTreeMap<String, String>> {
    let mut env = build_private_env(HARNESS_NAME, inherited, cloud, paths, &["VIBE_"])?;
    env.insert("VIBE_HOME".into(), home.display().to_string());
    env.insert("VIBE_DISABLE_EXTERNAL_MONITORING".into(), "1".into());
    env.insert("LLM_GATEWAY_API_KEY".into(), api_key.to_string());
    Ok(env)
}

fn validate_candidate(bin: &Path, expected_version: &str, paths: &HarnessPaths) -> Result<()> {
    let server = FixtureServer::start(FixtureConfig::openai(
        "fixture-model",
        Some("fixture-not-a-secret".into()),
    ))?;
    let tmp = tempfile::Builder::new().prefix("vibe-check-").tempdir()?;
    let home = tmp.path().join("vibe-home");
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

    let ver = Command::new(bin)
        .arg("--version")
        .current_dir(tmp.path())
        .env_clear()
        .envs(&env)
        .output()?;
    if !ver.status.success() || !String::from_utf8_lossy(&ver.stdout).contains(expected_version) {
        return Err(Error::msg("Vibe candidate reported unexpected version"));
    }

    let prompt = Command::new(bin)
        .args(["--trust", "--model", "fixture-model", "--prompt", "Reply OK."])
        .current_dir(tmp.path())
        .env_clear()
        .envs(&env)
        .output()?;
    if !prompt.status.success()
        || !String::from_utf8_lossy(&prompt.stdout).contains("OK")
        || server.requests().is_empty()
    {
        return Err(Error::msg("Vibe local OpenAI fixture validation failed"));
    }
    Ok(())
}

/// Cross-platform Vibe install via `uv tool install` (works on Linux, macOS, and Windows!).
pub fn install(paths: &HarnessPaths, cfg: &WorkspaceConfig) -> Result<()> {
    let _lock = FileLock::acquire(&paths.lock_file("install-vibe"))?;
    let uv = which("uv").ok_or_else(|| {
        Error::msg("`uv` is required to install Vibe (mistral-vibe is a Python app). Install uv first.")
    })?;

    let meta = get_json_follow(&format!("https://pypi.org/pypi/{VIBE_PACKAGE}/json"), 30)?;
    let version = meta
        .get("info")
        .and_then(|i| i.get("version"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::msg("PyPI metadata for mistral-vibe is missing version"))?
        .to_string();

    let root = paths.install_root(HARNESS_NAME);
    if let Some(cur) = current_receipt(&root)
        && cur.version == version
            && current_binary(&root, HARNESS_NAME).is_ok()
            && current_acp_binary(&root, HARNESS_NAME).is_ok()
        {
            println!("Vibe already includes {version}");
            return Ok(());
        }

    let stage = create_stage_dir(&root)?;
    let tool_dir = stage.join("tools");
    let bin_dir = stage.join("bin");
    ensure_private_dir(&tool_dir)?;
    ensure_private_dir(&bin_dir)?;

    let py_ver = cfg
        .harnesses
        .get(HARNESS_NAME)
        .and_then(|h| h.python_version.as_deref())
        .unwrap_or("3.12");

    println!("Installing {VIBE_PACKAGE} {version} via uv (Python {py_ver})...");
    let mut uv_cmd = Command::new(&uv);
    harness_core::privacy::installer_ca(&mut uv_cmd, paths, "SSL_CERT_FILE")?;
    let status = uv_cmd
        .args([
            "tool",
            "install",
            "--force",
            "--python",
            py_ver,
            &format!("{VIBE_PACKAGE}=={version}"),
        ])
        .env("UV_TOOL_DIR", &tool_dir)
        .env("UV_TOOL_BIN_DIR", &bin_dir)
        .env("UV_PYTHON_INSTALL_DIR", stage.join("python"))
        .status()?;

    if !status.success() {
        let _ = fs::remove_dir_all(&stage);
        return Err(Error::msg("uv tool install mistral-vibe failed"));
    }

    let rel_vibe = if cfg!(windows) { "bin/vibe.exe" } else { "bin/vibe" };
    let rel_acp = if cfg!(windows) {
        "bin/vibe-acp.exe"
    } else {
        "bin/vibe-acp"
    };
    let bin = stage.join(rel_vibe);
    if !bin.is_file() || !stage.join(rel_acp).is_file() {
        let _ = fs::remove_dir_all(&stage);
        return Err(Error::msg("Vibe installation did not produce vibe and vibe-acp binaries"));
    }

    println!("Validating Vibe against local OpenAI fixture...");
    if let Err(err) = validate_candidate(&bin, &version, paths) {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    let receipt = Receipt {
        version: version.clone(),
        source: Some("pypi".into()),
        binary: rel_vibe.into(),
        acp_binary: Some(rel_acp.into()),
        installed_at: now_secs(),
        validation: Some("local-openai-fixture".into()),
        ..Default::default()
    };
    activate(&root, &stage, &receipt)?;
    println!("Vibe {version} verified and activated");
    Ok(())
}

pub fn run_acp(args: &[String]) -> Result<i32> {
    if args == ["--orca-models-json"] {
        let ctx = LaunchContext::load(HARNESS_NAME, &[], false, false)?;
        let models = ctx.discover(false)?.generation_models();
        let home = ctx.paths.harness_home(HARNESS_NAME);
        let current = native_selection(&home);
        let payload = build_orca_picker_payload(&models, current.as_deref(), |id| id.to_string(), true);
        println!("{}", serde_json::to_string(&payload)?);
        return Ok(0);
    }

    let ctx = LaunchContext::load(HARNESS_NAME, args, true, false)?;
    let home = ctx.paths.harness_home(HARNESS_NAME);
    let executable = current_acp_binary(&ctx.paths.install_root(HARNESS_NAME), HARNESS_NAME)?;
    let auth = resolve_auth(&ctx.endpoint, &ctx.paths)?;
    let mut models = ctx.launch_inventory(true)?;
    let saved = native_selection(&home);
    let selected = select_model(
        &mut models,
        saved.as_deref(),
        ctx.flags.model.as_deref(),
        false,
        ctx.flags.allow_unknown_model,
        &ctx.config.defaults,
        &ctx.config.model_overrides,
    )?;
    configure(&home, &models, Some(&selected), &ctx.endpoint, &ctx.cloud)?;
    let env = build_env(
        &current_env(),
        &home,
        auth.client_key(),
        &ctx.cloud,
        &ctx.paths,
    )?;
    exec_replace(&executable, &[], &env)
}

pub fn run(raw_args: &[String]) -> Result<i32> {
    let args = if raw_args.first().map(|s| s.as_str()) == Some("--") {
        &raw_args[1..]
    } else {
        raw_args
    };

    if args == ["--orca-models-json"] {
        return run_acp(args);
    }
    if args.first().map(|s| s.as_str()) == Some("--acp") {
        return run_acp(&args[1..]);
    }
    if let Some(code) = handle_common_subcommand(HARNESS_NAME, args, install)? {
        return Ok(code);
    }

    let ctx = LaunchContext::load(HARNESS_NAME, args, true, false)?;
    let home = ctx.paths.harness_home(HARNESS_NAME);
    let executable = current_binary(&ctx.paths.install_root(HARNESS_NAME), HARNESS_NAME)?;
    let auth = resolve_auth(&ctx.endpoint, &ctx.paths)?;

    let sub = ctx
        .flags
        .passthrough
        .first()
        .filter(|a| !a.starts_with('-'))
        .map(|s| s.as_str())
        .unwrap_or("");
    if is_meta_flag(&ctx.flags.passthrough) || matches!(sub, "config" | "help") {
        let env = build_env(
            &current_env(),
            &home,
            auth.client_key(),
            &ctx.cloud,
            &ctx.paths,
        )?;
        return exec_replace(&executable, &ctx.flags.passthrough, &env);
    }

    let mut models = ctx.launch_inventory(true)?;
    let saved = native_selection(&home);
    let selected = select_model(
        &mut models,
        saved.as_deref(),
        ctx.flags.model.as_deref(),
        ctx.flags.pick_model,
        ctx.flags.allow_unknown_model,
        &ctx.config.defaults,
        &ctx.config.model_overrides,
    )?;

    let chosen = models.iter().find(|m| m.id == selected);
    let resolved_eff = resolve_effort(
        ctx.flags.effort.as_deref(),
        chosen.and_then(|m| m.reasoning.as_ref()),
        &selected,
    )?;

    configure(&home, &models, Some(&selected), &ctx.endpoint, &ctx.cloud)?;

    let mut final_args = Vec::new();
    if ctx.flags.model.is_some() || ctx.flags.pick_model {
        final_args.push("--model".into());
        final_args.push(selected);
    }
    if let Some(ref eff) = resolved_eff {
        final_args.push("--thinking".into());
        final_args.push(to_thinking_tier(eff));
    }
    final_args.extend(ctx.flags.passthrough.iter().cloned());

    let env = build_env(
        &current_env(),
        &home,
        auth.client_key(),
        &ctx.cloud,
        &ctx.paths,
    )?;
    exec_replace(&executable, &final_args, &env)
}
