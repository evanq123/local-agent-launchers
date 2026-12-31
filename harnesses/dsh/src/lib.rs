//! DeepSeek Harness (`@deepseek-ai/dsh`) — isolated, endpoint-agnostic harness.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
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
use harness_core::installer::{
    activate, create_stage_dir, current_binary, current_receipt, now_secs, npm_install_into,
    npm_package_info, Receipt,
};
use harness_core::node::Node;
use harness_core::paths::HarnessPaths;
use harness_core::platform::{
    chmod_executable, current_env, ensure_private_dir, exec_replace, write_json_pretty,
    atomic_write_str, FileLock,
};
use harness_core::privacy::build_private_env;
use harness_core::reasoning::{resolve_effort, to_thinking_tier};
use harness_core::{Error, Result};
use serde_json::{json, Value};

pub const HARNESS_NAME: &str = "dsh";
pub const DSH_PROVIDER: &str = "llm";
const DSH_PACKAGE: &str = "@deepseek-ai/dsh";
const DSH_BINARY_REL: &str = "node_modules/@deepseek-ai/dsh/lib/bin.js";
const DSH_SPAWN_HELPER_REL: &str =
    "node_modules/@deepseek-ai/dsh-subprocess-local/scripts/ensure-spawn-helper.mjs";

const HOME_START: &str = "# >>> llm-harnesses-managed-dsh (managed; do not edit) >>>";
const HOME_END: &str = "# <<< llm-harnesses-managed-dsh <<<";
const WEB_START: &str = "# >>> llm-harnesses-managed-dsh-web (managed; do not edit) >>>";
const WEB_END: &str = "# <<< llm-harnesses-managed-dsh-web <<<";
const ACP_START: &str = "# >>> llm-harnesses-managed-dsh-acp (managed; do not edit) >>>";
const ACP_END: &str = "# <<< llm-harnesses-managed-dsh-acp <<<";

