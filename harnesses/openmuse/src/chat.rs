//! Translate the streaming Responses subset emitted by Muse for Chat Completions servers.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read},
};

fn content(value: &Value) -> Option<Value> {
    if value.is_string() {
        return Some(value.clone());
    }
    let mut parts = vec![];
    for item in value.as_array()? {
        parts.push(match item["type"].as_str()? {
            "input_text" | "output_text" | "text" => json!({"type":"text","text":item["text"]}),
            "input_image" => json!({"type":"image_url","image_url":{"url":item["image_url"]}}),
            _ => return None,
        });
    }
    Some(Value::Array(parts))
}

pub fn request(body: &Value, developer: bool) -> Option<Value> {
    let mut messages = Vec::new();
    if let Some(text) = body["instructions"].as_str().filter(|s| !s.is_empty()) {
        messages.push(json!({"role":"system","content":text}));
    }
    for item in body["input"].as_array()? {
        match item["type"].as_str().unwrap_or("message") {
            "message" => {
                let mut role = item["role"].as_str()?;
                if role == "developer" && !developer {
                    role = "system";
                }
                messages.push(json!({"role": role, "content": content(&item["content"])?}));
            }
            "function_call" => {
                let call = json!({
                    "id": item["call_id"], "type": "function",
                    "function": {"name": item["name"], "arguments": item["arguments"]}
                });
                let previous = messages.last_mut().and_then(|m| m.get_mut("tool_calls"));
                if let Some(calls) = previous.and_then(Value::as_array_mut) {
                    calls.push(call);
                } else {
                    messages.push(json!({"role": "assistant", "content": null, "tool_calls": [call]}));
                }
            }
            "function_call_output" => messages.push(json!({
                "role": "tool", "tool_call_id": item["call_id"], "content": content(&item["output"])?
            })),
            "reasoning" => continue,
            _ => return None,
        }
    }
    let mut req = json!({
        "model": body["model"], "messages": messages, "stream": true,
        "stream_options": {"include_usage": true}
    });
    if let Some(kw) = body.get("chat_template_kwargs") {
        req["chat_template_kwargs"] = kw.clone()
    }
    if let Some(n) = body.get("max_output_tokens") {
        req["max_tokens"] = n.clone()
    }
    if let Some(effort) = body["reasoning"].get("effort") {
        req["reasoning_effort"] = effort.clone()
    }
    let tools = body["tools"].as_array()?;
    if !tools.is_empty() {
        req["tools"] = Value::Array(tools.iter().map(|t| {
            json!({"type": "function", "function": {
                "name": t["name"], "description": t["description"], "parameters": t["parameters"]
            }})
        }).collect());
    }
    Some(req)
}

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    args: String,
}

