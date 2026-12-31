//! Universal model discovery: OpenAI /v1/models + optional enrichers + URL-scoped cache + overrides.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::ResolvedAuth;
use crate::config::{EndpointConfig, MetadataMode, ModelDefaults, ModelOverrideRule};
use crate::http_client::get_json_with_headers;
use crate::paths::HarnessPaths;
use crate::platform::{FileLock, write_json_pretty};
use crate::reasoning::ReasoningProfile;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelKind {
    #[default]
    Generation,
    Embedding,
    Rerank,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quant: Option<String>,
    #[serde(default = "default_true")]
    pub available: bool,
    /// A listing preference, independent of whether an exact ID is usable.
    #[serde(default, deserialize_with = "optional_bool", skip_serializing_if = "Option::is_none")]
    pub catalog_visible: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    #[serde(default)]
    pub kind: ModelKind,
    #[serde(default = "default_ctx")]
    pub context_window: u64,
    #[serde(default = "default_out")]
    pub max_output_tokens: u64,
    #[serde(default = "default_modalities")]
    pub input_modalities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningProfile>,
    /// An explicit capability of this exact route, never a launch default.
    #[serde(
        default,
        deserialize_with = "fast_opt_in",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub fast_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling_defaults: Option<BTreeMap<String, f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_id: Option<String>,
}

fn optional_bool<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<bool>, D::Error> {
    Ok(Value::deserialize(d)?.as_bool())
}

fn fast_opt_in<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    Ok(optional_bool(d)? == Some(true))
}

fn default_true() -> bool {
    true
}
fn default_ctx() -> u64 {
    131_072
}
fn default_out() -> u64 {
    16_384
}
fn default_modalities() -> Vec<String> {
    vec!["text".to_string()]
}

impl ModelInfo {
    pub fn display_name(&self) -> &str {
        match self.name.trim() {
            "" => &self.id,
            name if name.chars().any(char::is_control) => &self.id,
            name => name,
        }
    }

    pub fn is_available_generation(&self) -> bool {
        self.available && !self.stale && self.kind == ModelKind::Generation
    }

    pub fn listed(&self) -> bool {
        self.catalog_visible != Some(false)
    }

    pub fn synthetic(id: &str, defaults: &ModelDefaults, overrides: &[ModelOverrideRule]) -> Self {
        let mut model = Self {
            id: id.to_string(),
            name: id.to_string(),
            engine: None,
            quant: None,
            available: true,
            catalog_visible: None,
            stale: false,
            kind: ModelKind::Generation,
            context_window: defaults.context_window,
            max_output_tokens: defaults.max_output_tokens,
            input_modalities: vec!["text".to_string()],
            reasoning: None,
            fast_mode: false,
            sampling_defaults: None,
            auto_compact_threshold: None,
            claude_profile: None,
            upstream_id: None,
        };
        apply_overrides(&mut model, overrides);
        model
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    #[serde(default)]
    pub updated_at: f64,
    #[serde(default)]
    pub gateway_url: String,
    #[serde(default = "default_ready")]
    pub gateway_status: String,
    /// Assigned on read so a persisted response cannot claim to be live.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    #[serde(default)]
    pub models: Vec<ModelInfo>,
}

fn default_ready() -> String {
    "ready".to_string()
}

impl Catalog {
    // Validate before filtering so a duplicate offline or hidden ID cannot
    // accidentally grant a capability to another route with the same name.
    fn validate_launch_capabilities(&mut self) {
        if !self
            .models
            .iter()
            .any(|m| m.fast_mode || m.reasoning.as_ref().is_some_and(|p| p.range.is_some()))
        {
            return;
        }
        let mut seen = BTreeSet::new();
        let mut duplicates = BTreeSet::new();
        for model in &self.models {
            if !seen.insert(&model.id) {
                duplicates.insert(model.id.clone());
            }
        }
        for model in &mut self.models {
            let trusted = self.gateway_status == "ready"
                && model.is_available_generation()
                && !model.id.trim().is_empty()
                && !duplicates.contains(&model.id);
            model.fast_mode &= trusted;
            if !trusted && let Some(profile) = &mut model.reasoning {
                profile.range = None;
            }
        }
    }

