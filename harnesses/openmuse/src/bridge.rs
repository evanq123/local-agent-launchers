use harness_core::{
    Error, Result,
    auth::ResolvedAuth,
    config::{EndpointConfig, WireApi},
    discovery::ModelInfo,
    http_client::api_agent,
};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    sync::Arc,
    thread,
};
use tiny_http::{Header, Method, Request, Response, Server};

pub struct Bridge {
    pub url: String,
    pub token: String,
}
struct Routes {
    endpoint: EndpointConfig,
    agent: ureq::Agent,
    auth: ResolvedAuth,
    local_auth: String,
    models: Vec<ModelInfo>,
    exact_effort: Option<(String, u8)>,
    catalog: Value,
}

pub fn start(
    endpoint: EndpointConfig,
    auth: ResolvedAuth,
    models: Vec<ModelInfo>,
    selected: &str,
    exact_effort: Option<u8>,
) -> Result<Bridge> {
    let server = Arc::new(Server::http("127.0.0.1:0").map_err(|e| Error::msg(e.to_string()))?);
    let url = format!("http://{}/v1", server.server_addr());
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| Error::msg("Cannot generate local session token"))?;
    let token = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let mut rows: Vec<_> = models.iter().collect();
    rows.sort_by_key(|m| m.id != selected);
    // Muse ignores undated rows when resolving a default, even for exec --list-models.
    // The endpoint catalog has no release dates. Use a shared epoch sentinel strictly
    // inside this process-local view so no model gains a recency preference.
    let data: Vec<_> = rows
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "metadata": {"muse-code": {
                    "release_date": "1970-01-01",
                    "is_hidden": false,
                    "limit": {"context": m.context_window, "output": m.max_output_tokens}
                }}
            })
        })
        .collect();
    let catalog = json!({"object": "list", "data": data});
    let routes = Arc::new(Routes {
        agent: api_agent(endpoint.generation_timeout_secs)?,
        endpoint,
        auth,
        local_auth: format!("Bearer {token}"),
        models,
        exact_effort: exact_effort.map(|value| (selected.to_owned(), value)),
        catalog,
    });
    // Parallel subagents must be able to stream while a parent turn is in flight.
    for _ in 0..8 {
        let (server, routes) = (server.clone(), routes.clone());
        thread::Builder::new().spawn(move || {
            while let Ok(req) = server.recv() {
                let _ = routes.serve(req);
            }
        })?;
    }
    Ok(Bridge { url, token })
}

fn reply(req: Request, status: u16, body: Value) -> io::Result<()> {
    req.respond(
        Response::from_string(body.to_string())
            .with_status_code(status)
            .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
    )
}
fn reject(req: Request, status: u16, reason: &str) -> io::Result<()> {
    reply(
        req,
        status,
        json!({"error":{"message":reason,"type":"openmuse_error"}}),
    )
}

