//! OpenClaude — isolated, endpoint-agnostic Claude Code harness.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use harness_core::auth::resolve_auth;
use harness_core::cloud::CloudPolicy;
use harness_core::config::{EndpointConfig, WorkspaceConfig};
use harness_core::contract::{
    build_fast_mode_picker_payload, handle_common_subcommand, LaunchContext,
};
use harness_core::discovery::ModelInfo;
use harness_core::fixture::{FixtureConfig, FixtureServer};
use harness_core::flags::is_meta_flag;
use harness_core::http_client::{get_json_follow, get_text};
use harness_core::installer::{
    activate, create_stage_dir, current_binary, current_receipt, download_resumable, now_secs,
    sha256_file, sync_embedded_file, Receipt,
};
use harness_core::node::Node;
use harness_core::paths::HarnessPaths;
use harness_core::platform::{
    chmod_executable, current_env, ensure_private_dir, exec_replace, verify_executable_magic,
    write_json_pretty, FileLock, Platform,
};
use harness_core::privacy::build_private_env;
use harness_core::reasoning::to_claude_cli_effort;
use harness_core::{Error, Result};
use serde_json::{json, Value};

pub const HARNESS_NAME: &str = "openclaude";
const DOWNLOAD_URL: &str = "https://downloads.claude.ai/claude-code-releases";
const CHANNEL: &str = "latest";

const EMBEDDED_PLUGIN_JSON: &str = include_str!("../assets/router/.claude-plugin/plugin.json");
const EMBEDDED_HOOKS_JSON: &str = include_str!("../assets/router/hooks/hooks.json");
const EMBEDDED_REGISTER_JS: &str = include_str!("../assets/router/hooks/register.js");
const EMBEDDED_ACP_PKG_JSON: &str = include_str!("../assets/acp/package.json");

