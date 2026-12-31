//! All doctor checks use a disposable install root and a loopback HTTP server.
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

fn doctor(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_llm-harnesses"));
    cmd.env_clear()
        .current_dir(home)
        .env("HOME", home)
        .env("LLM_HARNESS_HOME", home)
        .env("NVM_DIR", home.join("nvm"))
        .arg("doctor");
    #[cfg(windows)]
    cmd.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    cmd
}

fn config(home: &Path, text: &str) {
    fs::create_dir_all(home.join("config")).unwrap();
    fs::write(home.join("config/config.toml"), text).unwrap();
}

fn output(command: &mut Command, code: i32) -> Output {
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(code));
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("REDACT"));
        assert!(!text.contains("127.0.0.1"));
    }
    output
}

fn parse(out: &Output) -> Value {
    assert!(out.stderr.is_empty());
    serde_json::from_slice(&out.stdout).unwrap()
}

// Record headers for each method. The options routes intentionally offer weak
// or conflicting evidence about POST availability.
fn serve(status: u16, body: &str, run: impl FnOnce(&str)) -> Vec<String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut reads = vec![];
            while !done.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                // Accepted sockets inherit non-blocking mode on Windows.
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let request = BufReader::new(&stream)
                    .lines().map(Result::unwrap)
                    .take_while(|s| !s.is_empty())
                    .collect::<Vec<_>>().join("\n");
                let opts = request.starts_with("OPTIONS ");
                let code = if opts { 200 } else { status };
                let extra = if request.starts_with("OPTIONS /v1/responses ") {
                    "Allow: HEAD, POST\r\n".to_string()
                } else if status == 302 {
                    format!("Location: {url}/REDACT\r\n")
                } else {
                    "Access-Control-Allow-Methods: POST\r\n".to_string()
                };
                reads.push(request);
                let reply = format!("HTTP/1.1 {code} OK\r\n{extra}Connection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len());
                stream.write_all(reply.as_bytes()).unwrap();
            }
            reads
        });
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let guard = Stop(&done);
        run(&url);
        drop(guard);
        worker.join().unwrap()
    })
}

#[test]
fn probes_only_the_selected_profile_without_inference_or_disclosing_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let requests = serve(200, r#"{"data":[{"id":"REDACT"}]}"#, |url| {
        config(
            home,
            &format!(
                r#"
default_endpoint = "other"
[endpoints.other]
base_url = "{url}/other"
[endpoints.REDACT]
base_url = "{url}/v1"
anthropic_base_url = "{url}/extra"
auth = {{ mode = "env", var = "REDACT_KEY" }}
headers = {{ X-Example = "REDACT-header" }}
"#
            ),
        );
        let path = home.join("config/config.toml");
        let before = fs::read(&path).unwrap();
        let mut cmd = doctor(home);
        cmd.env("REDACT_KEY", "REDACT-key").arg("--endpoint=REDACT");
        let human = output(&mut cmd, 0);
        assert!(String::from_utf8_lossy(&human.stdout).contains("generation untested"));
        let report = parse(&output(cmd.arg("--json"), 0));
        assert_eq!(report["clients"].as_object().unwrap().len(), 10);
        assert_eq!(report["clients"]["openmuse"]["endpoint"], "other_profile");
        assert_eq!(report["clients"]["pi"]["endpoint"], "other_profile");
        let ep = &report["endpoint"];
        assert_eq!(ep["reachable"], true);
        assert_eq!(ep["authentication"], "not_rejected");
        assert_eq!(ep["discovery"], "available");
        assert_eq!(ep["model_count"], 1);
        assert_eq!(ep["protocols"]["responses"], "post_advertised");
        assert_eq!(ep["protocols"]["chat_completions"], "unknown");
        assert_eq!(ep["generation_tested"], false);
        assert_eq!(fs::read(path).unwrap(), before);
        assert!(!home.join("cache").exists() && !home.join("data").exists());
    });
    assert_eq!(requests.len(), 8);
    for calls in requests.as_chunks::<4>().0 {
        assert!(calls[0].starts_with("GET /v1/models "));
        assert!(calls[0].contains("Bearer REDACT-key"));
        assert!(calls[0].contains("REDACT-header"));
        for (request, path) in calls[1..].iter().zip([
            "/v1/chat/completions",
            "/v1/responses",
            "/extra/v1/messages",
        ]) {
            assert!(request.starts_with(&format!("OPTIONS {path} ")));
            assert!(!request.contains("REDACT"));
        }
    }
}

