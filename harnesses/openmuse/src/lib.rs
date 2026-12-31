//! OpenMuse keeps Muse's native terminal, MSP and ACP transports behind one endpoint policy.
mod bridge;
mod chat;

use harness_core::{
    Error, Result,
    auth::resolve_auth,
    contract::{LaunchContext, build_orca_picker_payload, handle_common_subcommand},
    openmuse::{install, resolve_binary},
    platform::{current_env, ensure_private_dir, write_json_pretty},
    privacy::build_private_env,
};
use serde_json::json;
use std::process::Command;

const NAME: &str = "openmuse";

fn forbidden(args: &[String]) -> bool {
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if matches!(arg, "-c" | "--config") {
            if !iter
                .next()
                .is_some_and(|v| v.starts_with("mcp_servers.") && v.contains('='))
            {
                return true;
            }
        } else if arg.starts_with("-c")
            || matches!(
                arg.split('=').next(),
                Some(
                    "--config"
                        | "--api-key-stdin"
                        | "--fast"
                        | "--reasoning-effort"
                        | "--join"
                        | "--listen"
                )
            )
        {
            return true;
        }
    }
    false
}

pub fn run(args: &[String]) -> Result<i32> {
    if let Some(code) = handle_common_subcommand(NAME, args, install)? {
        return Ok(code);
    }
    let picker = args.first().is_some_and(|a| a == "--orca-models-json");
    let ctx = LaunchContext::load(NAME, if picker { &args[1..] } else { args }, true, true)?;
    let exact_transport = ctx.allows_exact_effort();
    if picker {
        let models = ctx.discover(false)?.generation_models();
        let payload = build_orca_picker_payload(&models, None, str::to_owned, true)
            .with_terminal_launch()
            .with_exact_terminal_effort(exact_transport);
        println!("{}", serde_json::to_string(&payload)?);
        return Ok(0);
    }
    let mut native = ctx.flags.passthrough.clone();
    if native.first().is_some_and(|s| s == "--acp") {
        native[0] = "acp".into()
    }
    let mode = native.first().map(String::as_str).unwrap_or("");
    if matches!(mode, "login" | "logout" | "auth" | "usage" | "attach")
        || ctx.flags.provider.is_some()
        || ctx.flags.allow_unknown_model
        || forbidden(&native)
    {
        return Err(Error::msg(
            "OpenMuse requires a configured endpoint and a listed model. Use --endpoint, --model and --effort instead of native routing overrides.",
        ));
    }
    let exe = resolve_binary(&ctx.paths)?;
    let home = ctx.paths.harness_home(NAME);
    ensure_private_dir(&home)?;
    let home = home.canonicalize()?;
    let mut policy = ctx.cloud.clone();
    let inherited = current_env();
    let credential_vars: Vec<_> = policy
        .credentials
        .values()
        .filter_map(|v| v.env_var.clone())
        .collect();
    policy.credentials.clear();
    policy.mode = harness_core::cloud::CloudMode::None;
    policy.allowed.clear();
    let mut env = build_private_env(
        NAME,
        &inherited,
        &policy,
        &ctx.paths,
        &[
            "MUSE_",
            "META_",
            "TBH_",
            "OPENMUSE_",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
        ],
    )?;
    env.retain(|key, _| {
        let is_credential = credential_vars.iter().any(|v| v.eq_ignore_ascii_case(key));
        let is_endpoint_key = matches!(
            &ctx.endpoint.auth,
            harness_core::config::AuthConfig::Env { var } if key.eq_ignore_ascii_case(var)
        );
        !is_credential && !is_endpoint_key
    });
    // A private config per process prevents concurrent sessions sharing credentials or a listener.
    let cfg = tempfile::Builder::new()
        .prefix("session-")
        .tempdir_in(&home)?;
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .envs(env)
        .env("XDG_CONFIG_HOME", cfg.path())
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("MUSE_NO_AUTO_UPDATE", "1")
        .env("MUSE_LOGIN", "0")
        .env("MUSE_ENABLE_WEB_TOOLS", "0")
        .env("TBH_CREDENTIAL_BACKEND", "file")
        .env("TBH_DISABLE_TELEMETRY", "1");
    if matches!(native.as_slice(),[v] if matches!(v.as_str(),"--version"|"-V"|"--help"|"-h"))
        || matches!(native.as_slice(),[_,v] if v=="--help"||v=="-h"||v=="--json" && mode=="--version")
    {
        return wait(cmd.args(&native));
    }
    if inherited
        .get("MUSE_DISABLE_APPROVAL_JUDGE")
        .is_some_and(|v| v == "1")
    {
        cmd.env("MUSE_DISABLE_APPROVAL_JUDGE", "1");
    }
    let protocol = matches!(mode, "serve" | "acp");
    let exact_terminal =
        exact_transport && !protocol && !native.iter().any(|a| a == "--list-models");
    let mut models = ctx.launch_inventory(false)?;
    if exact_terminal
        && (ctx
            .flags
            .effort
            .as_deref()
            .is_some_and(|v| v.trim().parse::<u8>().is_ok())
            || models.iter().any(|model| {
                model
                    .reasoning
                    .as_ref()
                    .and_then(|p| p.exact_range())
                    .is_some()
                    && ctx.flags.model.as_ref().is_none_or(|id| id == &model.id)
            }))
    {
        models = ctx.launch_inventory(true)?;
    }
    models.retain(|m| m.listed() && m.is_available_generation());
    harness_core::order::sort_for_display(&mut models);
    let saved = (!ctx.flags.pick_model)
        .then(|| models.iter().map(|m| m.id.clone()).min())
        .flatten();
    let (selected, effort) = ctx.select_launch_model(
        &mut models,
        saved.as_deref(),
        ctx.flags.pick_model,
        exact_terminal,
    )?;
    let exact = effort.as_deref().and_then(|v| v.parse::<u8>().ok());
    let auth = resolve_auth(&ctx.endpoint, &ctx.paths)?;
    let bridge = bridge::start(ctx.endpoint, auth, models, &selected, exact)?;
    let dir = cfg.path().join("muse");
    ensure_private_dir(&dir)?;
    write_json_pretty(
        &dir.join("settings.json"),
        &json!({
            "schema_version":1,"endpoint_transport":{"base_url":bridge.url,"auth":"bearer"},
            "telemetry":{"enabled":false},"tui":{"feedback_enabled":false}
        }),
        0o600,
    )?;
    cmd.env("META_API_KEY", bridge.token);
    if protocol || mode == "exec" {
        cmd.arg(&native[0]);
        native.remove(0);
    }
    if !native.iter().any(|a| a == "--list-models") {
        cmd.arg("--model").arg(selected);
        if let Some(level) = effort.filter(|_| exact.is_none()) {
            if protocol {
                cmd.arg("-c")
                    .arg(format!("reasoning_effort={}", json!(level)));
            } else {
                cmd.arg("--effort").arg(level);
            }
        }
    }
    wait(cmd.args(native))
}

fn wait(cmd: &mut Command) -> Result<i32> {
    #[cfg(unix)]
    let mut signals =
        signal_hook::iterator::Signals::new([libc::SIGTERM, libc::SIGHUP, libc::SIGINT])?;
    let mut child = cmd.spawn()?;
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        std::thread::spawn(move || {
            for sig in signals.forever() {
                // SAFETY: forward shutdown to the process spawned by this wrapper.
                unsafe {
                    libc::kill(pid, sig);
                }
            }
        });
    }
    Ok(child.wait()?.code().unwrap_or(1))
}