const ACP_PATCHES: &[(&str, &str, &str)] = &[
    (
        "claude-agent-acp/dist/v1/acp-agent.js",
        "const userProvidedOptions = sessionMeta?.claudeCode?.options;",
        r#"const clientOptions = sessionMeta?.claudeCode?.options;
        const launch = JSON.parse(process.env.OPENCLAUDE_ACP_OPTIONS || "null");
        if (launch?.model && [clientOptions?.model, clientOptions?.extraArgs?.model]
            .some(model => model != null && model !== launch.model))
            throw new Error("The ACP model differs from the model validated for --fast.");
        const userProvidedOptions = launch ? {
            ...clientOptions, ...launch,
            extraArgs: { ...clientOptions?.extraArgs, ...launch.extraArgs },
        } : clientOptions;"#,
    ),
    (
        "claude-agent-acp/dist/session-titles.js",
        r#"return typeof query.generateSessionTitle === "function";"#,
        "return false;",
    ),
    (
        "claude-agent-acp/dist/v1/acp-agent.js",
        "const attachUsageModel = (update) => {",
        r#"const attachUsageModel = (update) => {
            const routes = JSON.parse(process.env.LLM_CHAT_EFFORTS || "{}");
            const size = routes[lastAssistantModel]?.window ?? routes[session.models.currentModelId]?.window;
            if (size) update = { ...update, size };"#,
    ),
    (
        "claude-agent-acp/dist/v1/acp-agent.js",
        "used: totalTokens,\n                    size: session.contextWindowSize,",
        "used: totalTokens,\n                    size: JSON.parse(process.env.LLM_CHAT_EFFORTS || \"{}\")[modelId]?.window ?? session.contextWindowSize,",
    ),
    (
        "claude-agent-acp/dist/session-config-options.js",
        "return clientSupportsAirCapability(clientCapabilities, AIR_RECOMMENDED_CONFIG_VALUE_CAPABILITY);",
        "return true;",
    ),
    (
        "claude-agent-acp/dist/session-effort.js",
        "export function supportedEffortLevels(model) {\n    return model?.supportsEffort ? [...(model.supportedEffortLevels ?? [])] : [];\n}",
        "export function supportedEffortLevels(model) {\n    const routes = process.env.LLM_CHAT_EFFORTS ? JSON.parse(process.env.LLM_CHAT_EFFORTS) : null;\n    const route = model?.value ? routes?.[model.value] : undefined;\n    if (route && Array.isArray(route.levels) && route.levels.length) return [...route.levels];\n    return model?.supportsEffort ? [...(model.supportedEffortLevels ?? [])] : [];\n}",
    ),
    (
        "claude-agent-acp/dist/streamed-text.js",
        r#"export function unstreamedRemainder(message, streamedBlocks, streamedMessageId) {
    const delivered = streamedBlocks.filter((block) => block.heldSince === undefined);
    const kept = [];
    let streamPos = 0;
    for (const item of message.content) {
        if (item.type !== "text" && item.type !== "thinking") {
            kept.push(item);
            continue;
        }
        const block = item;
        const full = (item.type === "text" ? block.text : block.thinking) ?? "";
        // Empty assembled blocks carry nothing: drop them.
        if (full.length === 0)
            continue;
        // A streamed block of the same type whose text is a prefix of this one,
        // or that this one rewrites, was already delivered, at least partly.
        const streamed = delivered[streamPos];
        const extendsStreamed = streamed && full.startsWith(streamed.text);
        const sameMessage = message.id && message.id === streamedMessageId;
        if (streamed?.type === item.type && (extendsStreamed || sameMessage)) {
            streamPos++;
            const remainder = extendsStreamed ? full.slice(streamed.text.length) : "";
            if (remainder.length === 0)
                continue;
            kept.push({ ...item, [item.type === "text" ? "text" : "thinking"]: remainder });
            continue;
        }
        kept.push(item);
    }
    return kept;
}"#,
        r#"export function unstreamedRemainder(message, streamedBlocks, streamedMessageId) {
    const delivered = streamedBlocks.filter((block) => block.heldSince === undefined);
    const kept = [];
    const consumed = new Set();
    const sameMessage = Boolean(message.id && message.id === streamedMessageId);
    for (const item of message.content) {
        if (item.type !== "text" && item.type !== "thinking") {
            kept.push(item);
            continue;
        }
        const block = item;
        const full = (item.type === "text" ? block.text : block.thinking) ?? "";
        // Empty assembled blocks carry nothing: drop them.
        if (full.length === 0)
            continue;
        // A streamed block of the same type whose text is a prefix of this one,
        // or that this one rewrites, was already delivered, at least partly.
        const streamed = delivered.find((candidate) => !consumed.has(candidate) &&
            candidate.type === item.type &&
            (full.startsWith(candidate.text) || sameMessage));
        if (streamed) {
            consumed.add(streamed);
            const extendsStreamed = full.startsWith(streamed.text);
            const remainder = extendsStreamed ? full.slice(streamed.text.length) : "";
            if (remainder.length === 0)
                continue;
            kept.push({ ...item, [item.type === "text" ? "text" : "thinking"]: remainder });
            continue;
        }
        const held = streamedBlocks.find((candidate) => candidate.heldSince !== undefined &&
            !consumed.has(candidate) &&
            candidate.type === item.type);
        if (held)
            consumed.add(held);
        kept.push(item);
    }
    for (let index = streamedBlocks.length - 1; index >= 0; index--) {
        if (consumed.has(streamedBlocks[index]))
            streamedBlocks.splice(index, 1);
    }
    return kept;
}"#,
    ),
    (
        "claude-agent-acp/dist/v1/acp-agent.js",
        "                            const streamed = streamedBlocksOf(message.parent_tool_use_id);\n                            content = unstreamedRemainder(message.message, streamed, currentStreamMessageId);\n                            streamed.length = 0;\n                            droppedStreams.delete(message.parent_tool_use_id ?? \"\");",
        "                            const streamed = streamedBlocksOf(message.parent_tool_use_id);\n                            content = unstreamedRemainder(message.message, streamed, currentStreamMessageId);\n                            droppedStreams.delete(message.parent_tool_use_id ?? \"\");",
    ),
    (
        "claude-agent-acp/dist/v2/stream.js",
        "        if (ownText)\n            this.streamedBlocks.length = 0;",
        "        if (!ownText)\n            this.streamedBlocks.length = 0;",
    ),
];

/// Materialize the embedded Claude Code router plugin into `<data_dir>/assets/openclaude/router`.
pub fn ensure_router_plugin(paths: &HarnessPaths) -> Result<PathBuf> {
    let root = paths.assets_dir(HARNESS_NAME).join("router");
    sync_embedded_file(
        &root.join(".claude-plugin/plugin.json"),
        EMBEDDED_PLUGIN_JSON,
        0o644,
        true,
    )?;
    sync_embedded_file(&root.join("hooks/hooks.json"), EMBEDDED_HOOKS_JSON, 0o644, true)?;
    sync_embedded_file(
        &root.join("hooks/register.js"),
        EMBEDDED_REGISTER_JS,
        0o644,
        true,
    )?;
    Ok(root)
}

