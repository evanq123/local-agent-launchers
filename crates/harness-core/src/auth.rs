//! Universal endpoint authentication (keyless, env var, owner-only file, or auto).

use std::fs;
use std::path::Path;

use crate::config::{AuthConfig, EndpointConfig};
use crate::paths::HarnessPaths;
use crate::platform::check_secret_permissions;
use crate::{Error, Result};

pub const KEYLESS_PLACEHOLDER: &str = "local-no-key";

/// Routers run another copy of the launcher to refresh discovery. Bind the client key
/// to that invocation's harness, profile and complete URL (including the path).
pub(crate) const GATEWAY_SCOPE: &str = "LLM_HARNESS_GATEWAY_SCOPE";

pub(crate) fn gateway_scope(harness: &str, endpoint: &EndpointConfig) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [
        harness,
        &endpoint.name,
        &endpoint.normalized_base_url(),
        &endpoint.effective_anthropic_base_url(),
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())
}

/// Never forward ambient gateway credentials to a second destination. A named
/// credential in the selected profile or an explicit command-line choice is
/// independent of the default endpoint's automatic lookup.
pub(crate) fn scoped_auth(
    harness: &str,
    endpoint: &EndpointConfig,
    default_profile: bool,
    url_changed: bool,
    explicit_var: Option<&str>,
) -> AuthConfig {
    if let Some(var) = explicit_var.map(str::trim).filter(|v| !v.is_empty()) {
        return AuthConfig::Env { var: var.to_string() };
    }
    if let Some(scope) = std::env::var_os(GATEWAY_SCOPE) {
        if scope == gateway_scope(harness, endpoint).as_str() {
            // The parent already selected a credential (or a keyless placeholder).
            // Never fall back to the user's gateway-key file on a router refresh.
            return match std::env::var("LLM_GATEWAY_API_KEY") {
                Ok(key) if !key.is_empty() && key != KEYLESS_PLACEHOLDER => {
                    AuthConfig::Env { var: "LLM_GATEWAY_API_KEY".into() }
                }
                _ => AuthConfig::None,
            };
        }
        if matches!(&endpoint.auth, AuthConfig::Auto)
            || matches!(&endpoint.auth, AuthConfig::Env { var } if var.eq_ignore_ascii_case("LLM_GATEWAY_API_KEY"))
        {
            return AuthConfig::None;
        }
    }
    if url_changed || (!default_profile && matches!(endpoint.auth, AuthConfig::Auto)) {
        return AuthConfig::None;
    }
    endpoint.auth.clone()
}

#[derive(Debug, Clone)]
pub struct ResolvedAuth {
    /// Bearer token sent on HTTP discovery requests (`None` for keyless endpoints).
    pub bearer_token: Option<String>,
}

impl ResolvedAuth {
    /// Value supplied to harness binaries that require a non-empty API key env var.
    pub fn client_key(&self) -> &str {
        self.bearer_token.as_deref().unwrap_or(KEYLESS_PLACEHOLDER)
    }

    pub fn is_keyless(&self) -> bool {
        self.bearer_token.is_none()
    }
}

pub fn read_secret_file(path: &Path) -> Result<String> {
    check_secret_permissions(path)?;
    let value = fs::read_to_string(path)?.trim().to_string();
    if value.is_empty() || value.contains('\n') || value.contains('\r') {
        return Err(Error::msg(format!(
            "Invalid credential file: {}",
            path.display()
        )));
    }
    Ok(value)
}

pub fn resolve_auth(endpoint: &EndpointConfig, paths: &HarnessPaths) -> Result<ResolvedAuth> {
    match &endpoint.auth {
        AuthConfig::None => Ok(ResolvedAuth { bearer_token: None }),
        AuthConfig::Env { var } => {
            let val = std::env::var(var)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    Error::msg(format!(
                        "Endpoint '{}' requires environment variable {var} to be set",
                        endpoint.name
                    ))
                })?;
            Ok(ResolvedAuth {
                bearer_token: Some(val),
            })
        }
        AuthConfig::File { path } => {
            let resolved = paths.resolve_path(path);
            let val = read_secret_file(&resolved)?;
            Ok(ResolvedAuth {
                bearer_token: Some(val),
            })
        }
        AuthConfig::Auto => {
            // 1. Explicit env var
            for var in ["LLM_GATEWAY_API_KEY", "LLM_API_KEY"] {
                if let Ok(val) = std::env::var(var) {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        return Ok(ResolvedAuth {
                            bearer_token: Some(trimmed.to_string()),
                        });
                    }
                }
            }
            // 2. Explicit key file env var
            if let Ok(raw) = std::env::var("LLM_GATEWAY_KEY_FILE") {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    let p = paths.resolve_path(trimmed);
                    return Ok(ResolvedAuth {
                        bearer_token: Some(read_secret_file(&p)?),
                    });
                }
            }
            // 3. Optional legacy workspace key file if LLM_HARNESSES_ROOT is set
            if let Some(ref legacy) = paths.legacy_root {
                let candidate = legacy.join(".runtime/credentials/gateway/client-key");
                if candidate.is_file() {
                    return Ok(ResolvedAuth {
                        bearer_token: Some(read_secret_file(&candidate)?),
                    });
                }
            }
            // 4. Optional standard config dir key file
            let default_file = paths.config_dir.join("gateway-key");
            if default_file.is_file() {
                return Ok(ResolvedAuth {
                    bearer_token: Some(read_secret_file(&default_file)?),
                });
            }
            // 5. Keyless local server (Ollama, llama.cpp, vLLM, LM Studio, etc.)
            Ok(ResolvedAuth { bearer_token: None })
        }
    }
}
