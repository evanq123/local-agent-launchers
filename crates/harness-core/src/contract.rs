//! Shared Orca contract (`--orca-models-json`), interactive model picker, and common subcommands.

use std::io::{self, Write};

use serde::Serialize;

use crate::auth::resolve_auth;
use crate::cloud::CloudPolicy;
use crate::config::{EndpointConfig, WorkspaceConfig};
use crate::discovery::{discover_catalog, discover_inventory, Catalog, InventoryRequest, ModelInfo};
use crate::flags::WrapperFlags;
use crate::installer::{current_binary, current_receipt, rollback};
use crate::paths::HarnessPaths;
use crate::platform::{atomic_write_str, stdin_is_tty};
use crate::{Error, Result};

#[derive(Debug, Serialize)]
pub struct OrcaPickerModel {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quant: Option<String>,
    pub context_window: u64,
    pub reasoning: serde_json::Value,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub numeric_terminal_effort: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fast_mode: bool,
}

#[derive(Debug, Serialize)]
pub struct OrcaPickerPayload {
    pub selected: String,
    pub models: Vec<OrcaPickerModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<OrcaCapabilities>,
}

#[derive(Debug, Serialize)]
struct OrcaCapabilities {
    terminal_launch: TerminalLaunch,
}

#[derive(Debug, Serialize)]
struct TerminalLaunch {
    model: bool,
    effort: bool,
}

impl OrcaPickerPayload {
    /// Numeric requests use --effort only at launch. ACP and live controls stay discrete.
    pub fn with_exact_terminal_effort(mut self, enabled: bool) -> Self {
        for model in &mut self.models {
            model.numeric_terminal_effort = enabled && model.reasoning.get("range").is_some();
        }
        self
    }

    /// Only wrappers that consume both flags on their interactive entry point opt in.
    pub fn with_terminal_launch(mut self) -> Self {
        self.capabilities = Some(OrcaCapabilities {
            terminal_launch: TerminalLaunch {
                model: true,
                effort: true,
            },
        });
        self
    }
}

pub fn build_orca_picker_payload(
    models: &[ModelInfo],
    current: Option<&str>,
    wire_id: impl Fn(&str) -> String,
    default_if_missing: bool,
) -> OrcaPickerPayload {
    picker_payload(models, current, wire_id, default_if_missing, false)
}

/// OpenClaude and OpenCodex use bare IDs and implement the --fast contract.
pub fn build_fast_mode_picker_payload(
    models: &[ModelInfo],
    current: Option<&str>,
) -> OrcaPickerPayload {
    picker_payload(models, current, str::to_string, true, true)
}

fn picker_payload(
    models: &[ModelInfo],
    current: Option<&str>,
    wire_id: impl Fn(&str) -> String,
    default_if_missing: bool,
    supports_fast: bool,
) -> OrcaPickerPayload {
    let mut models: Vec<_> = models
        .iter()
        .filter(|m| m.listed() && m.is_available_generation())
        .collect();
    crate::order::sort_for_display(&mut models);
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    let selected_bare = match current {
        Some(c) if ids.contains(&c) => Some(c.to_string()),
        _ if default_if_missing => ids.iter().min().map(|s| (*s).to_string()),
        _ => None,
    };
    let selected = selected_bare.map(|s| wire_id(&s)).unwrap_or_default();
    let rows = models
        .iter()
        .map(|m| OrcaPickerModel {
            id: wire_id(&m.id),
            name: m.display_name().to_owned(),
            engine: m.engine.clone(),
            quant: m.quant.clone(),
            context_window: m.context_window,
            fast_mode: supports_fast && m.fast_mode,
            numeric_terminal_effort: false,
            reasoning: m
                .reasoning
                .as_ref()
                .and_then(|r| {
                    let mut value = serde_json::to_value(r).ok()?;
                    if r.exact_range().is_none() {
                        value.as_object_mut()?.remove("range");
                    }
                    Some(value)
                })
                .unwrap_or_else(|| serde_json::json!({})),
        })
        .collect();
    OrcaPickerPayload {
        selected,
        models: rows,
        capabilities: None,
    }
}