#[test]
fn ignores_cached_readiness_and_never_follows_redirects() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for (status, state, auth) in [
        (401, "access_denied", "rejected"),
        (403, "access_denied", "forbidden"),
        (503, "http_error", "unknown"),
        (302, "redirect_refused", "unknown"),
        (200, "invalid_response", "not_rejected"),
    ] {
        let calls = serve(status, "REDACT", |url| {
            config(
                home,
                &format!("[endpoints.local]\nbase_url='{url}/v1'\ncatalog_file='catalog.json'"),
            );
            fs::write(home.join("config/catalog.json"),format!(r#"{{"gateway_url":"{url}/v1","gateway_status":"ready","updated_at":1,"models":[{{"id":"cached"}}]}}"#)).unwrap();
            let report = parse(&output(
                doctor(home).env("LLM_API_KEY", "REDACT").arg("--json"),
                1,
            ));
            let ep = &report["endpoint"];
            assert_eq!(ep["http_status"], status);
            assert_eq!(ep["authentication"], auth);
            assert_eq!(ep["discovery"], state);
            assert_eq!(ep["reachable"], true);
        });
        assert_eq!(calls.len(), 1);
    }
}

#[test]
fn missing_discovery_does_not_claim_authentication_or_generation_support() {
    let dir = tempfile::tempdir().unwrap();
    for status in [404, 405, 501] {
        serve(status, "REDACT", |url| {
            config(
                dir.path(),
                &format!("[endpoints.local]\nbase_url='{url}/v1'"),
            );
            let ep = &parse(&output(doctor(dir.path()).arg("--json"), 0))["endpoint"];
            assert_eq!(ep["discovery"], "unsupported");
            assert_eq!(ep["authentication"], "unknown");
            assert_eq!(ep["generation_tested"], false);
        });
    }
}

#[test]
fn reports_bad_flags_config_and_missing_key_without_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let calls = serve(200, "{}", |url| {
        config(
            home,
            &format!("[endpoints.local]\nbase_url='{url}/v1'\nauth={{mode='env',var='REDACT'}}"),
        );
        let r = parse(&output(
            doctor(home).args(["--json", "--endpoint", "local"]),
            1,
        ));
        assert_eq!(r["endpoint"]["authentication"], "credential_error");
        assert!(r["endpoint"]["reachable"].is_null());
        for flag in ["--endpoint=REDACT", "--endpoint", "--force-REDACT"] {
            output(doctor(home).args(["--json", flag]), 2);
        }
        config(home, "[invalid REDACT");
        let r = parse(&output(doctor(home).arg("--json"), 2));
        assert_eq!(r["error"], "invalid_config");
    });
    assert!(calls.is_empty());
}

#[test]
fn checks_per_client_overrides_and_local_installation_files_without_starting_them() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    serve(200, r#"{"data":[{"id":"test"}]}"#, |url| {
        config(
            home,
            &format!("[endpoints.local]\nbase_url='{url}/v1'\n[harnesses.vibe]\nendpoint='REDACT'"),
        );
        let root = home.join("data/installations/pi");
        fs::create_dir_all(root.join("test")).unwrap();
        fs::write(root.join("state.json"), r#"{"current":"test"}"#).unwrap();
        let r = parse(&output(doctor(home).arg("--json"), 1));
        assert_eq!(r["clients"]["vibe"]["endpoint"], "invalid_profile");
        assert_eq!(r["clients"]["pi"]["installation"], "broken_install");
        fs::write(
            root.join("test/receipt.json"),
            r#"{"version":"1","binary":"client"}"#,
        )
        .unwrap();
        fs::write(root.join("test/client"), "").unwrap();
        let r = parse(&output(
            doctor(home)
                .env("LLM_HARNESS_NODE", home.join("missing"))
                .arg("--json"),
            1,
        ));
        assert_eq!(r["clients"]["pi"]["installation"], "node_missing");
        let node = home.join(if cfg!(windows) { "node.exe" } else { "node" });
        fs::write(&node, "#!/bin/sh\necho unexpected > ran").unwrap();
        harness_core::platform::chmod_executable(&node).unwrap();
        let r = parse(&output(
            doctor(home).env("LLM_HARNESS_NODE", node).arg("--json"),
            1,
        ));
        assert_eq!(r["runtime"]["node"], true);
        assert_eq!(r["clients"]["pi"]["installation"], "installed");
        assert!(!home.join("ran").exists());
    });
}

#[test]
fn unreachable_endpoint_cannot_pass_with_a_published_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    config(
        home,
        &format!(
            "[endpoints.local]\nbase_url='{url}'\ncatalog_file='catalog.json'\ndiscovery_timeout_secs=1"
        ),
    );
    fs::write(home.join("config/catalog.json"),format!(r#"{{"gateway_url":"{url}","gateway_status":"ready","updated_at":1,"models":[{{"id":"cached"}}]}}"#)).unwrap();
    // Keep the port reserved but never answer, to exercise the bounded timeout.
    let report = parse(&output(doctor(home).arg("--json"), 1));
    assert_eq!(report["endpoint"]["reachable"], false);
    assert_eq!(report["endpoint"]["discovery"], "connection_failed");
    assert_eq!(report["endpoint"]["authentication"], "unknown");
    drop(server);
}