pub fn stream(
    reader: impl Read,
    model: &str,
    send: &mut impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid endpoint event stream");
    let mut seq = 0u64;
    let mut started = false;
    let mut emit = |mut v: Value| {
        seq += 1;
        v["sequence_number"] = json!(seq);
        send(format!("data: {v}\n\n").as_bytes())
    };
    let mut response = json!({"id":format!("resp_{:032x}",getrandom::u64().map_err(|_|invalid())?),"object":"response","model":model,"status":"in_progress","output":[]});
    let mut calls = BTreeMap::<u64, Call>::new();
    let mut has_text = false;
    let mut finished = false;
    let mut reader = BufReader::new(reader);
    loop {
        let mut line = String::new();
        let len = reader.by_ref().take(8 * 1024 * 1024).read_line(&mut line)?;
        if len == 0 {
            break;
        }
        if len >= 8 * 1024 * 1024 {
            return Err(invalid());
        }
        let Some(raw) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if raw == "[DONE]" {
            break;
        }
        let v: Value = serde_json::from_str(raw)?;
        if v.get("error").is_some() {
            return Err(invalid());
        }
        if !started {
            started = true;
            emit(json!({"type":"response.created","response":response}))?;
        }
        if let Some(usage) = v.get("usage").filter(|u| u.is_object()) {
            response["usage"] = json!({"input_tokens":usage["prompt_tokens"],"output_tokens":usage["completion_tokens"],"total_tokens":usage["total_tokens"]});
        }
        let choice = &v["choices"][0];
        if let Some(reason) = choice["finish_reason"].as_str() {
            if !matches!(reason, "stop" | "tool_calls") {
                return Err(invalid());
            }
            finished = true
        }
        let delta = &choice["delta"];
        if let Some(chunk) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            emit(
                json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"msg_0","delta":chunk}),
            )?;
            has_text = true;
        }
        for part in delta["tool_calls"].as_array().into_iter().flatten() {
            let call = calls
                .entry(part["index"].as_u64().ok_or_else(invalid)?)
                .or_default();
            let f = &part["function"];
            for (field, value) in [
                (&mut call.id, &part["id"]),
                (&mut call.name, &f["name"]),
                (&mut call.args, &f["arguments"]),
            ] {
                if let Some(s) = value.as_str() {
                    field.push_str(s)
                }
            }
        }
    }
    if !finished || !has_text && calls.is_empty() {
        return Err(invalid());
    }
    // Validate the entire batch before signaling that any tool is ready to execute.
    for call in calls.values() {
        if call.id.is_empty()
            || call.name.is_empty()
            || !serde_json::from_str::<Value>(&call.args).is_ok_and(|args| args.is_object())
        {
            return Err(invalid());
        }
    }
    for (i, call) in calls.values().enumerate() {
        emit(json!({
            "type": "response.function_call_arguments.done",
            "output_index": i + usize::from(has_text), "item_id": format!("fc_{}", call.id),
            "call_id": call.id, "name": call.name, "arguments": call.args
        }))?;
    }
    response["status"] = json!("completed");
    emit(json!({"type":"response.completed","response":response}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_partial_parallel_calls_before_emitting_any_call() {
        let data = json!({"choices": [{"finish_reason": "tool_calls", "delta": {"tool_calls": [
            {"index": 0, "id": "a", "function": {"name": "read", "arguments": "{}"}},
            {"index": 1, "id": "b", "function": {"name": "write", "arguments": "{"}}
        ]}}]});
        let mut output = Vec::new();
        let result = stream(
            format!("data: {data}\n\n").as_bytes(),
            "model",
            &mut |chunk| {
                output.extend_from_slice(chunk);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(
            !String::from_utf8(output)
                .unwrap()
                .contains("function_call_arguments.done")
        );
    }

    #[test]
    fn reassembles_fragmented_tool_calls_and_preserves_ids_on_replay() {
        let mut bytes = vec![];
        for delta in [
            json!({"tool_calls":[{"index":0,"id":"a","function":{"name":"read","arguments":"{"}}]}),
            json!({"tool_calls":[{"index":0,"function":{"arguments":"}"}}]}),
        ] {
            bytes.extend(format!("data: {}\n\n", json!({"choices":[{"delta":delta}]})).as_bytes());
        }
        let mut events = vec![];
        let mut collect = |data: &[u8]| {
            events.push(serde_json::from_slice::<Value>(&data[6..]).unwrap());
            Ok(())
        };
        assert!(stream(&bytes[..], "model", &mut collect).is_err());
        bytes.extend(
            b"data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        );
        stream(&bytes[..], "model", &mut collect).unwrap();
        let call = events
            .iter()
            .find(|e| e["type"] == "response.function_call_arguments.done")
            .unwrap();
        assert_eq!(call["arguments"], "{}");
        let body=request(&json!({"model":"model","input":[
            {"type":"function_call","call_id":call["call_id"],"name":call["name"],"arguments":call["arguments"]},
            {"type":"function_call_output","call_id":"a","output":"ok"}
        ],"tools":[]}),false).unwrap();
        assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "a");
        assert_eq!(body["messages"][1]["tool_call_id"], "a");
    }
}