impl Routes {
    fn serve(&self, mut req: Request) -> io::Result<()> {
        let auth = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"));
        if !auth.is_some_and(|h| h.value.as_str() == self.local_auth) {
            return reject(req, 401, "Invalid OpenMuse session");
        }
        let path = req.url().split('?').next().unwrap_or("");
        match (req.method(), path) {
            (&Method::Get, "/muse-code/models" | "/v1/muse-code/models") => {
                return reply(req, 200, self.catalog.clone());
            }
            (&Method::Post, "/v1/responses") => {}
            _ => return reject(req, 404, "Unsupported OpenMuse request"),
        }
        const MAX: u64 = 32 * 1024 * 1024;
        let mut bytes = Vec::new();
        req.as_reader().take(MAX + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX {
            return reject(req, 413, "Input exceeds 32 MiB");
        }
        let Ok(mut body) = serde_json::from_slice::<Value>(&bytes) else {
            return reject(req, 400, "Invalid JSON");
        };
        let Some(model) = self
            .models
            .iter()
            .find(|m| Some(m.id.as_str()) == body["model"].as_str())
        else {
            return reject(req, 400, "Model is not in the selected endpoint catalog");
        };
        if body["stream"] != true {
            return reject(req, 400, "Expected a streaming Responses request");
        }
        // Muse's native effort selector only understands presets. Scope the override to the launch model.
        if let Some((id, value)) = &self.exact_effort
            && id == &model.id
        {
            if !body["reasoning"].is_null() && !body["reasoning"].is_object() {
                return reject(req, 400, "Expected a reasoning object");
            }
            body["reasoning"]["effort"] = json!(value);
        }
        let level = body["reasoning"]["effort"].as_str().map(str::to_owned);
        let transport = self.endpoint.compat.reasoning_transport;
        use harness_core::config::ReasoningTransport;
        if let Some(level) = level.as_deref() {
            let kwargs = model
                .reasoning
                .as_ref()
                .and_then(|r| r.options.get(level))
                .and_then(|o| o.chat_template_kwargs.as_ref());
            if transport == ReasoningTransport::None
                || transport == ReasoningTransport::ChatTemplateKwargs
                || transport == ReasoningTransport::Auto
                    && kwargs.is_some()
                    && self.endpoint.wire_api == WireApi::Chat
            {
                body.as_object_mut().unwrap().remove("reasoning");
                if transport != ReasoningTransport::None
                    && let Some(kwargs) = kwargs
                {
                    body["chat_template_kwargs"] = kwargs.clone()
                }
            }
        }
        if let Some(limit) = body["max_output_tokens"].as_u64() {
            body["max_output_tokens"] = json!(limit.min(model.max_output_tokens));
        }
        let Some(tools) = flatten(&body["tools"]) else {
            return reject(req, 400, "Unsupported or ambiguous tool definition");
        };
        body["tools"] = json!(tools);
        let chat = self.endpoint.wire_api == WireApi::Chat;
        let route = if chat {
            let Some(converted) = crate::chat::request(&body, self.endpoint.compat.developer_role)
            else {
                return reject(req, 400, "This input requires a Responses endpoint");
            };
            body = converted;
            "chat/completions"
        } else {
            "responses"
        };
        let url = format!("{}/{route}", self.endpoint.normalized_base_url());
        let mut post = self
            .agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream");
        for (name, value) in &self.endpoint.headers {
            post = post.set(name, value)
        }
        if let Some(key) = &self.auth.bearer_token {
            post = post.set("Authorization", &format!("Bearer {key}"))
        }
        let response = match post.send_bytes(&serde_json::to_vec(&body)?) {
            Ok(r) if r.status() == 200 && r.content_type() == "text/event-stream" => r,
            Err(ureq::Error::Status(code, _)) => {
                return reject(req, code, "Endpoint rejected model request");
            }
            _ => {
                return reject(
                    req,
                    502,
                    "Endpoint did not return a successful event stream",
                );
            }
        };
        // tiny_http's default chunk encoder buffers small deltas. Flush each read so MSP
        // and terminal clients see tokens before generation completes.
        let mut out = req.into_writer();
        write!(
            out,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nCache-Control: no-store\r\n\r\n"
        )?;
        let mut reader = response.into_reader();
        let mut send = |data: &[u8]| -> io::Result<()> {
            write!(out, "{:x}\r\n", data.len())?;
            out.write_all(data)?;
            out.write_all(b"\r\n")?;
            out.flush()
        };
        if chat {
            crate::chat::stream(reader, &model.id, &mut send)?;
        } else {
            let mut buf = [0u8; 16384];
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                send(&buf[..n])?;
            }
        }
        out.write_all(b"0\r\n\r\n")?;
        out.flush()
    }
}

