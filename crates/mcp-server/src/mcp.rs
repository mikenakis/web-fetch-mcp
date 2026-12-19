// MCP over Streamable HTTP: stateless, JSON replies only (no SSE), which works in Claude voice mode on
// Android. Pure: the tool runner is passed in, so tests run on the host.
// From GoldenGuts/voice-bridge-claude-code-oss (MIT), bridge/worker/mcp.ts, adapted.

use futures_util::future::join_all;
use serde_json::{Map, Value, json};
use web_fetch_shared::{
    MULTITOOL, MultitoolCall, SERVER_NAME, SERVER_TITLE, ToolCall, ToolResult, check_multitool, listing, server_instructions,
    tool_definitions,
};

pub const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// [Claude] Returns `value` as text the way `String(value ?? '')` gives it in JavaScript.
fn text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// [Claude] Returns whether a JSON value is truthy, as JavaScript decides it.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// [Claude] Returns the reply to one JSON-RPC message, or nothing for a notification, a response or junk.
/// [Claude] `run_tool` runs a call on the browser machine, with arguments already checked; wrong arguments, and
/// [Claude] `list_actions`, are answered here, so that they are answered even while the browser machine is offline.
pub async fn handle_rpc<R>(public_url: &str, m: &Value, run_tool: &R) -> Option<Value>
where
    R: AsyncFn(ToolCall) -> ToolResult,
{
    // [Claude] Answer nothing to a response or junk.
    let message = m.as_object()?;
    let method = message.get("method");
    if !truthy(method) {
        return None;
    }
    let id = message.get("id");
    let is_notification = matches!(id, None | Some(Value::Null));
    // [Claude] Leave out the id of a reply when the message had none, as JSON.stringify leaves out `undefined`.
    let ok = |result: Value| {
        let mut reply = Map::new();
        reply.insert("jsonrpc".into(), json!("2.0"));
        if let Some(id) = id {
            reply.insert("id".into(), id.clone());
        }
        reply.insert("result".into(), result);
        Some(Value::Object(reply))
    };
    let fail = |code: i64, text: String| {
        Some(json!({ "jsonrpc": "2.0", "id": id.cloned().unwrap_or(Value::Null), "error": { "code": code, "message": text } }))
    };
    let params = message.get("params");
    let param = |key: &str| params.and_then(|p| p.get(key));

    match method.and_then(Value::as_str) {
        Some("initialize") => {
            let asked = text(param("protocolVersion"));
            let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).unwrap_or(&PROTOCOL_VERSIONS[0]);
            ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": SERVER_NAME, "title": SERVER_TITLE, "version": "0.1.0", "icons": icons(public_url) },
                "instructions": server_instructions(),
            }))
        }
        Some("ping") => {
            if is_notification {
                None
            } else {
                ok(json!({}))
            }
        }
        Some("tools/list") => ok(json!({ "tools": tool_definitions() })),
        Some("tools/call") => {
            let name = text(param("name"));
            if name != MULTITOOL {
                return fail(-32602, format!("Unknown tool: {name}"));
            }
            let result = match check_multitool(param("arguments")) {
                Ok(MultitoolCall::ListActions) => ToolResult::ok(listing()),
                Ok(MultitoolCall::Run(call)) => run_tool(call).await,
                Err(error) => ToolResult::error(error),
            };
            let mut reply = json!({ "content": [{ "type": "text", "text": result.text }] });
            if result.is_error {
                reply["isError"] = json!(true);
            }
            ok(reply)
        }
        _ => {
            if is_notification {
                None
            } else {
                fail(-32601, format!("Method not found: {}", text(method)))
            }
        }
    }
}

/// [Claude] Represents an HTTP response of the MCP endpoint, before it becomes a Response of the Worker.
#[derive(Debug, PartialEq)]
pub struct HttpReply {
    pub status: u16,
    /// [Claude] The headers of the response, in order.
    pub headers: Vec<(&'static str, &'static str)>,
    /// [Claude] The body of the response; nothing for a response without a body.
    pub body: Option<String>,
}

impl HttpReply {
    pub fn json(body: &Value, status: u16) -> HttpReply {
        HttpReply { status, headers: vec![("Content-Type", "application/json")], body: Some(body.to_string()) }
    }
}

/// [Claude] Returns the icons of the server, which the Worker serves under `public_url`, the address that clients reach
/// [Claude] it at.
fn icons(public_url: &str) -> Value {
    json!([
        { "src": format!("{public_url}/favicon.svg"), "mimeType": "image/svg+xml", "sizes": ["any"] },
        { "src": format!("{public_url}/favicon.ico"), "mimeType": "image/x-icon", "sizes": ["16x16", "32x32", "48x48"] },
    ])
}