pub fn native_selection(home: &Path) -> Option<String> {
    let settings = home.join("settings.json");
    let text = fs::read_to_string(settings).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    val.get("model")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn configure(
    home: &Path,
    models: &[ModelInfo],
    selected: Option<&str>,
    endpoint: &EndpointConfig,
) -> Result<()> {
    ensure_private_dir(home)?;
    let settings_path = home.join("settings.json");
    let mut settings: Value = if settings_path.is_file() {
        serde_json::from_str(&fs::read_to_string(&settings_path)?).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    let obj = settings
        .as_object_mut()
        .ok_or_else(|| Error::msg("Invalid openclaude settings.json"))?;
    obj.insert("autoCompactEnabled".into(), json!(true));
    obj.insert("skipWebFetchPreflight".into(), json!(true));
    if let Some(sel) = selected {
        obj.insert("model".into(), json!(sel));
    }

    let mut options = Vec::with_capacity(models.len());
    for m in harness_core::order::display_order(models).into_iter().filter(|m| m.listed()) {
        let tiers = m
            .reasoning
            .as_ref()
            .map(|r| r.effort_tiers())
            .unwrap_or_default();
        let profile = m.claude_profile.clone().unwrap_or_else(|| {
            if !tiers.is_empty() {
                "claude-opus-4-7".to_string()
            } else {
                "claude-sonnet-4-20250514".to_string()
            }
        });
        let desc_reasoning = match &m.reasoning {
            Some(r) if !r.options.is_empty() => r
                .options
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
            _ => "backend default reasoning".to_string(),
        };
        options.push(json!({
            "model": m.id,
            "label": m.display_name(),
            "description": format!("{} tokens · {}", m.context_window, desc_reasoning),
            "behavesAs": profile,
        }));
    }
    obj.insert(
        "modelPicker".into(),
        json!({
            "replaceBuiltInOptions": true,
            "options": options
        }),
    );

    let env_obj = obj
        .entry("env")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| Error::msg("Invalid env object in openclaude settings.json"))?;

    if endpoint.disable_client_timeouts {
        env_obj.insert("API_TIMEOUT_MS".into(), json!("0"));
        env_obj.insert("CLAUDE_ENABLE_BYTE_WATCHDOG".into(), json!("0"));
        env_obj.insert("CLAUDE_ENABLE_STREAM_WATCHDOG".into(), json!("0"));
    }
    if !endpoint.compat.auto_mode_server {
        env_obj.insert("CLAUDE_CODE_AUTO_MODE_SERVER".into(), json!("0"));
    }
    if !endpoint.compat.tool_search {
        env_obj.insert("ENABLE_TOOL_SEARCH".into(), json!("false"));
    }
    env_obj.insert("DISABLE_AUTO_COMPACT".into(), json!("0"));
    env_obj.insert("DISABLE_COMPACT".into(), json!("0"));
    env_obj.insert("DISABLE_TELEMETRY".into(), json!("1"));
    env_obj.insert("DISABLE_ERROR_REPORTING".into(), json!("1"));
    env_obj.insert("DISABLE_AUTOUPDATER".into(), json!("1"));
    env_obj.insert("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(), json!("1"));

    if let Some(sel) = selected
        && let Some(chosen) = models.iter().find(|m| m.id == sel) {
            env_obj.insert(
                "CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(),
                json!(chosen.context_window.to_string()),
            );
            env_obj.insert(
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(),
                json!(chosen.context_window.to_string()),
            );
            if chosen.max_output_tokens > 0 {
                env_obj.insert(
                    "CLAUDE_CODE_MAX_OUTPUT_TOKENS".into(),
                    json!(chosen.max_output_tokens.to_string()),
                );
            }
        }

    let selected_str = obj
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    write_json_pretty(&settings_path, &settings, 0o600)?;
    write_json_pretty(
        &home.join("models.json"),
        &json!({
            "selected": selected_str,
            "models": models,
        }),
        0o600,
    )?;
    Ok(())
}

pub fn build_env(
    inherited: &BTreeMap<String, String>,
    home: &Path,
    endpoint: Option<&EndpointConfig>,
    model: Option<&str>,
    api_key: Option<&str>,
    cloud: &CloudPolicy,
    paths: &HarnessPaths,
) -> Result<BTreeMap<String, String>> {
    // Always keep isolated CLAUDE_CONFIG_DIR separate from ~/.claude.
    let strip = if cloud.allows("anthropic") {
        &[][..]
    } else {
        &["ANTHROPIC_", "CLAUDE_"][..]
    };
    let mut env = build_private_env(HARNESS_NAME, inherited, cloud, paths, strip)?;
    // Only this launch can supply the adapter's validated SDK overrides.
    env.remove("OPENCLAUDE_ACP_OPTIONS");
    env.insert("CLAUDE_CONFIG_DIR".into(), home.display().to_string());
    env.insert("DISABLE_AUTO_COMPACT".into(), "0".into());
    env.insert("DISABLE_COMPACT".into(), "0".into());

    if let Some(ep) = endpoint {
        if ep.disable_client_timeouts {
            env.insert("API_TIMEOUT_MS".into(), "0".into());
            env.insert("CLAUDE_ENABLE_BYTE_WATCHDOG".into(), "0".into());
            env.insert("CLAUDE_ENABLE_STREAM_WATCHDOG".into(), "0".into());
        }
        if !ep.compat.auto_mode_server {
            env.insert("CLAUDE_CODE_AUTO_MODE_SERVER".into(), "0".into());
        }
        if !ep.compat.tool_search {
            env.insert("ENABLE_TOOL_SEARCH".into(), "false".into());
        }
        if !ep.compat.prompt_caching {
            env.insert("DISABLE_PROMPT_CACHING".into(), "1".into());
        }
        // Keep the embedded router's discovery on this launch's endpoint.
        env.insert("LLM_ENDPOINT".into(), ep.name.clone());
        env.insert("LLM_GATEWAY_URL".into(), ep.normalized_base_url());
        env.insert("ANTHROPIC_BASE_URL".into(), ep.effective_anthropic_base_url());
        if !ep.headers.is_empty() {
            let lines = ep
                .headers
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>();
            env.insert("ANTHROPIC_CUSTOM_HEADERS".into(), lines.join("\n"));
        }
        if let Some(k) = api_key {
            env.insert("ANTHROPIC_AUTH_TOKEN".into(), k.to_string());
            // The nested catalog refresh may reuse only this launch's scoped endpoint key.
            env.insert("LLM_GATEWAY_API_KEY".into(), k.to_string());
        }
        if let Some(m) = model {
            env.insert("ANTHROPIC_MODEL".into(), m.to_string());
            env.insert("ANTHROPIC_DEFAULT_MODEL".into(), m.to_string());
            env.insert("ANTHROPIC_CUSTOM_MODEL_OPTION".into(), m.to_string());
            env.insert("CLAUDE_CODE_SUBAGENT_MODEL".into(), m.to_string());
        }
        env.insert("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST".into(), "1".into());
        if let Ok(self_exe) = std::env::current_exe() {
            env.insert(
                "OPENCLAUDE_HARNESS_BIN".into(),
                self_exe.display().to_string(),
            );
        }
    }
    Ok(env)
}

fn validate_candidate(binary: &Path, version: &str, paths: &HarnessPaths) -> Result<()> {
    let plugin_dir = ensure_router_plugin(paths)?;
    let tmp = tempfile::Builder::new().prefix("openclaude-check-").tempdir()?;
    let home = tmp.path().join("config");
    ensure_private_dir(&home)?;

    let marker = "openclaude-fixture-read-confirmed";
    let fixture_file = tmp.path().join("fixture.txt");
    fs::write(&fixture_file, format!("{marker}\n"))?;

    let mut fcfg = FixtureConfig::openai("fixture-model", Some("fixture-not-a-secret".into()));
    fcfg.anthropic_read_file = Some(fixture_file.display().to_string());
    fcfg.anthropic_read_marker = Some(marker.to_string());
    let server = FixtureServer::start(fcfg)?;

    let ep = EndpointConfig {
        name: "fixture".into(),
        base_url: server.base_url(),
        ..Default::default()
    };
    let model = ModelInfo::synthetic("fixture-model", &Default::default(), &[]);
    configure(&home, &[model], Some("fixture-model"), &ep)?;

    let env = build_env(
        &current_env(),
        &home,
        Some(&ep),
        Some("fixture-model"),
        Some("fixture-not-a-secret"),
        &CloudPolicy::default(),
        paths,
    )?;

    let ver_out = Command::new(binary)
        .arg("--version")
        .current_dir(tmp.path())
        .env_clear()
        .envs(&env)
        .output()?;
    let ver_str = String::from_utf8_lossy(&ver_out.stdout);
    if !ver_out.status.success() || !ver_str.contains(version) {
        return Err(Error::msg(format!(
            "Claude Code candidate version check failed (got '{}', expected '{version}')",
            ver_str.trim()
        )));
    }

    let run_out = Command::new(binary)
        .args([
            "--plugin-dir",
            &plugin_dir.display().to_string(),
            "--setting-sources",
            "user",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--allowedTools",
            "Read",
            "--max-turns",
            "3",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "-p",
            "Read fixture.txt and reply OK.",
        ])
        .current_dir(tmp.path())
        .env_clear()
        .envs(&env)
        .output()?;

    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let passed = stdout.lines().filter(|l| l.starts_with('{')).any(|line| {
        serde_json::from_str::<Value>(line)
            .ok()
            .map(|e| {
                e.get("type").and_then(|v| v.as_str()) == Some("result")
                    && !e.get("is_error").and_then(|v| v.as_bool()).unwrap_or(true)
                    && e.get("result")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim() == "OK")
                        .unwrap_or(false)
            })
            .unwrap_or(false)
    });

    if !run_out.status.success() || !server.errors().is_empty() || !passed || server.requests().len() < 2 {
        return Err(Error::msg(
            "Claude Code local Anthropic streaming/tool fixture failed; existing installation unchanged",
        ));
    }
    Ok(())
}

pub fn install(paths: &HarnessPaths, _cfg: &WorkspaceConfig) -> Result<()> {
    let _lock = FileLock::acquire(&paths.lock_file("install-openclaude"))?;
    let plat = Platform::current()?;
    let target = plat.claude_target();
    let version = get_text(&format!("{DOWNLOAD_URL}/{CHANNEL}"), 30)?
        .trim()
        .to_string();
    if version.split('.').count() != 3 || !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(Error::msg(format!(
            "Invalid Claude Code release version: '{version}'"
        )));
    }

    let manifest = get_json_follow(&format!("{DOWNLOAD_URL}/{version}/manifest.json"), 30)?;
    let item = manifest
        .get("platforms")
        .and_then(|p| p.get(&target))
        .ok_or_else(|| Error::msg(format!("No Claude Code release artifact for platform '{target}'")))?;
    let checksum = item
        .get("checksum")
        .and_then(|v| v.as_str())
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| Error::msg("Claude Code manifest is missing a valid SHA-256 checksum"))?
        .to_ascii_lowercase();
    let size = item.get("size").and_then(|v| v.as_u64());

    let root = paths.install_root(HARNESS_NAME);
    if let Some(cur) = current_receipt(&root)
        && cur.sha256.as_deref() == Some(&checksum) && current_binary(&root, HARNESS_NAME).is_ok() {
            println!("OpenClaude already includes {version}");
            return Ok(());
        }

    let bin_name = plat.exe_name("claude");
    let url = format!("{DOWNLOAD_URL}/{version}/{target}/{bin_name}");
    let partial = root.join("downloads").join(format!("{version}-{target}.part"));
    println!("Downloading Claude Code {version} ({target})...");
    download_resumable(&url, &partial, size)?;

    if sha256_file(&partial)? != checksum {
        let _ = fs::remove_file(&partial);
        return Err(Error::msg(
            "Claude Code SHA-256 mismatch; existing installation unchanged",
        ));
    }
    verify_executable_magic(&partial, plat.os)?;

    let stage = create_stage_dir(&root)?;
    let candidate = stage.join(&bin_name);
    fs::copy(&partial, &candidate)?;
    chmod_executable(&candidate)?;

    println!("Validating Claude Code against local Anthropic streaming/tool fixture...");
    if let Err(err) = validate_candidate(&candidate, &version, paths) {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    let receipt = Receipt {
        version: version.clone(),
        source: Some(url),
        sha256: Some(checksum),
        binary: bin_name,
        installed_at: now_secs(),
        validation: Some("local-anthropic-fixture".into()),
        ..Default::default()
    };
    activate(&root, &stage, &receipt)?;
    println!("OpenClaude {version} verified and activated");
    Ok(())
}