    pub fn generation_models(&self) -> Vec<ModelInfo> {
        self.models
            .iter()
            .filter(|m| m.listed() && m.is_available_generation())
            .cloned()
            .collect()
    }
}

fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn normalize_url_key(url: &str) -> String {
    // Paths may be case-sensitive tenant identifiers on the same host.
    url.trim().trim_end_matches('/').to_string()
}

/// Only reuse a published `catalog.json` if its `gateway_url` matches the active endpoint
/// (preventing stale models from another gateway leaking across URL changes).
fn read_matching_catalog_file(
    endpoint: &EndpointConfig,
    paths: &HarnessPaths,
    overrides: &[ModelOverrideRule],
) -> Option<Catalog> {
    let raw_path = endpoint.catalog_file.as_deref()?;
    if raw_path.trim().is_empty() {
        return None;
    }
    let resolved = paths.resolve_path(raw_path);
    if !resolved.is_file() {
        return None;
    }
    let text = fs::read_to_string(&resolved).ok()?;
    let mut catalog: Catalog = serde_json::from_str(&text).ok()?;
    let active_url = endpoint.normalized_base_url();
    if !catalog.gateway_url.trim().is_empty()
        && normalize_url_key(&catalog.gateway_url) != normalize_url_key(&active_url)
    {
        return None;
    }
    if catalog.gateway_url.trim().is_empty() {
        catalog.gateway_url = active_url;
    }
    for m in &mut catalog.models {
        if m.name.is_empty() {
            m.name = m.id.clone();
        }
        apply_overrides(m, overrides);
    }
    Some(catalog)
}

fn read_endpoint_cache(
    endpoint: &EndpointConfig,
    paths: &HarnessPaths,
    overrides: &[ModelOverrideRule],
) -> Option<Catalog> {
    let cache_path = paths.catalog_cache_file(&endpoint_cache_key(endpoint));
    if !cache_path.is_file() {
        return None;
    }
    let lookup = private_cache_path(paths, &cache_path);
    let _lock = FileLock::acquire(&lookup.with_extension("lock")).ok();
    let text = fs::read_to_string(&cache_path).ok()?;
    let mut catalog: Catalog = serde_json::from_str(&text).ok()?;
    if normalize_url_key(&catalog.gateway_url) != normalize_url_key(&endpoint.normalized_base_url())
    {
        return None;
    }
    // Only rejoin rows from the same endpoint and the same successful refresh.
    // The public JSON is also read directly by picker clients.
    if let Ok(text) = fs::read_to_string(lookup)
        && let Ok(private) = serde_json::from_str::<Catalog>(&text)
        && private.updated_at == catalog.updated_at
        && private.gateway_url == catalog.gateway_url
    {
        catalog.models.extend(private.models.into_iter().filter(|m| !m.listed()));
    }
    for m in &mut catalog.models {
        apply_overrides(m, overrides);
    }
    Some(catalog)
}

fn endpoint_cache_key(endpoint: &EndpointConfig) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(normalize_url_key(&endpoint.normalized_base_url()).as_bytes());
    for (name, value) in &endpoint.headers {
        hasher.update([0]);
        hasher.update(name.to_ascii_lowercase());
        hasher.update([0]);
        hasher.update(value);
    }
    let hex = format!("{:x}", hasher.finalize());
    format!("{}-{}", endpoint.name, &hex[..12])
}

fn private_cache_path(paths: &HarnessPaths, public: &std::path::Path) -> std::path::PathBuf {
    paths.cache_dir.join("model-lookup").join(public.file_name().unwrap())
}

