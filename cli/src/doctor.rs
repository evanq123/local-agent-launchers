//! Read-only diagnostics. Only static labels, counts and status codes may leave
//! this module. Errors can contain URLs, credentials, paths and server text.
use harness_core::auth::resolve_auth;
use harness_core::config::{EndpointConfig, WorkspaceConfig};
use harness_core::http_client::api_agent;
use harness_core::installer::{current_acp_binary, current_binary, current_dir};
use harness_core::node::Node;
use harness_core::paths::HarnessPaths;
use harness_core::platform::which;
use serde_json::{Value, json};

const HELP: &str = "llm-harnesses doctor [--endpoint NAME] [--json]
Check launcher configuration, installed files, runtime presence and the live model list.
OPTIONS can advertise a route. No client, inference or update is run.
Exit 0 for no detected failures, 1 for failed checks, 2 for invalid usage or configuration.";

fn parse(args: &[String]) -> Result<Option<&str>, &'static str> {
    let mut profile = None;
    let mut iter = args.iter().map(String::as_str);
    while let Some(flag) = iter.next() {
        if flag == "--json" {
            continue;
        }
        let name = match flag {
            "--endpoint" => iter.next(),
            _ => flag.strip_prefix("--endpoint="),
        };
        if profile.is_some() || name.is_none_or(|s| s.trim().is_empty() || s.starts_with('-')) {
            return Err("invalid_arguments");
        }
        profile = name;
    }
    Ok(profile)
}

// Use the same Node candidates and installation markers as launch, without
// invoking any installed clients, shell hooks or potentially untrusted tools.
fn package_status(paths: &HarnessPaths, name: &str, node: bool) -> &'static str {
    let root = paths.install_root(name);
    if !root.join("state.json").exists() && !root.join("current").is_symlink() {
        return "not_installed";
    }
    let Ok(binary) = current_binary(&root, name) else {
        return "broken_install";
    };
    let python = if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    };
    match name {
        "dsh" | "pi" | "qwencode" if !node => "node_missing",
        "hermes" if !current_dir(&root).is_some_and(|d| d.join("venv").join(python).is_file()) => {
            "python_missing"
        }
        "vibe" if current_acp_binary(&root, name).is_err() => "acp_missing",
        "vibe"
            if binary.parent().and_then(|p| p.parent()).is_some_and(|d| {
                d.join("tools/mistral-vibe").is_dir()
                    && !d.join("tools/mistral-vibe").join(python).is_file()
            }) =>
        {
            "python_missing"
        }
        _ => "installed",
    }
}

fn local_checks(
    paths: &HarnessPaths,
    cfg: &WorkspaceConfig,
    selected: &EndpointConfig,
) -> (Value, bool) {
    let node = Node::available();
    let mut clients = json!({});
    let mut ok = cfg.endpoints.contains_key(&cfg.default_endpoint);
    for &name in super::ALL_HARNESSES {
        let installed = package_status(paths, name, node);
        // Check the normal launch route. Selecting an endpoint for doctor should
        // neither query the others nor conceal dangling per-client references.
        let route = match cfg.resolve_endpoint(name, None, None, None, None) {
            Ok(ep) if ep.name == selected.name => "selected",
            Ok(_) => "other_profile",
            Err(_) => "invalid_profile",
        };
        ok &= matches!(installed, "installed" | "not_installed") && route != "invalid_profile";
        clients[name] = json!({"installation": installed, "endpoint": route});
    }
    let runtime = json!({"node": node, "uv": which("uv").is_some(), "versions_checked": false});
    (
        json!({
            "clients": clients, "runtime": runtime,
            "default_profile_valid": cfg.endpoints.contains_key(&cfg.default_endpoint),
            "url_overridden": cfg.endpoints.get(&selected.name)
                .is_some_and(|e| e.normalized_base_url() != selected.normalized_base_url()),
        }),
        ok,
    )
}