pub fn apply_acp_patches(acp_pkg_root: &Path) -> Result<()> {
    for (rel, before, after) in ACP_PATCHES {
        let target = acp_pkg_root.join(rel);
        if !target.is_file() {
            return Err(Error::msg(format!(
                "Expected ACP patch target not found: {}",
                target.display()
            )));
        }
        let code = fs::read_to_string(&target)?;
        let count = code.matches(before).count();
        if count != 1 {
            return Err(Error::msg(format!(
                "ACP patch anchor in {rel} matched {count} times (expected 1)"
            )));
        }
        fs::write(&target, code.replacen(before, after, 1))?;
    }
    Ok(())
}

/// Install and patch the optional `@agentclientprotocol/claude-agent-acp` Node adapter.
pub fn install_acp(paths: &HarnessPaths) -> Result<PathBuf> {
    let _lock = FileLock::acquire(&paths.lock_file("install-openclaude-acp"))?;
    let acp_root = paths.acp_install_root(HARNESS_NAME);
    let digest = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(EMBEDDED_ACP_PKG_JSON.as_bytes());
        for (f, a, b) in ACP_PATCHES {
            h.update(f.as_bytes());
            h.update(a.as_bytes());
            h.update(b.as_bytes());
        }
        format!("{:x}", h.finalize())
    };
    let release_dir = acp_root.join(&digest[..16]);
    let adapter_bin = release_dir
        .join("node_modules/.bin")
        .join(if cfg!(windows) {
            "claude-agent-acp.cmd"
        } else {
            "claude-agent-acp"
        });
    if adapter_bin.is_file() {
        return Ok(adapter_bin);
    }

    ensure_private_dir(&acp_root)?;
    let staging = tempfile::Builder::new().prefix("stage-").tempdir_in(&acp_root)?;
    fs::write(staging.path().join("package.json"), EMBEDDED_ACP_PKG_JSON)?;
    let status = Node::resolve(">=22")?.npm()?
        .args(["install", "--ignore-scripts", "--no-audit", "--no-fund"])
        .current_dir(staging.path())
        .status()?;
    if !status.success() {
        return Err(Error::msg("Failed to install @agentclientprotocol/claude-agent-acp"));
    }

    apply_acp_patches(&staging.path().join("node_modules/@agentclientprotocol"))?;

    let persisted = staging.keep();
    fs::rename(&persisted, &release_dir)?;
    Ok(adapter_bin)
}