fn cache_inventory(endpoint: &EndpointConfig, paths: &HarnessPaths, catalog: &Catalog) -> Result<()> {
    let public = paths.catalog_cache_file(&endpoint_cache_key(endpoint));
    let lookup = private_cache_path(paths, &public);
    let _lock = FileLock::acquire(&lookup.with_extension("lock"))?;
    let (listed, hidden) = catalog.models.iter().cloned().partition(ModelInfo::listed);
    let mut part = Catalog {
        updated_at: catalog.updated_at,
        gateway_url: catalog.gateway_url.clone(),
        gateway_status: catalog.gateway_status.clone(),
        source: None,
        models: hidden,
    };
    write_json_pretty(&lookup, &part, 0o600)?;
    part.models = listed;
    write_json_pretty(&public, &part, 0o600)
}

pub fn discover_catalog(
    endpoint: &EndpointConfig,
    auth: &ResolvedAuth,
    defaults: &ModelDefaults,
    overrides: &[ModelOverrideRule],
    paths: &HarnessPaths,
    force_refresh: bool,
) -> Result<Catalog> {
    let req = if force_refresh { InventoryRequest::Refresh } else { InventoryRequest::Browse };
    let mut catalog = discover_inventory(endpoint, auth, defaults, overrides, paths, req)?;
    if let Some(source @ ("cache" | "file")) = catalog.source
        && catalog.gateway_status == "ready"
    {
        catalog.gateway_status = if source == "cache" { "cached" } else { "published" }.into();
    }
    catalog.models.retain(ModelInfo::listed);
    Ok(catalog)
}

/// A refresh is a live check. Browsing may use a snapshot. Only an explicit
/// launch can supply a model when the service lacks a model listing route.
#[derive(Clone, Copy)]
pub(crate) enum InventoryRequest<'a> {
    Browse,
    Refresh,
    Launch { refresh: bool, manual: Option<&'a str> },
}