fn flatten(tools: &Value) -> Option<Vec<Value>> {
    let mut result = vec![];
    let mut names = std::collections::HashSet::new();
    for group in tools.as_array().into_iter().flatten() {
        let items = if group["type"] == "namespace" {
            group["tools"].as_array()?.as_slice()
        } else {
            std::slice::from_ref(group)
        };
        for item in items {
            if item["type"] != "function" || !names.insert(item["name"].as_str()?) {
                return None;
            }
            result.push(item.clone());
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::config::ModelDefaults;

    #[test]
    fn exact_override_is_numeric_and_isolated_on_both_api_routes() {
        for (wire_api, level) in [(WireApi::Responses, 37), (WireApi::Chat, 0)] {
            let upstream = Server::http("127.0.0.1:0").unwrap();
            let endpoint = EndpointConfig {
                base_url: format!("http://{}/v1", upstream.server_addr()),
                wire_api,
                ..Default::default()
            };
            let models = ["chosen", "other"]
                .map(|id| ModelInfo::synthetic(id, &ModelDefaults::default(), &[]))
                .to_vec();
            let auth = ResolvedAuth { bearer_token: None };
            let bridge = start(endpoint, auth, models, "chosen", Some(level)).unwrap();
            let client = api_agent(5).unwrap();
            let capture = thread::spawn(move || {
                for (model, expected) in [("chosen", json!(level)), ("other", json!("low"))] {
                    let mut req = upstream
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap()
                        .unwrap();
                    let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
                    let (route, effort) = match wire_api {
                        WireApi::Responses => ("/v1/responses", &body["reasoning"]["effort"]),
                        WireApi::Chat => ("/v1/chat/completions", &body["reasoning_effort"]),
                    };
                    assert_eq!(req.url(), route);
                    assert_eq!(body["model"], model);
                    assert_eq!(effort, &expected);
                    req.respond(Response::empty(400)).unwrap();
                }
            });
            for id in ["chosen", "other"] {
                let response = client
                    .post(&format!("{}/responses", bridge.url))
                    .set("Authorization", &format!("Bearer {}", bridge.token))
                    .send_json(json!({"model":id, "stream":true, "input":[], "tools":[],
                                      "reasoning":{"effort":"low"}}))
                    .unwrap_err()
                    .into_response()
                    .unwrap();
                assert_eq!(response.status(), 400);
            }
            capture.join().unwrap();
        }
    }

    #[test]
    fn authenticates_locally_and_restricts_forwarding_to_catalog() {
        let upstream = Server::http("127.0.0.1:0").unwrap();
        let endpoint = EndpointConfig {
            base_url: format!("http://{}/custom/v1", upstream.server_addr()),
            ..Default::default()
        };
        let auth = ResolvedAuth {
            bearer_token: Some("endpoint-only".into()),
        };
        let id = "host/model-one";
        let model = ModelInfo::synthetic(id, &ModelDefaults::default(), &[]);
        let b = start(endpoint, auth, vec![model], id, None).unwrap();
        let client = api_agent(5).unwrap();
        let url = format!("{}/responses", b.url);
        assert_eq!(
            client
                .post(&url)
                .send_string("{}")
                .unwrap_err()
                .into_response()
                .unwrap()
                .status(),
            401
        );
        let credential = format!("Bearer {}", b.token);
        let listing: Value = client
            .get(&format!(
                "{}/muse-code/models",
                b.url.trim_end_matches("/v1")
            ))
            .set("Authorization", &credential)
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        let rows = listing["data"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], id);
        assert_eq!(
            rows[0]["metadata"]["muse-code"]["release_date"],
            "1970-01-01"
        );
        let send = |model: &str| {
            let body = json!({
                "model": model, "stream": true, "input": [],
                "tools": [{"type":"namespace","name":"muse","tools":[{"type":"function","name":"example"}]}]
            });
            client
                .post(&url)
                .set("Authorization", &credential)
                .send_string(&body.to_string())
                .unwrap_or_else(|e| e.into_response().unwrap())
        };
        assert_eq!(send("unlisted").status(), 400);
        let server = thread::spawn(move || {
            let mut r = upstream
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(r.url(), "/custom/v1/responses");
            assert!(
                r.headers().iter().any(|h| h.field.equiv("Authorization")
                    && h.value.as_str() == "Bearer endpoint-only")
            );
            let body: Value = serde_json::from_reader(r.as_reader()).unwrap();
            assert_eq!(body["model"], id);
            assert_eq!(body["tools"][0]["name"], "example");
            r.respond(
                Response::from_string("data: [DONE]\n\n")
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
            )
            .unwrap();
        });
        assert_eq!(send(id).into_string().unwrap(), "data: [DONE]\n\n");
        server.join().unwrap();
    }
}