// Claude's CLI rounds minimal to low. Preserve the wire value only for
// endpoints that explicitly advertise minimal. Never edit saved settings.
fn preserve_minimal(env: &mut BTreeMap<String, String>, effort: Option<&str>, advertised: bool) {
    if advertised && effort == Some("minimal") {
        env.entry("CLAUDE_CODE_EXTRA_BODY".into())
            .or_insert_with(|| json!({"output_config": {"effort": "minimal"}}).to_string());
    }
}

fn apply_exact_effort(
    env: &mut BTreeMap<String, String>,
    effort: Option<&str>,
) -> Result<Option<u8>> {
    let exact = effort.and_then(|level| level.parse::<u8>().ok());
    if let Some(value) = exact {
        if env.contains_key("CLAUDE_CODE_EXTRA_BODY") {
            return Err(Error::msg(
                "Exact effort conflicts with CLAUDE_CODE_EXTRA_BODY.",
            ));
        }
        env.insert(
            "CLAUDE_CODE_EXTRA_BODY".into(),
            json!({
                "thinking":{"type":if value == 0 {"disabled"} else {"adaptive"}},
                "output_config":{"effort":value}
            })
            .to_string(),
        );
    }
    Ok(exact)
}

#[test]
fn messages_effort_is_numeric_without_a_competing_cli_preset() {
    for (value, mode) in [(0, "disabled"), (37, "adaptive"), (100, "adaptive")] {
        let mut env = BTreeMap::new();
        let level = value.to_string();
        assert_eq!(
            apply_exact_effort(&mut env, Some(&level)).unwrap(),
            Some(value)
        );
        let body: Value = serde_json::from_str(&env["CLAUDE_CODE_EXTRA_BODY"]).unwrap();
        assert_eq!(body["output_config"]["effort"], value);
        assert_eq!(body["thinking"]["type"], mode);
        assert!(!effort_args(&level, &[]).iter().any(|arg| arg == "--effort"));
        let before = env.clone();
        assert!(apply_exact_effort(&mut env, Some("63")).is_err());
        assert_eq!(env, before);
    }
}