pub(crate) fn discover_inventory(
    endpoint: &EndpointConfig,
    auth: &ResolvedAuth,
    defaults: &ModelDefaults,
    overrides: &[ModelOverrideRule],
    paths: &HarnessPaths,
    request: InventoryRequest<'_>,
) -> Result<Catalog> {
    let url = endpoint.normalized_base_url();
    // The published file can itself be our public projection. In that case
    // read it only once, together with the matching private lookup.
    let local = read_endpoint_cache(endpoint, paths, overrides);
    let own_file = endpoint.catalog_file.as_ref().is_some_and(|path| {
        paths.resolve_path(path) == paths.catalog_cache_file(&endpoint_cache_key(endpoint))
    });
    let mut published = if own_file {
        None
    } else {
        read_matching_catalog_file(endpoint, paths, overrides)
    };
    if let (Some(file), Some(cache)) = (&mut published, &local) {
        for model in &mut file.models {
            if model.catalog_visible.is_none() {
                model.catalog_visible = cache.models.iter().find(|m| m.id == model.id)
                    .and_then(|m| m.catalog_visible);
            }
        }
        // An externally published picker may already omit the hidden routes.
        for model in cache.models.iter().filter(|m| !m.listed()) {
            if !file.models.iter().any(|m| m.id == model.id) {
                let mut hidden = model.clone();
                hidden.fast_mode = false;
                if let Some(profile) = &mut hidden.reasoning {
                    profile.range = None;
                }
                file.models.push(hidden);
            }
        }
    }
    let has_published = published.is_some();
    let mut cached = published.or(local);
    if let Some(catalog) = &mut cached {
        catalog.validate_launch_capabilities();
        catalog.source = Some(if has_published { "file" } else { "cache" });
    }

    // Keep the cache complete so changing filters also works offline.
    let filtered = |mut catalog: Catalog| {
        catalog.models.retain(|model| {
            !endpoint.compat.exclude_models.iter().any(|pattern| {
                crate::config::glob_match(pattern, &model.id)
            })
        });
        catalog
    };
    if matches!(request, InventoryRequest::Browse | InventoryRequest::Launch { refresh: false, .. })
        && let Some(catalog) = cached
    {
        return Ok(filtered(catalog));
    }

    let cached_by_id: BTreeMap<String, ModelInfo> = cached
        .as_ref()
        .map(|c| {
            c.models
                .iter()
                .cloned()
                .map(|mut m| {
                    // Only an explicit catalog can supply a missing range on a fresh listing.
                    if !has_published && let Some(profile) = &mut m.reasoning {
                        profile.range = None;
                    }
                    (m.id.clone(), m)
                })
                .collect()
        })
        .unwrap_or_default();

    let bearer = auth.bearer_token.as_deref();
    let timeout = endpoint.discovery_timeout_secs;
    let get = |path: &str, seconds| get_json_with_headers(path, bearer, seconds, &endpoint.headers);

    let listing = match get(&format!("{url}/models"), timeout) {
        Ok(value) => value,
        Err(failure) => {
            let status = failure.status;
            if let Some(code @ (404 | 405 | 501)) = status {
                if let InventoryRequest::Launch { manual, .. } = request {
                    // A known inventory still constrains model availability. A published file
                    // can supply discovery for a service which only implements inference.
                    if (has_published || manual.is_some()) && let Some(cat) = cached {
                        return Ok(filtered(cat));
                    }
                    if let Some(id) = manual {
                        // Never cache synthetic models or infer premium capabilities.
                        return Ok(Catalog {
                            updated_at: 0.0,
                            gateway_url: url,
                            gateway_status: "unverified".into(),
                            source: Some("explicit"),
                            models: vec![ModelInfo::synthetic(id, defaults, overrides)],
                        });
                    }
                }
                return Err(Error::msg(format!(
                    "Model discovery is unsupported (HTTP {code}). Check the API prefix, configure a catalog, or launch with --model ID --allow-unknown-model."
                )));
            }
            let detail = match status {
                Some(401) => "Authentication failed (HTTP 401). Check the endpoint credential.".to_owned(),
                Some(403) => "Access denied (HTTP 403). Check model-list permissions.".to_owned(),
                Some(code) => format!("Model listing failed (HTTP {code})."),
                None => failure.error.to_string(),
            };
            let hint = if cached.is_some() { " Use the catalog command without --refresh to browse the saved list." } else { "" };
            return Err(Error::msg(format!("Cannot discover models. {detail}{hint}")));
        }
    };
    let rows = listing
        .get("data")
        .and_then(|v| v.as_array())
        .ok_or_else(|| Error::msg("Endpoint /models returned an invalid payload (expected data array)"))?;

    if rows.iter().any(|row| row.get("id").and_then(Value::as_str)
        .is_none_or(|id| id.trim().is_empty() || id.chars().any(char::is_control)))
    {
        return Err(Error::msg("Endpoint /models returned an invalid payload (expected model IDs)"));
    }
    if let InventoryRequest::Launch { manual: Some(id), .. } = request
        && !rows.iter().any(|row| row["id"].as_str() == Some(id))
        && cached.as_ref().is_some_and(|cat| cat.models.iter().any(|m| m.id == id && !m.is_available_generation()))
    {
        return Err(Error::msg("The requested model is unavailable for generation."));
    }

    let root_base = url.strip_suffix("/v1").unwrap_or(&url);

    // Best-effort optional enrichers (LiteLLM /model/info, llama.cpp /props).
    let mut litellm_info: BTreeMap<String, Value> = BTreeMap::new();
    if matches!(endpoint.metadata, MetadataMode::Litellm | MetadataMode::All) {
        let legacy_base = (root_base != url).then_some(root_base);
        for base in std::iter::once(url.as_str()).chain(legacy_base) {
            let Ok(resp) = get(&format!("{base}/model/info"), timeout.min(2)) else {
                continue;
            };
            let Some(info) = resp.get("data").and_then(Value::as_array) else {
                continue;
            };
            for row in info {
                if let Some(name) = row.get("model_name").and_then(Value::as_str)
                    && (row.get("model_info").is_some_and(Value::is_object)
                        || row.get("catalog_visible").is_some_and(Value::is_boolean))
                {
                    litellm_info.insert(name.to_string(), row.clone());
                }
            }
            if !litellm_info.is_empty() {
                break;
            }
        }
    }
    let llamacpp_ctx = matches!(endpoint.metadata, MetadataMode::LlamaCpp | MetadataMode::All)
        .then(|| get(&format!("{root_base}/props"), timeout.min(2)).ok())
        .flatten()
        .and_then(|v| {
            v.get("default_generation_settings")
                .and_then(|g| g.get("n_ctx"))
                .and_then(|n| n.as_u64())
        })
        .filter(|&n| n > 0);

    let mut models = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row["id"].as_str().expect("validated model ID");
        let prior = cached_by_id.get(id);
        let mut m = normalize_http_model(
            id,
            row,
            litellm_info.get(id),
            prior,
            llamacpp_ctx,
            defaults,
        );
        // A matching published entry can enrich a plain /models row
        // or veto an opt-in. Never carry a prior HTTP opt-in forward.
        if let Some(entry) = prior.filter(|_| has_published) {
            m.fast_mode = entry.fast_mode && (row.get("fast_mode").is_none() || m.fast_mode);
        }
        apply_overrides(&mut m, overrides);
        models.push(m);
    }

    let mut catalog = Catalog {
        updated_at: now_epoch(),
        gateway_url: url.clone(),
        gateway_status: "ready".to_string(),
        source: Some("live"),
        models,
    };
    catalog.validate_launch_capabilities();
    if let Err(err) = cache_inventory(endpoint, paths, &catalog) {
        eprintln!("Warning: could not update model cache ({err})");
    }
    Ok(filtered(catalog))
}

