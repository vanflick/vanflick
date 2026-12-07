//! MCP adapter: a Model Context Protocol server on stdio that an agent host starts while an agent is connected. Each
//! tool is one control-socket method, generated from `rpc::schema()`, so the CLI, MCP and the app never drift.
use crate::{Global, brand, ensure_app, rpc};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::time::Duration;

const LATEST: &str = "2025-06-18";

fn tools() -> Value {
    let schema = rpc::schema();
    let methods = schema["methods"].as_array().cloned().unwrap_or_default();
    Value::Array(
        methods
            .into_iter()
            .filter(|m| m["name"] != "schema")
            .map(|m| json!({"name": m["name"], "description": m["summary"], "inputSchema": m["params"]}))
            .collect(),
    )
}

fn call_tool(g: &Global, name: &str, args: Value) -> Value {
    let known = rpc::schema()["methods"]
        .as_array()
        .is_some_and(|ms| ms.iter().any(|m| m["name"] == name));
    if !known {
        return json!({"isError": true, "content": [{"type": "text", "text": format!("unknown tool {name}")}]});
    }
    if matches!(name, "play" | "search" | "feed" | "history" | "watch_later")
        && let Err(e) = ensure_app(g)
    {
        return json!({"isError": true, "content": [{"type": "text", "text": e}]});
    }
    let timeout = Duration::from_secs(if matches!(name, "search" | "feed" | "history" | "watch_later") {
        120
    } else {
        30
    });
    match rpc::call(&g.socket, name, args, timeout) {
        Ok(v) => json!({"content": [{"type": "text", "text": v.to_string()}], "structuredContent": v}),
        Err(e) => {
            let msg = e.unwrap_or_else(|| "the app is not running; call play first".into());
            json!({"isError": true, "content": [{"type": "text", "text": msg}]})
        }
    }
}

pub fn run(g: &Global) -> ExitCode {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            let _ = writeln!(stdout, "{}", rpc::err(&Value::Null, -32700, "parse error"));
            continue;
        };
        let Some(id) = req.get("id").cloned() else { continue }; // notifications get no answer
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
        let resp = match req.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => {
                let v = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(LATEST);
                rpc::ok(
                    &id,
                    json!({
                        "protocolVersion": v,
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": brand::COMMAND, "title": brand::DISPLAY_NAME, "version": env!("CARGO_PKG_VERSION")},
                        "instructions": format!("Controls the {} video player. play starts the app when needed; status reports position, stream and memory.", brand::DISPLAY_NAME)
                    }),
                )
            }
            "ping" => rpc::ok(&id, json!({})),
            "tools/list" => rpc::ok(&id, json!({"tools": tools()})),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                rpc::ok(&id, call_tool(g, name, args))
            }
            m => rpc::err(&id, -32601, format!("unknown method {m}")),
        };
        if writeln!(stdout, "{resp}").is_err() {
            break;
        }
        let _ = stdout.flush();
    }
    ExitCode::SUCCESS
}