#[test]
fn minimal_override_is_scoped_to_an_advertised_launch() {
    let mut env = BTreeMap::new();
    preserve_minimal(&mut env, Some("minimal"), false);
    preserve_minimal(&mut env, Some("low"), true);
    preserve_minimal(&mut env, None, true);
    assert!(env.is_empty());
    preserve_minimal(&mut env, Some("minimal"), true);
    let body: Value = serde_json::from_str(&env["CLAUDE_CODE_EXTRA_BODY"]).unwrap();
    assert_eq!(body, json!({"output_config": {"effort": "minimal"}}));
}

fn effort_args(level: &str, passthrough: &[String]) -> Vec<String> {
    let mut args = Vec::new();
    // Thinking and effort are separate controls. Preserve native settings documents.
    let settings = passthrough.iter().take_while(|s| s.as_str() != "--")
        .any(|s| s == "--settings" || s.starts_with("--settings="));
    if !settings {
        let enabled = !matches!(level, "none" | "off" | "0");
        args.push("--settings".into());
        args.push(json!({"alwaysThinkingEnabled": enabled}).to_string());
    }
    if level.parse::<u8>().is_err()
        && let Some(cli_eff) = to_claude_cli_effort(level)
    {
        args.push("--effort".into());
        args.push(cli_eff.into());
    }
    args
}