fn normalize_http_model(
    id: &str,
    item: &Value,
    info: Option<&Value>,
    cached: Option<&ModelInfo>,
    llamacpp_ctx: Option<u64>,
    defaults: &ModelDefaults,
) -> ModelInfo {
    let meta = info.and_then(|v| v.get("model_info"));
    let caps = meta.and_then(|m| m.get("llmctl_capabilities"));

    let pick_u64 = |sources: &[Option<u64>]| -> Option<u64> {
        sources.iter().copied().flatten().find(|&v| v > 0)
    };

    let ctx = pick_u64(&[
        caps.and_then(|c| c.get("context_window")).and_then(|v| v.as_u64()),
        item.get("context_window").and_then(|v| v.as_u64()),
        item.get("max_model_len").and_then(|v| v.as_u64()),
        item.get("context_length").and_then(|v| v.as_u64()),
        item.get("meta")
            .and_then(|m| m.get("n_ctx_train"))
            .and_then(|v| v.as_u64()),
        meta.and_then(|m| m.get("context_window")).and_then(Value::as_u64),
        meta.and_then(|m| m.get("max_input_tokens")).and_then(|v| v.as_u64()),
        meta.and_then(|m| m.get("max_tokens")).and_then(|v| v.as_u64()),
        llamacpp_ctx,
        // Some basic listings expose only an input limit. Never add the output allowance.
        item.get("max_input_tokens").and_then(Value::as_u64),
        cached.map(|c| c.context_window),
    ])
    .unwrap_or(defaults.context_window);

    let max_out = pick_u64(&[
        caps.and_then(|c| c.get("max_output_tokens")).and_then(|v| v.as_u64()),
        item.get("max_output_tokens").and_then(|v| v.as_u64()),
        meta.and_then(|m| m.get("max_output_tokens")).and_then(|v| v.as_u64()),
        cached.map(|c| c.max_output_tokens),
    ])
    .unwrap_or_else(|| {
        defaults
            .known_max_output_tokens
            .min((ctx / 2).max(defaults.max_output_tokens))
    });

    let raw_kind = caps
        .and_then(|c| c.get("kind"))
        .and_then(|v| v.as_str())
        .or_else(|| meta.and_then(|m| m.get("mode")).and_then(|v| v.as_str()))
        .or_else(|| item.get("kind").and_then(|v| v.as_str()))
        .unwrap_or("generation");

    let kind = match raw_kind {
        "embedding" => ModelKind::Embedding,
        "rerank" => ModelKind::Rerank,
        _ => cached
            .map(|c| c.kind.clone())
            .unwrap_or(ModelKind::Generation),
    };

    let modalities = extract_string_list(caps.and_then(|c| c.get("input_modalities")))
        .or_else(|| extract_string_list(item.get("input_modalities")))
        .or_else(|| extract_string_list(meta.and_then(|m| m.get("input_modalities"))))
        .or_else(|| cached.map(|c| c.input_modalities.clone()))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| vec!["text".to_string()]);

    let declared_reasoning = caps
        .and_then(|c| c.get("reasoning"))
        .or_else(|| meta.and_then(|m| m.get("reasoning")))
        .or_else(|| item.get("reasoning"));
    let reasoning = declared_reasoning
        .and_then(|v| serde_json::from_value::<ReasoningProfile>(v.clone()).ok())
        .filter(|p| !p.is_empty())
        .or_else(|| {
            let mut named = cached?.reasoning.clone()?;
            if declared_reasoning.is_some() {
                named.range = None;
            }
            Some(named)
        });

    let sampling_defaults = caps
        .and_then(|c| c.get("sampling_defaults"))
        .or_else(|| meta.and_then(|m| m.get("sampling_defaults")))
        .and_then(|v| serde_json::from_value::<BTreeMap<String, f64>>(v.clone()).ok())
        .or_else(|| cached.and_then(|c| c.sampling_defaults.clone()));

    let auto_compact_threshold = caps
        .and_then(|c| c.get("auto_compact_threshold"))
        .and_then(|v| v.as_u64())
        .or_else(|| {
            meta.and_then(|m| m.get("auto_compact_threshold"))
                .and_then(|v| v.as_u64())
        })
        .or_else(|| cached.and_then(|c| c.auto_compact_threshold));

    let detail = |key| {
        [meta, item.get("model_info"), Some(item), caps]
            .into_iter()
            .flatten()
            .filter_map(|source| source.get(key).and_then(Value::as_str))
            .map(str::trim)
            .find(|s| !s.is_empty() && s.len() <= 180 && !s.chars().any(char::is_control))
            .map(str::to_owned)
    };
    let name = meta
        .and_then(|m| m.get("display_name"))
        .and_then(|v| v.as_str())
        .or_else(|| item.get("name").and_then(|v| v.as_str()))
        .or_else(|| cached.map(|c| c.name.as_str()))
        .unwrap_or(id)
        .to_string();

    let upstream_id = meta
        .and_then(|m| m.get("upstream_id"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| cached.and_then(|c| c.upstream_id.clone()));

    // Listing a registered deployment does not prove that its backend recovered.
    let mut available = None;
    let mut catalog_visible = None;
    for source in [Some(item), item.get("model_info"), info, meta, caps].into_iter().flatten() {
        if let Some(flag) = source.get("catalog_visible").and_then(Value::as_bool) {
            catalog_visible = Some(flag && catalog_visible.unwrap_or(true));
        }
        if source.get("stale").and_then(Value::as_bool) == Some(true)
            || source.get("available").and_then(Value::as_bool) == Some(false)
        {
            available = Some(false);
        } else if available.is_none() && source.get("available").and_then(Value::as_bool) == Some(true) {
            available = Some(true);
        }
    }
    let available = available.or_else(|| cached.map(|m| m.available && !m.stale)).unwrap_or(true);

    ModelInfo {
        id: id.to_string(),
        name,
        engine: detail("engine"),
        quant: detail("quant").or_else(|| detail("quantization")),
        available,
        catalog_visible: catalog_visible.or_else(|| cached.and_then(|m| m.catalog_visible)),
        stale: false,
        kind,
        context_window: ctx,
        max_output_tokens: max_out,
        input_modalities: modalities,
        reasoning,
        fast_mode: item.get("fast_mode").and_then(Value::as_bool) == Some(true),
        sampling_defaults,
        auto_compact_threshold,
        claude_profile: cached.and_then(|c| c.claude_profile.clone()),
        upstream_id,
    }
}