/// Keep the exact selection's provider definition for this launch only.
/// Reject known offline and non-generation IDs before any unknown-ID fallback.
pub fn retain_launch_models(models: &mut Vec<ModelInfo>, requested: Option<&str>) -> Result<()> {
    if let Some(id) = requested
        && models.iter().any(|m| m.id == id && !m.is_available_generation())
    {
        return Err(Error::msg(format!(
            "Model '{id}' is unavailable for generation. Choose another model with --pick-model."
        )));
    }
    models.retain(|m| m.is_available_generation() && (m.listed() || Some(m.id.as_str()) == requested));
    Ok(())
}

/// Interactive or non-interactive model selection across available generation models.
pub fn select_model(
    models: &mut Vec<ModelInfo>,
    saved: Option<&str>,
    explicit: Option<&str>,
    pick: bool,
    allow_unknown: bool,
    defaults: &crate::config::ModelDefaults,
    overrides: &[crate::config::ModelOverrideRule],
) -> Result<String> {
    retain_launch_models(models, explicit.or(saved.filter(|_| !pick)))?;
    if let Some(req) = explicit {
        if models.iter().any(|m| m.id == req) {
            return Ok(req.to_string());
        }
        if allow_unknown {
            models.push(ModelInfo::synthetic(req, defaults, overrides));
            return Ok(req.to_string());
        }
        return Err(Error::msg(format!(
            "Model '{req}' was not found on the active endpoint. Pass --allow-unknown-model to use it anyway."
        )));
    }
    if !pick
        && let Some(cur) = saved
            && models.iter().any(|m| m.id == cur) {
                return Ok(cur.to_string());
            }
    if models.is_empty() {
        return Err(Error::msg(
            "No generation models are available on the active endpoint.",
        ));
    }
    if !stdin_is_tty() {
        let mut ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        ids.sort_unstable();
        return Ok(ids[0].to_string());
    }
    let choices = crate::order::display_order(models);
    for (idx, model) in choices.iter().enumerate() {
        let name = model.display_name();
        if name == model.id {
            eprintln!("{:2}. {}", idx + 1, name);
        } else {
            eprintln!("{:2}. {} [{}]", idx + 1, name, model.id);
        }
    }
    eprint!("Model number: ");
    let _ = io::stderr().flush();
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let chosen: usize = input
        .trim()
        .parse()
        .map_err(|_| Error::msg("Invalid model selection"))?;
    if chosen == 0 || chosen > choices.len() {
        return Err(Error::msg("Invalid model selection"));
    }
    Ok(choices[chosen - 1].id.clone())
}

/// Resolved runtime context for a harness invocation.
pub struct LaunchContext {
    pub paths: HarnessPaths,
    pub config: WorkspaceConfig,
    pub endpoint: EndpointConfig,
    pub cloud: CloudPolicy,
    pub flags: WrapperFlags,
}

impl LaunchContext {
    pub fn allows_exact_effort(&self) -> bool {
        self.endpoint
            .compat
            .reasoning_transport
            .allows_exact_effort()
    }

    pub fn load(
        harness: &str,
        raw_args: &[String],
        consume_model: bool,
        consume_provider: bool,
    ) -> Result<Self> {
        let paths = HarnessPaths::resolve();
        let config = WorkspaceConfig::load(&paths)?;
        let flags = crate::flags::parse_launch_flags(
            raw_args,
            consume_model,
            consume_provider,
            consume_model && matches!(harness, "openclaude" | "opencodex"),
        )?;
        let endpoint = config.resolve_endpoint(
            harness,
            flags.endpoint.as_deref(),
            flags.base_url.as_deref(),
            flags.api_key_env.as_deref(),
            flags.wire_api,
        )?;
        let cloud = config.launch_policy(harness, &flags.allow_cloud, &endpoint);
        Ok(Self {
            paths,
            config,
            endpoint,
            cloud,
            flags,
        })
    }