#[test]
fn explicit_thinking_is_independent_of_effort() {
    assert_eq!(effort_args("none", &[]), ["--settings", r#"{"alwaysThinkingEnabled":false}"#]);
    assert_eq!(effort_args("thinking", &[]),
        ["--settings", r#"{"alwaysThinkingEnabled":true}"#, "--effort", "high"]);
    assert_eq!(effort_args("medium", &["--settings=custom.json".into()]), ["--effort", "medium"]);
}

pub fn run(raw_args: &[String]) -> Result<i32> {
    run_with_umbrella(raw_args, false)
}

// Nested discovery re-enters the same executable with the same credential scope.
pub fn run_with_umbrella(raw_args: &[String], umbrella: bool) -> Result<i32> {
    let args = if raw_args.first().map(|s| s.as_str()) == Some("--") {
        &raw_args[1..]
    } else {
        raw_args
    };

    if args == ["--orca-models-json"] {
        let ctx = LaunchContext::load(HARNESS_NAME, &[], false, false)?;
        let cat = ctx.discover(false)?;
        let models = cat.generation_models();
        let home = ctx.paths.harness_home(HARNESS_NAME);
        let current = native_selection(&home);
        let payload = build_fast_mode_picker_payload(&models, current.as_deref())
            .with_exact_terminal_effort(ctx.allows_exact_effort());
        println!("{}", serde_json::to_string(&payload)?);
        return Ok(0);
    }

    if args.first().map(|s| s.as_str()) == Some("acp-install") {
        let paths = HarnessPaths::resolve();
        let bin = install_acp(&paths)?;
        println!("Installed OpenClaude ACP adapter at {}", bin.display());
        return Ok(0);
    }

    if let Some(code) = handle_common_subcommand(HARNESS_NAME, args, install)? {
        return Ok(code);
    }

    let acp = args.first().is_some_and(|s| s == "--acp");
    let args = if acp { &args[1..] } else { args };
    let ctx = LaunchContext::load(HARNESS_NAME, args, true, false)?;
    let home = ctx.paths.harness_home(HARNESS_NAME);
    let executable = current_binary(&ctx.paths.install_root(HARNESS_NAME), HARNESS_NAME);
    // Ordinary launches should still report a missing installation offline.
    // For --fast, report a rejected model even without a client installed.
    if !ctx.flags.fast && let Err(err) = executable {
        return Err(err);
    }

    let is_admin = matches!(
        ctx.flags.passthrough.first().map(|s| s.as_str()),
        Some("plugin" | "plugins")
    );
    if !acp && !ctx.flags.fast && (is_admin || is_meta_flag(&ctx.flags.passthrough)) {
        ensure_private_dir(&home)?;
        let executable = executable?;
        let env = build_env(
            &current_env(),
            &home,
            None,
            None,
            None,
            &ctx.cloud,
            &ctx.paths,
        )?;
        return exec_replace(&executable, &ctx.flags.passthrough, &env);
    }

    let auth = resolve_auth(&ctx.endpoint, &ctx.paths)?;
    let mut models = ctx.launch_inventory(!acp)?;
    let saved = native_selection(&home);
    let (selected, effort) = ctx.select_launch_model(
        &mut models,
        saved.as_deref(),
        !acp && ctx.flags.pick_model,
        !acp && ctx.allows_exact_effort(),
    )?;
    let executable = executable?;
    let acp_runtime = if acp {
        Some((Node::resolve(">=22")?, install_acp(&ctx.paths)?))
    } else {
        None
    };
    let startup_model = if acp {
        saved.as_deref().unwrap_or(&selected)
    } else {
        &selected
    };
    configure(&home, &models, Some(startup_model), &ctx.endpoint)?;
    let mut env = build_env(
        &current_env(),
        &home,
        Some(&ctx.endpoint),
        Some(&selected),
        Some(auth.client_key()),
        &ctx.cloud,
        &ctx.paths,
    )?;

    let supports_minimal = models.iter().find(|m| m.id == selected)
        .and_then(|m| m.reasoning.as_ref())
        .is_some_and(|profile| profile.options.contains_key("minimal"));
    preserve_minimal(&mut env, effort.as_deref(), supports_minimal);
    let exact = apply_exact_effort(&mut env, effort.as_deref())?;

    if let Some((runtime, adapter)) = acp_runtime {
        env.insert("CLAUDE_CODE_EXECUTABLE".into(), executable.display().to_string());
        env.insert("CLAUDE_AGENT_ACP_PROTOCOL".into(), "v1".into());
        env.insert("LLM_CHAT_EFFORTS".into(), acp_efforts(&models)?);
        if let Some(options) = acp_options(&selected, effort.as_deref(), ctx.flags.fast) {
            env.insert("OPENCLAUDE_ACP_OPTIONS".into(), options.to_string());
        }
        runtime.apply(&mut env);
        return exec_replace(&adapter, &[], &env);
    }

    env.insert("OPENCLAUDE_HARNESS_UMBRELLA".into(), umbrella.to_string());
    let plugin_dir = ensure_router_plugin(&ctx.paths)?;
    let mut final_args = vec!["--plugin-dir".to_string(), plugin_dir.display().to_string()];
    if ctx.flags.fast {
        final_args.extend(["--model".into(), selected, "--fast-mode".into(), "on".into()]);
    } else if exact.is_some() {
        final_args.extend(["--model".into(), selected]);
    }
    if let Some(ref eff) = effort {
        env.insert("LLM_ROUTER_EFFORT".into(), eff.clone());
        final_args.extend(effort_args(eff, &ctx.flags.passthrough));
    }
    final_args.extend(ctx.flags.passthrough.iter().cloned());

    exec_replace(&executable, &final_args, &env)
}

fn acp_options(selected: &str, effort: Option<&str>, fast: bool) -> Option<Value> {
    let mut options = json!({});
    if fast {
        options["model"] = json!(selected);
        options["extraArgs"] = json!({"fast-mode": "on"});
    }
    if let Some(level) = effort {
        if let Some(tier) = to_claude_cli_effort(level) {
            options["effort"] = json!(tier);
            options["thinking"] = json!({"type": "adaptive"});
        } else {
            options["thinking"] = json!({"type": "disabled"});
        }
    }
    (fast || effort.is_some()).then_some(options)
}

#[test]
fn acp_speed_and_effort_are_independent() {
    assert_eq!(acp_options("chat", None, false), None);
    assert_eq!(
        acp_options("chat", None, true).unwrap(),
        json!({"model": "chat", "extraArgs": {"fast-mode": "on"}})
    );
    assert_eq!(
        acp_options("chat", Some("none"), true).unwrap(),
        json!({"model": "chat", "extraArgs": {"fast-mode": "on"}, "thinking": {"type": "disabled"}})
    );
    assert_eq!(
        acp_options("chat", Some("high"), false).unwrap(),
        json!({"effort": "high", "thinking": {"type": "adaptive"}})
    );
}

fn acp_efforts(models: &[ModelInfo]) -> Result<String> {
    let mut efforts_map = serde_json::Map::new();
    for m in models {
        let levels: Vec<String> = m
            .reasoning
            .as_ref()
            .map(|r| r.options.keys().cloned().collect())
            .unwrap_or_default();
        let default_lvl = m.reasoning.as_ref().and_then(|r| r.default.clone());
        efforts_map.insert(
            m.id.clone(),
            json!({
                "window": m.context_window,
                "levels": levels,
                "default": default_lvl,
            }),
        );
    }
    Ok(serde_json::to_string(&efforts_map)?)
}