fn check_endpoint(paths: &HarnessPaths, ep: &EndpointConfig) -> (Value, bool) {
    let mut out = json!({
        "reachable": null, "http_status": null, "model_count": null,
        "authentication": "unknown", "discovery": "not_checked",
        "protocols": {"chat_completions":"unknown", "responses":"unknown", "messages":"unknown"},
        "generation_tested": false
    });
    let Ok(auth) = resolve_auth(ep, paths) else {
        out["authentication"] = json!("credential_error");
        return (out, false);
    };
    let Ok(agent) = api_agent(ep.discovery_timeout_secs.clamp(1, 5)) else {
        out["discovery"] = json!("transport_configuration_error");
        return (out, false);
    };
    let base = ep.normalized_base_url();
    let mut request = agent
        .get(&format!("{base}/models"))
        .set("Accept", "application/json");
    for (name, value) in &ep.headers {
        request = request.set(name, value);
    }
    if let Some(token) = &auth.bearer_token {
        if token.contains(['\r', '\n']) {
            out["authentication"] = json!("credential_error");
            return (out, false);
        }
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let response = match request.call() {
        Ok(r) => Some(r),
        Err(e) => e.into_response(),
    };
    let Some(response) = response else {
        out["reachable"] = json!(false);
        out["discovery"] = json!("connection_failed");
        return (out, false);
    };
    let status = response.status();
    out["reachable"] = json!(true);
    out["http_status"] = json!(status);
    // An endpoint can ignore an Authorization header. A successful listing
    // only demonstrates that the request itself was accepted.
    out["authentication"] = json!(match status {
        401 if auth.is_keyless() => "required",
        401 => "rejected",
        403 => "forbidden",
        200..=299 if auth.is_keyless() => "not_sent",
        200..=299 => "not_rejected",
        _ => "unknown",
    });
    let state = match status {
        200..=299 => match response
            .into_json::<Value>()
            .ok()
            .as_ref()
            .and_then(|data| data["data"].as_array())
        {
            Some(rows) => {
                let count = rows
                    .iter()
                    .filter(|m| m["id"].as_str().is_some_and(|id| !id.trim().is_empty()))
                    .count();
                out["model_count"] = json!(count);
                if count > 0 {
                    "available"
                } else if rows.is_empty() {
                    "empty"
                } else {
                    "invalid_response"
                }
            }
            _ => "invalid_response",
        },
        300..=399 => "redirect_refused",
        401 | 403 => "access_denied",
        404 | 405 | 501 => "unsupported",
        _ => "http_error",
    };
    out["discovery"] = json!(state);
    if !matches!(state, "available" | "unsupported" | "empty") {
        return (out, false);
    }
    // A CORS wildcard, generic 2xx or OPTIONS refusal proves nothing about
    // generation. No auth, metadata headers, redirects or request bodies here.
    let messages = ep.effective_anthropic_base_url();
    for (kind, url) in [
        ("chat_completions", format!("{base}/chat/completions")),
        ("responses", format!("{base}/responses")),
        ("messages", format!("{messages}/v1/messages")),
    ] {
        if let Ok(r) = agent
            .request("OPTIONS", &url)
            .timeout(std::time::Duration::from_secs(2))
            .call()
            && (200..300).contains(&r.status())
            && r.header("Allow")
                .is_some_and(|s| s.split(',').any(|v| v.trim().eq_ignore_ascii_case("post")))
        {
            out["protocols"][kind] = json!("post_advertised");
        }
    }
    (out, state != "empty")
}

fn diagnose(paths: &HarnessPaths, args: &[String]) -> Result<(Value, bool), &'static str> {
    let profile = parse(args)?;
    let cfg = WorkspaceConfig::load(paths).map_err(|_| "invalid_config")?;
    let ep = cfg
        .resolve_endpoint("llm-harnesses", profile, None, None, None)
        .map_err(|_| "invalid_endpoint")?;
    let (mut report, local_ok) = local_checks(paths, &cfg, &ep);
    let (endpoint, live_ok) = check_endpoint(paths, &ep);
    let ok = local_ok && live_ok;
    report["endpoint"] = endpoint;
    report["ok"] = json!(ok);
    Ok((report, ok))
}

fn display(report: &Value) {
    let label = |v: &Value| v.as_str().unwrap_or("unknown").replace('_', " ");
    let ep = &report["endpoint"];
    let status = ep["http_status"]
        .as_u64()
        .map_or("no HTTP response".into(), |v| format!("HTTP {v}"));
    let count = ep["model_count"]
        .as_u64()
        .map_or(String::new(), |n| format!(", {n} model IDs"));
    println!(
        "Live model list    {} ({status}{count})",
        label(&ep["discovery"])
    );
    let auth = match ep["authentication"].as_str() {
        Some("not_rejected") => "request accepted, key validity unproven".into(),
        Some("not_sent") => "keyless request".into(),
        Some("credential_error") => "check the configured key source and file permissions".into(),
        _ => label(&ep["authentication"]),
    };
    println!("Authentication     {auth}");
    if ep["discovery"] == "unsupported" {
        println!(
            "Check the API prefix or use an explicit model on servers without listing support."
        );
    }
    if report["url_overridden"] == true {
        println!("The environment overrides the configured URL. Profile credentials are withheld.");
    }
    if report["default_profile_valid"] == false {
        println!("The default endpoint profile is missing.");
    }
    println!("Protocol hints     OPTIONS only, generation untested");
    for (name, hint) in ep["protocols"].as_object().unwrap() {
        println!("  {:17}{}", name.replace('_', " "), label(hint));
    }
    let presence = |key: &str| {
        if report["runtime"][key] == true {
            "found"
        } else {
            "missing"
        }
    };
    println!(
        "Runtime files      Node {}, uv {} (versions unchecked)",
        presence("node"),
        presence("uv")
    );
    println!("Client files       Installation      Normal launch endpoint");
    for (name, row) in report["clients"].as_object().unwrap() {
        println!(
            "  {name:17}{:18}{}",
            label(&row["installation"]),
            label(&row["endpoint"])
        );
    }
}

pub fn run(paths: &HarnessPaths, args: &[String]) -> harness_core::Result<i32> {
    if matches!(args, [arg] if arg == "--help" || arg == "-h") {
        println!("{HELP}");
        return Ok(0);
    }
    let json = args.iter().any(|arg| arg == "--json");
    match diagnose(paths, args) {
        Ok((report, ok)) => {
            if json {
                println!("{report}");
            } else {
                display(&report);
            }
            Ok(i32::from(!ok))
        }
        Err(code) => {
            if json {
                println!("{}", json!({"ok":false, "error":code}));
            } else {
                eprintln!("doctor failed ({code})\n{HELP}");
            }
            Ok(2)
        }
    }
}