fn extract_string_list(val: Option<&Value>) -> Option<Vec<String>> {
    let arr = val?.as_array()?;
    let items: Vec<String> = arr
        .iter()
        .filter_map(|x| x.as_str().map(|s| s.to_string()))
        .collect();
    if items.is_empty() {
        None
    } else {
        Some(items)
    }
}

pub fn apply_overrides(model: &mut ModelInfo, overrides: &[ModelOverrideRule]) {
    for rule in overrides {
        if !rule.matches(&model.id) {
            continue;
        }
        if let Some(ctx) = rule.context_window {
            model.context_window = ctx;
        }
        if let Some(out) = rule.max_output_tokens {
            model.max_output_tokens = out;
        }
        if let Some(ref mods) = rule.input_modalities {
            model.input_modalities = mods.clone();
        }
        if let Some(ref prof) = rule.claude_profile {
            model.claude_profile = Some(prof.clone());
        }
        if let Some(t) = rule.auto_compact_threshold {
            model.auto_compact_threshold = Some(t);
        }
        if let Some(ref r) = rule.reasoning {
            model.reasoning = Some(r.clone());
        }
        if let Some(ref s) = rule.sampling_defaults {
            model.sampling_defaults = Some(s.clone());
        }
    }
}

#[cfg(test)]
mod availability_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fast_mode_requires_a_fresh_boolean_opt_in() {
        let model = |row: Value, cached: Option<&ModelInfo>| {
            normalize_http_model("chat", &row, None, cached, None, &ModelDefaults::default())
        };
        let opted_in = model(json!({"fast_mode":true}), None);
        assert!(opted_in.fast_mode);
        for row in [
            json!({}), json!({"fast_mode":false}), json!({"fast_mode":"true"}),
            json!({"fast_mode":1}), json!({"fast_mode":null}),
        ] {
            let refreshed = model(row, Some(&opted_in));
            assert!(!refreshed.fast_mode);
            assert!(serde_json::to_value(refreshed).unwrap().get("fast_mode").is_none());
        }
    }

    #[test]
    fn missing_metadata_preserves_visibility_until_explicit_restoration() {
        let model = |row: Value, cache: Option<&ModelInfo>| {
            normalize_http_model("chat", &row, None, cache, None, &ModelDefaults::default())
        };
        let hidden = model(json!({"model_info":{"catalog_visible":false}}), None);
        assert!(hidden.is_available_generation() && !hidden.listed());
        for row in [json!({}), json!({"catalog_visible":"true"}), json!({"catalog_visible":null})] {
            assert!(!model(row.clone(), Some(&hidden)).listed());
            assert!(model(row, None).listed());
        }
        assert!(model(json!({"catalog_visible":true}), Some(&hidden)).listed());
    }

    #[test]
    fn registry_is_not_a_health_check() {
        let resolve = |row: Value, info: Value, cache: Option<&ModelInfo>| {
            normalize_http_model("model", &row, Some(&json!({"model_info":info})),
                                 cache, None, &ModelDefaults::default())
        };
        let live = resolve(json!({}), json!({}), None);
        assert!(live.is_available_generation());
        let down = resolve(json!({}), json!({"stale":true,"available":false}), Some(&live));
        assert!(!down.is_available_generation());
        assert!(!resolve(json!({}), json!({}), Some(&down)).available);
        assert!(!resolve(json!({"available":true}), json!({"stale":true}), None).available);
        assert!(!resolve(json!({"available":false}), json!({"available":true}), None).available);
        assert!(resolve(json!({}), json!({"available":true,"stale":false}), Some(&down)).available);
    }
}