/// One HTTP request to the MCP endpoint, after the access check.
/// [Claude] `body` is the text of the request body, which only a POST reads.
pub async fn handle_mcp_http<R>(public_url: &str, method: &str, body: &str, run_tool: &R) -> HttpReply
where
    R: AsyncFn(ToolCall) -> ToolResult,
{
    if method != "POST" {
        return HttpReply {
            status: 405,
            headers: vec![("Content-Type", "text/plain;charset=UTF-8"), ("Allow", "POST")],
            body: Some("web-fetch-mcp MCP server: send JSON-RPC with POST.".into()),
        };
    }
    let Ok(body) = serde_json::from_str::<Value>(body) else {
        return HttpReply::json(&json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } }), 400);
    };
    let messages = match &body {
        Value::Array(messages) => messages.iter().collect(),
        single => vec![single],
    };
    let replies: Vec<Value> = join_all(messages.into_iter().map(|m| handle_rpc(public_url, m, run_tool))).await.into_iter().flatten().collect();
    match (replies.is_empty(), body.is_array()) {
        (true, _) => HttpReply { status: 202, headers: vec![], body: None },
        (false, true) => HttpReply::json(&Value::Array(replies), 200),
        (false, false) => HttpReply::json(&replies[0], 200),
    }
}

/// Constant-time string compare, so the token check does not leak timing.
pub fn same_secret(a: &str, b: &str) -> bool {
    let (a, b): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return false;
    }
    a.iter().zip(&b).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_executor::block_on;

    async fn ran(call: ToolCall) -> ToolResult {
        ToolResult::ok(serde_json::to_string(&call).unwrap())
    }

    #[test]
    fn mcp_initialize_tools_list_tools_call_notifications_unknown_tool() {
        let rpc = |m: Value| block_on(handle_rpc("https://mcp.example.com", &m, &ran));
        let init = rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["result"]["serverInfo"]["name"], "web-fetch-mcp");
        assert_eq!(init["result"]["serverInfo"]["icons"][1]["src"], "https://mcp.example.com/favicon.ico");
        assert!(init["result"]["instructions"].as_str().unwrap().contains("list_actions"));
        let old = rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "1999"}})).unwrap();
        assert_eq!(old["result"]["protocolVersion"], "2025-11-25");
        let list = rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["multitool"]);
        let call = |action: &str, parameters: Value| {
            let args = json!({"action": action, "parameters": parameters});
            rpc(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "multitool", "arguments": args}})).unwrap()["result"].clone()
        };
        assert!(call("list_actions", Value::Null)["content"][0]["text"].as_str().unwrap().contains("## click_page (action of multitool)"));
        assert_eq!(
            call("fetch_page", json!({"tab": "t7", "start_index": 7}))["content"],
            json!([{"type": "text", "text": r#"{"tool":"fetch_page","tab":"t7","start_index":7,"raw":false}"#}])
        );
        assert_eq!(
            call("click_page", json!({"tab": "t7", "element": 12}))["content"],
            json!([{"type": "text", "text": r#"{"tool":"click_page","tab":"t7","element":12,"raw":false}"#}])
        );
        assert_eq!(call("rm_rf", json!({}))["isError"], true);
        let refused = call("fetch_page", json!({"start_index": 7}));
        assert_eq!(refused["isError"], true);
        assert!(refused["content"][0]["text"].as_str().unwrap().contains("Give \"url\", or \"tab\" for an open tab."));
        assert_eq!(rpc(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})), None);
        let bad = rpc(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "rm_rf"}})).unwrap();
        assert_eq!(bad["error"]["code"], -32602);
        let unknown = rpc(json!({"jsonrpc": "2.0", "id": 6, "method": "resources/list"})).unwrap();
        assert_eq!(unknown, json!({"jsonrpc": "2.0", "id": 6, "error": {"code": -32601, "message": "Method not found: resources/list"}}));
        let http = |method: &str, body: &str| block_on(handle_mcp_http("https://mcp.example.com", method, body, &ran));
        assert_eq!(http("POST", r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).status, 202);
        assert_eq!(http("POST", "{").status, 400);
        assert_eq!(http("GET", "").status, 405);
        let batch = http("POST", r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"ping"}]"#);
        assert_eq!(batch.body.as_deref(), Some(r#"[{"jsonrpc":"2.0","id":1,"result":{}}]"#));
        assert!(same_secret("abc", "abc") && !same_secret("abc", "abd") && !same_secret("", ""));
    }
}