    /// For selection only. Pass through select_model or retain_launch_models
    /// before writing provider settings. Listings always use discover().
    pub fn launch_inventory(&self, force_refresh: bool) -> Result<Vec<ModelInfo>> {
        self.launch_inventory_for(force_refresh, self.flags.model.as_deref())
    }

    /// Some clients use a native provider prefix or a model/effort tuple.
    /// Test the actual endpoint ID, never the formatted native argument.
    pub fn launch_inventory_for(&self, refresh: bool, explicit: Option<&str>) -> Result<Vec<ModelInfo>> {
        Ok(self.launch_catalog(refresh, explicit)?.models)
    }

    fn launch_catalog(&self, refresh: bool, explicit: Option<&str>) -> Result<Catalog> {
        let manual = explicit.filter(|_| self.flags.allow_unknown_model && !self.flags.pick_model);
        if let Some(id) = explicit {
            if id.is_empty() || id.trim() != id || id.chars().any(char::is_control) {
                return Err(Error::msg("Expected a non-empty model ID without control characters."));
            }
            if self.endpoint.compat.exclude_models.iter().any(|pattern| crate::config::glob_match(pattern, id)) {
                return Err(Error::msg("The selected model is excluded by this endpoint's policy."));
            }
        }
        let mut catalog = self.inventory(InventoryRequest::Launch { refresh, manual })?;
        if let Some(id) = manual {
            // Filtering out a known disabled model must not turn it into an unknown one.
            if catalog.models.iter().any(|m| m.id == id && !m.is_available_generation()) {
                return Err(Error::msg("The requested model is unavailable for generation."));
            }
            if !self.flags.fast && !catalog.models.iter().any(|m| m.id == id) {
                catalog.models.push(ModelInfo::synthetic(id, &self.config.defaults, &self.config.model_overrides));
            }
        }
        Ok(catalog)
    }

    /// Resolve both terminal and ACP controls before mutating the client's
    /// home or starting an adapter. No fallback to a different fast route.
    pub fn select_model_with_effort(
        &self,
        models: &mut Vec<ModelInfo>,
        saved: Option<&str>,
        pick: bool,
    ) -> Result<(String, Option<String>)> {
        self.select_launch_model(models, saved, pick, false)
    }

    pub fn select_launch_model(
        &self,
        models: &mut Vec<ModelInfo>,
        saved: Option<&str>,
        pick: bool,
        exact_transport: bool,
    ) -> Result<(String, Option<String>)> {
        let explicit = self.flags.model.as_deref();
        let requested = explicit.or(saved.filter(|_| !pick));
        if self.flags.fast
            && let Some(id) = requested
            && !models.iter().any(|m| m.id == id)
        {
            return Err(Error::msg(format!(
                "Cannot use --fast with unknown model '{id}'. Choose a catalog model with fast_mode: true."
            )));
        }
        let selected = select_model(
            models,
            saved,
            explicit,
            pick,
            self.flags.allow_unknown_model,
            &self.config.defaults,
            &self.config.model_overrides,
        )?;
        let model = models.iter().find(|m| m.id == selected);
        if self.flags.fast && !model.is_some_and(|m| m.fast_mode && m.is_available_generation()) {
            return Err(Error::msg(format!(
                "Model '{selected}' does not advertise fast_mode: true. Omit --fast or choose a supported model."
            )));
        }
        let effort = crate::reasoning::resolve_launch_effort(
            self.flags.effort.as_deref(),
            model.and_then(|m| m.reasoning.as_ref()),
            &selected,
            exact_transport,
        )?;
        Ok((selected, effort))
    }

    fn inventory(&self, request: InventoryRequest<'_>) -> Result<Catalog> {
        let auth = resolve_auth(&self.endpoint, &self.paths)?;
        discover_inventory(
            &self.endpoint,
            &auth,
            &self.config.defaults,
            &self.config.model_overrides,
            &self.paths,
            request,
        )
    }

