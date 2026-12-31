//! Generic reasoning effort normalization across all coding harnesses.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Error, Result};

pub const STANDARD_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReasoningOption {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_template_kwargs: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReasoningProfile {
    #[serde(
        default,
        deserialize_with = "read_range",
        skip_serializing_if = "Option::is_none"
    )]
    pub range: Option<ReasoningRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default)]
    pub options: BTreeMap<String, ReasoningOption>,
}

/// Dimensionless effort, never a token budget. Zero is separate from the positive grid.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReasoningRange {
    pub min: u8,
    pub max: u8,
    pub step: u8,
    pub default: u8,
    pub disabled: u8,
    pub presets: BTreeMap<String, u8>,
}

fn read_range<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<ReasoningRange>, D::Error> {
    // Malformed optional metadata must never cost a client its named choices.
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

impl ReasoningRange {
    fn contains(&self, n: u8) -> bool {
        n == 0 || (self.min..=self.max).contains(&n) && (n - self.min).is_multiple_of(self.step)
    }
}

impl ReasoningProfile {
    pub fn exact_range(&self) -> Option<&ReasoningRange> {
        let range = self.range.as_ref()?;
        let default = self.default.as_deref()?;
        (range.min > 0
            && range.min <= range.max
            && range.max <= 100
            && range.disabled == 0
            && range.step > 0
            && range.step <= 100
            && range.contains(range.max)
            && range.presets.len() == self.options.len()
            && self.has_disable()
            && range.presets.get(default) == Some(&range.default)
            && self
                .options
                .keys()
                .any(|id| range.presets.get(id) == Some(&0))
            && range.presets.iter().all(|(id, &value)| {
                self.options.contains_key(id)
                    && range.contains(value)
                    && id.len() <= 48
                    && id.starts_with(|c: char| c.is_ascii_lowercase())
                    && id.bytes().all(|c| {
                        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-')
                    })
                    && (matches!(id.as_str(), "none" | "off") == (value == 0))
            }))
        .then_some(range)
    }

    pub fn is_empty(&self) -> bool {
        self.options.is_empty()
    }

    pub fn effort_tiers(&self) -> Vec<String> {
        let mut out = Vec::new();
        for tier in ["minimal", "low", "medium", "high", "xhigh", "max"] {
            if self.options.contains_key(tier) {
                out.push(tier.to_string());
            }
        }
        out
    }

    pub fn has_disable(&self) -> bool {
        self.options.contains_key("none") || self.options.contains_key("off")
    }
}

/// Normalize the `off` alias for disabled reasoning.
pub fn normalize_effort(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => "none".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn reject_fast_effort(raw: &str) -> Result<()> {
    if raw.trim().eq_ignore_ascii_case("fast") {
        return Err(Error::msg(
            "'fast' is not a reasoning effort. Use --fast on a supported OpenClaude or OpenCodex model, or --effort none to disable reasoning.",
        ));
    }
    Ok(())
}

/// Validate a requested effort against an optional model reasoning profile.
/// When a model has no advertised profile (standard OpenAI `/v1/models`), standard
/// OpenAI effort levels are accepted cleanly via passthrough.
pub fn resolve_effort(
    requested: Option<&str>,
    profile: Option<&ReasoningProfile>,
    model_id: &str,
) -> Result<Option<String>> {
    resolve_launch_effort(requested, profile, model_id, false)
}

pub fn resolve_launch_effort(
    requested: Option<&str>,
    profile: Option<&ReasoningProfile>,
    model_id: &str,
    exact_transport: bool,
) -> Result<Option<String>> {
    if exact_transport
        && requested.is_none_or(|s| s.trim().eq_ignore_ascii_case("default"))
        && let Some(range) = profile.and_then(ReasoningProfile::exact_range)
    {
        return Ok(Some(range.default.to_string()));
    }
    let Some(raw) = requested else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.eq_ignore_ascii_case("default") {
        if let Some(default) = profile.and_then(|p| p.default.as_deref()) {
            reject_fast_effort(default)?;
            if default.parse::<f64>().is_ok() {
                return Err(Error::msg("A named reasoning default is required."));
            }
        }
        return Ok(profile.and_then(|p| p.default.clone()));
    }
    reject_fast_effort(trimmed)?;
    if trimmed.parse::<f64>().is_ok() {
        if exact_transport
            && let Some(range) = profile.and_then(ReasoningProfile::exact_range)
            && let Ok(value) = trimmed.parse::<u8>()
            && value.to_string() == trimmed
            && range.contains(value)
        {
            return Ok(Some(trimmed.to_string()));
        }
        return Err(Error::msg(format!(
            "Exact effort '{trimmed}' is unavailable for this client and model '{model_id}'. Use a supported preset."
        )));
    }
    let normalized = normalize_effort(trimmed);
    if let Some(prof) = profile.filter(|p| !p.options.is_empty()) {
        if prof.options.contains_key(&normalized) {
            return Ok(Some(normalized));
        }
        if prof.options.contains_key(trimmed) {
            return Ok(Some(trimmed.to_string()));
        }
        let valid: Vec<&str> = prof.options.keys().map(|s| s.as_str()).collect();
        return Err(Error::msg(format!(
            "Unsupported reasoning effort '{raw}' for {model_id}. Supported: {}",
            valid.join(", ")
        )));
    }
    if STANDARD_EFFORTS.contains(&normalized.as_str()) || normalized == "thinking" {
        return Ok(Some(normalized));
    }
    Err(Error::msg(format!(
        "Unsupported reasoning effort '{raw}' for {model_id}. Use one of: {}",
        STANDARD_EFFORTS.join(", ")
    )))
}

/// Map a generic effort tier into Claude Code's accepted CLI effort flag value.
pub fn to_claude_cli_effort(level: &str) -> Option<&'static str> {
    match level {
        "none" | "off" => None,
        "minimal" | "low" => Some("low"),
        "medium" => Some("medium"),
        "thinking" | "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => Some("high"),
    }
}

/// Map a generic effort tier into OMP/DSH/Vibe thinking level (`none` -> `off`, `thinking` -> `high`).
pub fn to_thinking_tier(level: &str) -> String {
    match level {
        "none" => "off".to_string(),
        "thinking" => "high".to_string(),
        other => other.to_string(),
    }
}