pub fn native_selection(home: &Path) -> Option<String> {
    let text = fs::read_to_string(home.join("selection.json")).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    val.get("model")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn native_effort(home: &Path) -> Option<String> {
    let text = fs::read_to_string(home.join("selection.json")).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    val.get("effort")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn prepare_patch(
    path: &Path,
    start_marker: &str,
    end_marker: &str,
    rows: &[Value],
    cloud: &CloudPolicy,
) -> Result<String> {
    let invalid = || Error::msg("Cannot safely merge DSH profile. Check cordis.patch.yml or use a separate LLM_HARNESS_HOME.");
    if path.is_symlink() {
        return Err(invalid());
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let existing = if text.trim() == "[]" { "" } else { &text };
    let mut inside = false;
    let mut offset = None;
    let mut native = String::new();
    for line in existing.split_inclusive('\n') {
        match line.trim_end() {
            marker if marker == start_marker && offset.is_none() => {
                inside = true;
                offset = Some(native.len());
            }
            marker if marker == end_marker && inside => inside = false,
            marker if marker == start_marker || marker == end_marker => return Err(invalid()),
            _ if inside => {}
            _ => native.push_str(line),
        }
    }
    if inside {
        return Err(invalid());
    }
    let patches: Option<Vec<Value>> = serde_yaml_ng::from_str(&native).map_err(|_| invalid())?;
    let mut custom_compaction = false;
    for patch in patches.unwrap_or_default() {
        custom_compaction |= patch["id"] == "compaction-basic"
            || patch["name"] == "@deepseek-ai/dsh-compaction-basic";
        if patch["id"] == "llm-pi-ai" && let Some(providers) = patch["config"].get("providers") {
            for name in providers.as_object().ok_or_else(invalid)?.keys() {
                if name == DSH_PROVIDER || !cloud.allows(name) {
                    return Err(Error::msg("DSH provider conflicts with launcher policy. Allow trusted providers explicitly or use a separate LLM_HARNESS_HOME."));
                }
            }
        }
    }
    let rows: Vec<_> = rows.iter()
        .filter(|row| !custom_compaction || row["id"] != "compaction-basic")
        .collect();
    let body = serde_yaml_ng::to_string(&rows).map_err(|_| invalid())?;
    let managed = format!("{start_marker}\n{body}{end_marker}\n");
    let mut output = native;
    if offset.is_none() && !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.insert_str(offset.unwrap_or(output.len()), &managed);
    serde_yaml_ng::from_str::<Vec<Value>>(&output).map_err(|_| invalid())?;
    Ok(output)
}

fn privacy_base_rows(cloud: &CloudPolicy) -> Vec<Value> {
    let mut rows = vec![
        json!({"id": "session-telemetry-otel", "disabled": true}),
        json!({"id": "otel", "disabled": true}),
        json!({"id": "session-log-deepseek", "disabled": true}),
        json!({"id": "plugin-package-inventory-deepseek", "disabled": true}),
        json!({"id": "web-search-deepseek", "disabled": true}),
        json!({"id": "web-deepseek-api", "disabled": true}),
    ];
    if !cloud.allows("deepseek") {
        rows.push(json!({"id": "llm-deepseek", "disabled": true}));
        rows.push(json!({"id": "llm-deepseek-account", "disabled": true}));
    }
    rows
}

fn privacy_web_rows() -> Vec<Value> {
    vec![
        json!({"id": "desktop-product-telemetry", "disabled": true}),
        json!({"id": "product-analytics", "disabled": true}),
        json!({"id": "ui-plugin-manager", "config": {"registryProbeEnabled": false}}),
    ]
}

fn reasoning_efforts_value(model: &ModelInfo) -> Value {
    let Some(ref prof) = model.reasoning else {
        return json!(false);
    };
    if prof.options.is_empty() {
        return json!(false);
    }
    let mut map = serde_json::Map::new();
    if prof.options.contains_key("none") {
        map.insert("off".into(), json!("none"));
    }
    for tier in ["minimal", "low", "medium", "high", "xhigh", "max"] {
        if prof.options.contains_key(tier) {
            map.insert(tier.into(), json!(tier));
        }
    }
    if prof.options.contains_key("thinking") && !prof.options.contains_key("high") {
        map.insert("high".into(), json!("thinking"));
    }
    if map.is_empty() {
        json!(false)
    } else {
        Value::Object(map)
    }
}

// Use the installed plugin's budget rules. The launcher version doesn't identify
// the DSH installation. Only the older rules subtract completion from pressure.
#[derive(Clone, Copy)]
enum Compaction {
    WithCompletion,
    WindowOnly,
}

impl Compaction {
    fn installed(binary: &Path) -> Option<Self> {
        // Managed entry point is @deepseek-ai/dsh/lib/bin.js. Prefer a nested
        // copy owned by dsh-base over the hoisted package when npm installs both.
        let scope = binary.ancestors().nth(3)?;
        let nested = scope.join("dsh-base/node_modules/@deepseek-ai/dsh-compaction-basic");
        let package = if nested.exists() {
            nested
        } else {
            scope.join("dsh-compaction-basic")
        };
        let manifest: Value =
            serde_json::from_slice(&fs::read(package.join("package.json")).ok()?).ok()?;
        if manifest["name"] != "@deepseek-ai/dsh-compaction-basic" {
            return None;
        }
        match manifest["version"].as_str()?.split('-').next()? {
            "0.3.0" => Some(Self::WithCompletion),
            "0.4.0" => Some(Self::WindowOnly),
            _ => None,
        }
    }

    fn policy(self, model: &ModelInfo) -> Option<Value> {
        let window = model.context_window;
        let remaining = window.checked_sub(model.max_output_tokens)?;
        if remaining < 2 {
            return None;
        }
        let headroom = match self {
            // Leave at least half the message budget for history, including the
            // native retained tail. Larger budgets keep the native 65,536.
            Self::WithCompletion if remaining < 131_072 => remaining / 2,
            // 0.4 reserves a quarter of summary room for estimation error.
            // Keep its 16,384-token summary floor and at least 1/4 for history.
            Self::WindowOnly if window <= 32_768 => {
                let room = window * 3 / 4;
                if room * 3 / 4 < 16_384 {
                    return None;
                }
                room
            }
            _ => return None,
        };
        Some(json!({"provider": DSH_PROVIDER, "model": model.id, "headroomTokens": headroom}))
    }
}

pub fn configure(
    home: &Path,
    models: &[ModelInfo],
    selected: Option<&str>,
    effort: Option<&str>,
    endpoint: &EndpointConfig,
    cloud: &CloudPolicy,
) -> Result<()> {
    configure_with_compaction(home, models, selected, effort, endpoint, cloud, None)
}

fn configure_with_compaction(
    home: &Path,
    models: &[ModelInfo],
    selected: Option<&str>,
    effort: Option<&str>,
    endpoint: &EndpointConfig,
    cloud: &CloudPolicy,
    compaction: Option<Compaction>,
) -> Result<()> {
    ensure_private_dir(home)?;
    let mut model_entries = Vec::with_capacity(models.len());
    for m in harness_core::order::display_order(models) {
        let modalities: Vec<&str> = m
            .input_modalities
            .iter()
            .filter(|x| matches!(x.as_str(), "text" | "image"))
            .map(|s| s.as_str())
            .collect();
        model_entries.push(json!({
            "id": m.id,
            "name": m.name,
            "contextWindow": m.context_window,
            "maxTokens": m.max_output_tokens,
            "input": if modalities.is_empty() { vec!["text"] } else { modalities },
            "reasoningEfforts": reasoning_efforts_value(m),
        }));
    }

    let mut rows = privacy_base_rows(cloud);
    let timeout_ms = (endpoint.generation_timeout_secs.max(1800) + 60) * 1000;
    if !model_entries.is_empty() {
        let mut adapter = json!({
            "id": "llm-pi-ai",
            "config": {
                "providers": {
                    DSH_PROVIDER: {
                        "displayName": format!("LLM Endpoint ({})", endpoint.name),
                        "api": "openai-completions",
                        "baseURL": endpoint.normalized_base_url(),
                        "apiKeyEnv": "LLM_GATEWAY_API_KEY",
                        "streamIdleTimeoutMs": timeout_ms,
                        "compat": {
                            "supportsDeveloperRole": endpoint.compat.developer_role,
                            "supportsUsageInStreaming": true,
                            "supportsReasoningEffort": true,
                        },
                        "models": model_entries,
                    }
                }
            }
        });
        if !endpoint.headers.is_empty() {
            adapter["config"]["providers"][DSH_PROVIDER]["headers"] = json!(endpoint.headers);
        }
        rows.push(adapter);
    }
    if let Some(plugin) = compaction {
        // A later ACP switch can target any advertised model, not just the initial pick.
        let policies: Vec<_> = models.iter().filter_map(|m| plugin.policy(m)).collect();
        if !policies.is_empty() {
            rows.push(json!({"id":"compaction-basic","config":{"modelPolicies":policies}}));
        }
    }

    let effective = selected
        .and_then(|s| models.iter().find(|m| m.id == s))
        .or_else(|| models.first());

    if let Some(m) = effective {
        let mut default_cfg = json!({"provider": DSH_PROVIDER, "model": m.id});
        let eff = effort
            .map(to_thinking_tier)
            .or_else(|| m.reasoning.as_ref().and_then(|r| r.default.as_deref()).map(to_thinking_tier));
        if let Some(ref e) = eff
            && reasoning_efforts_value(m)
                .as_object()
                .map(|o| o.contains_key(e))
                .unwrap_or(false)
            {
                default_cfg["reasoningEffort"] = json!(e);
            }
        rows.push(json!({"id": "agent-default-model", "config": default_cfg}));
    }

    // Validate all three files before replacing any of them.
    let home_patch = home.join("cordis.patch.yml");
    let web_patch = home.join("profiles/web/cordis.patch.yml");
    let mut updates = vec![
        (&home_patch, prepare_patch(&home_patch, HOME_START, HOME_END, &rows, cloud)?),
        (&web_patch, prepare_patch(&web_patch, WEB_START, WEB_END, &privacy_web_rows(), cloud)?),
    ];
    let acp_patch = home.join("profiles/acp/cordis.patch.yml");
    if let Some(m) = effective {
        let acp_rows = [json!({"id": "acp", "config": {"provider": DSH_PROVIDER, "model": m.id}})];
        updates.push((&acp_patch, prepare_patch(&acp_patch, ACP_START, ACP_END, &acp_rows, cloud)?));
    }
    for (path, text) in updates {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        atomic_write_str(path, &text, 0o600)?;
    }

    if let Some(sel) = selected {
        let mut selection = json!({"model": sel});
        if let Some(e) = effort {
            selection["effort"] = json!(e);
        }
        write_json_pretty(&home.join("selection.json"), &selection, 0o600)?;
    }
    Ok(())
}

pub fn build_env(
    inherited: &BTreeMap<String, String>,
    home: &Path,
    api_key: Option<&str>,
    cloud: &CloudPolicy,
    paths: &HarnessPaths,
) -> Result<BTreeMap<String, String>> {
    let mut env = build_private_env(HARNESS_NAME, inherited, cloud, paths, &[])?;
    env.insert("DSH_HOME".into(), home.display().to_string());
    if let Some(k) = api_key {
        env.insert("LLM_GATEWAY_API_KEY".into(), k.to_string());
    }
    Ok(env)
}

fn validate_candidate(runtime: &Node, binary: &Path, expected_version: &str, paths: &HarnessPaths) -> Result<()> {
    let server = FixtureServer::start(FixtureConfig::openai(
        "fixture-model",
        Some("fixture-not-a-secret".into()),
    ))?;
    let tmp = tempfile::Builder::new().prefix("dsh-check-").tempdir()?;
    let home = tmp.path().join("dsh-home");
    let ep = EndpointConfig {
        name: "fixture".into(),
        base_url: server.base_url(),
        ..Default::default()
    };
    let model = ModelInfo::synthetic("fixture-model", &Default::default(), &[]);
    configure_with_compaction(
        &home,
        &[model],
        Some("fixture-model"),
        None,
        &ep,
        &CloudPolicy::default(),
        Compaction::installed(binary),
    )?;
    let mut env = build_env(
        &current_env(),
        &home,
        Some("fixture-not-a-secret"),
        &CloudPolicy::default(),
        paths,
    )?;

    runtime.apply(&mut env);
    let ver = Command::new(&runtime.binary)
        .args([binary.to_string_lossy().as_ref(), "--version"])
        .env_clear()
        .envs(&env)
        .output()?;
    if !ver.status.success() || !String::from_utf8_lossy(&ver.stdout).contains(expected_version) {
        return Err(Error::msg("DSH candidate reported unexpected version"));
    }

    let headless = Command::new(&runtime.binary)
        .args([binary.to_string_lossy().as_ref(), "headless", "Reply OK."])
        .current_dir(tmp.path())
        .env_clear()
        .envs(&env)
        .output()?;
    if !headless.status.success()
        || !String::from_utf8_lossy(&headless.stdout).contains("OK")
        || server.requests().is_empty()
    {
        return Err(Error::msg("DSH local OpenAI fixture validation failed"));
    }
    Ok(())
}

pub fn install(paths: &HarnessPaths, _cfg: &WorkspaceConfig) -> Result<()> {
    let _lock = FileLock::acquire(&paths.lock_file("install-dsh"))?;
    let info = npm_package_info(DSH_PACKAGE, "latest")?;
    let version = info
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::msg("DSH npm metadata missing version"))?
        .to_string();

    let root = paths.install_root(HARNESS_NAME);
    if let Some(cur) = current_receipt(&root)
        && cur.version == version && current_binary(&root, HARNESS_NAME).is_ok() {
            println!("DSH already includes {version}");
            return Ok(());
        }

    let runtime = Node::for_package(&info)?;
    let stage = create_stage_dir(&root)?;
    let spec = format!("{DSH_PACKAGE}@{version}");
    println!("Installing {spec}...");
    if let Err(err) = npm_install_into(&runtime, &stage, &[spec], &["--ignore-scripts"]) {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    let helper = stage.join(DSH_SPAWN_HELPER_REL);
    if helper.is_file() {
        let _ = runtime.command(&runtime.binary).arg(&helper).status();
    }

    let bin = stage.join(DSH_BINARY_REL);
    if !bin.is_file() {
        let _ = fs::remove_dir_all(&stage);
        return Err(Error::msg(format!("DSH install missing {DSH_BINARY_REL}")));
    }
    chmod_executable(&bin)?;

    println!("Validating DSH against local OpenAI fixture...");
    if let Err(err) = validate_candidate(&runtime, &bin, &version, paths) {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    let receipt = Receipt {
        version: version.clone(),
        source: Some("npm".into()),
        integrity: info
            .get("dist")
            .and_then(|d| d.get("integrity"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        binary: DSH_BINARY_REL.into(),
        installed_at: now_secs(),
        validation: Some("local-openai-fixture".into()),
        ..Default::default()
    };
    activate(&root, &stage, &receipt)?;
    println!("DSH {version} verified and activated");
    Ok(())
}

pub fn run(raw_args: &[String]) -> Result<i32> {
    run_profile(raw_args, false)
}

pub fn run_profile(raw_args: &[String], web: bool) -> Result<i32> {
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
            |id| serde_json::to_string(&json!([DSH_PROVIDER, id])).unwrap_or_default(),
            true,
        );
        let payload = if web {
            payload
        } else {
            payload.with_terminal_launch()
        };
        println!("{}", serde_json::to_string(&payload)?);
        return Ok(0);
    }

    if let Some(code) = handle_common_subcommand(HARNESS_NAME, args, install)? {
        return Ok(code);
    }

    let ctx = LaunchContext::load(HARNESS_NAME, args, true, false)?;
    let home = ctx.paths.harness_home(HARNESS_NAME);
    ensure_private_dir(&home)?;
    let bin = current_binary(&ctx.paths.install_root(HARNESS_NAME), HARNESS_NAME)?;
    let runtime = Node::installed(&ctx.paths, HARNESS_NAME, DSH_PACKAGE)?;

    let passthrough = ctx.flags.passthrough.clone();
    let is_dump = passthrough
        .iter()
        .any(|a| matches!(a.as_str(), "--dump-config" | "--dump-default-config" | "--dump-config-schema"));
    if is_meta_flag(&passthrough) || is_dump || passthrough.first().map(|s| s.as_str()) == Some("plugin") {
        let mut env = build_env(&current_env(), &home, None, &ctx.cloud, &ctx.paths)?;
        let mut node_args = vec![bin.display().to_string()];
        node_args.extend(passthrough);
        runtime.apply(&mut env);
        return exec_replace(&runtime.binary, &node_args, &env);
    }

    let auth = resolve_auth(&ctx.endpoint, &ctx.paths)?;
    let explicit_clean: Option<String> = ctx.flags.model.as_deref().map(|raw| {
        if raw.starts_with('[')
            && let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw)
                && arr.len() == 2
                    && let Some(mid) = arr[1].as_str() {
                        return mid.to_string();
                    }
        raw.to_string()
    });

    let mut models = ctx.launch_inventory_for(true, explicit_clean.as_deref())?;
    let saved = native_selection(&home);
    let selected = select_model(
        &mut models,
        saved.as_deref(),
        explicit_clean.as_deref(),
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
    )?
    .or_else(|| {
        if explicit_clean.is_none() {
            native_effort(&home)
        } else {
            None
        }
    });

    configure_with_compaction(
        &home,
        &models,
        Some(&selected),
        resolved_eff.as_deref(),
        &ctx.endpoint,
        &ctx.cloud,
        Compaction::installed(&bin),
    )?;

    let mut env = build_env(
        &current_env(),
        &home,
        Some(auth.client_key()),
        &ctx.cloud,
        &ctx.paths,
    )?;
    let mut node_args = vec![bin.display().to_string()];
    node_args.extend(passthrough);
    runtime.apply(&mut env);
    exec_replace(&runtime.binary, &node_args, &env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_policies_follow_the_installed_plugin_and_respect_native_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let scope = tmp.path().join("node_modules/@deepseek-ai");
        let binary = scope.join("dsh/lib/bin.js");
        let plugin = scope.join("dsh-compaction-basic");
        fs::create_dir_all(&plugin).unwrap();
        let home = tmp.path().join("home");
        let patch = home.join("cordis.patch.yml");
        let mut model = ModelInfo::synthetic("large", &Default::default(), &[]);
        model.context_window = 1_048_576;
        model.max_output_tokens = 65_536;
        let mut models = vec![model.clone()];
        for (id, ctx, out) in [
            ("medium", 131_072, 65_536),
            ("small", 32_768, 4_096),
            ("tiny", 8_192, 1_024),
            ("exhausted", 65_536, 65_536),
            ("overflow", 4_096, 8_192),
        ] {
            model.id = id.into();
            model.context_window = ctx;
            model.max_output_tokens = out;
            models.push(model.clone());
        }
        let configure_version = |version: &str| {
            fs::write(
                plugin.join("package.json"),
                json!({"name":"@deepseek-ai/dsh-compaction-basic","version":version}).to_string(),
            )
            .unwrap();
            configure_with_compaction(
                &home,
                &models,
                Some("large"),
                None,
                &Default::default(),
                &Default::default(),
                Compaction::installed(&binary),
            )
            .unwrap();
            let rows: Vec<Value> =
                serde_yaml_ng::from_str(&fs::read_to_string(&patch).unwrap()).unwrap();
            let adapter = rows.iter().find(|row| row["id"] == "llm-pi-ai").unwrap();
            let listed = adapter["config"]["providers"][DSH_PROVIDER]["models"]
                .as_array()
                .unwrap();
            for m in &models {
                let item = listed.iter().find(|item| item["id"] == m.id).unwrap();
                assert_eq!(item["contextWindow"], m.context_window);
                assert_eq!(item["maxTokens"], m.max_output_tokens);
            }
            rows.into_iter()
                .filter(|row| row["id"] == "compaction-basic")
                .collect::<Vec<_>>()
        };
        assert!(Compaction::installed(&binary).is_none());
        let legacy = configure_version("0.3.0-rc.4");
        assert_eq!(
            legacy[0]["config"]["modelPolicies"],
            json!([
                {"provider":"llm","model":"medium","headroomTokens":32768},
                {"provider":"llm","model":"small","headroomTokens":14336},
                {"provider":"llm","model":"tiny","headroomTokens":3584}
            ])
        );
        let next = configure_version("0.4.0-rc.1");
        assert_eq!(
            next[0]["config"]["modelPolicies"],
            json!([
                {"provider":"llm","model":"small","headroomTokens":24576}
            ])
        );
        assert!(configure_version("unknown").is_empty());
        let custom = "- id: compaction-basic\n  config: {headroomTokens: 4096}\n";
        fs::write(&patch, custom).unwrap();
        let native = configure_version("0.3.0-rc.4");
        assert_eq!(native.len(), 1);
        assert_eq!(native[0]["config"], json!({"headroomTokens":4096}));
        assert!(fs::read_to_string(patch).unwrap().starts_with(custom));
    }
}