    pub fn discover(&self, force_refresh: bool) -> Result<Catalog> {
        let auth = resolve_auth(&self.endpoint, &self.paths)?;
        discover_catalog(
            &self.endpoint,
            &auth,
            &self.config.defaults,
            &self.config.model_overrides,
            &self.paths,
            force_refresh,
        )
    }
}

/// Handle universal maintenance subcommands shared by every harness binary.
/// Returns `Ok(Some(exit_code))` if handled, or `Ok(None)` to proceed with launch.
pub fn handle_common_subcommand(
    harness: &str,
    args: &[String],
    install_fn: impl FnOnce(&HarnessPaths, &WorkspaceConfig) -> Result<()>,
) -> Result<Option<i32>> {
    let Some(first) = args.first().map(|s| s.as_str()) else {
        return Ok(None);
    };
    let paths = HarnessPaths::resolve();
    let cfg = WorkspaceConfig::load(&paths)?;

    match first {
        "install" | "update" | "--update" | "upgrade" => {
            install_fn(&paths, &cfg)?;
            Ok(Some(0))
        }
        "rollback" => {
            let receipt = rollback(&paths.install_root(harness), harness)?;
            println!("Rolled back {harness} to {}", receipt.version);
            Ok(Some(0))
        }
        // Embedded routers need the current exact route across a refresh.
        // Never write this launch-specific response into the public catalog.
        "--router-catalog" => {
            let selected = args.get(1).map(String::as_str);
            let options = args.get(2..).unwrap_or_default();
            let ctx = LaunchContext::load(harness, options, false, false)?;
            let refresh = selected.is_none() || options.iter().any(|a| a == "--refresh");
            let mut cat = ctx.launch_catalog(refresh, selected)?;
            cat.models.retain(|m| m.listed() || Some(m.id.as_str()) == selected);
            crate::order::sort_for_display(&mut cat.models);
            println!("{}", serde_json::to_string(&cat)?);
            Ok(Some(0))
        }
        "catalog" => {
            let refresh = args.iter().any(|a| a == "--refresh");
            let ctx = LaunchContext::load(harness, &args[1..], false, false)?;
            let mut cat = ctx.discover(refresh)?;
            crate::order::sort_for_display(&mut cat.models);
            println!("{}", serde_json::to_string_pretty(&cat)?);
            Ok(Some(0))
        }
        "status" => {
            let root = paths.install_root(harness);
            let receipt = current_receipt(&root);
            let bin = current_binary(&root, harness).ok();
            let ep = cfg.resolve_endpoint(harness, None, None, None, None)?;
            let cloud = cfg.resolve_cloud_policy(harness, &[]);
            let info = serde_json::json!({
                "harness": harness,
                "installed": receipt.is_some(),
                "version": receipt.as_ref().map(|r| &r.version),
                "binary": bin.map(|p| p.display().to_string()),
                "home": paths.harness_home(harness).display().to_string(),
                "config_file": paths.config_file().display().to_string(),
                "endpoint": {
                    "name": ep.name,
                    "base_url": ep.normalized_base_url(),
                    "wire_api": ep.wire_api,
                },
                "cloud_policy": {
                    "mode": cloud.mode,
                    "allowed": cloud.allowed,
                }
            });
            println!("{}", serde_json::to_string_pretty(&info)?);
            Ok(Some(0))
        }
        "config" if args.get(1).map(|s| s.as_str()) == Some("init") => {
            let cfg_file = paths.config_file();
            if cfg_file.exists() && !args.iter().any(|a| a == "--force") {
                return Err(Error::msg(format!(
                    "Config already exists at {} (pass --force to overwrite)",
                    cfg_file.display()
                )));
            }
            atomic_write_str(&cfg_file, WorkspaceConfig::sample_toml(), 0o600)?;
            println!("Wrote starter configuration to {}", cfg_file.display());
            Ok(Some(0))
        }
        _ => Ok(None),
    }
}
