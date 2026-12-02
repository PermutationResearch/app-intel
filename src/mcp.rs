use std::io::{Read, Write};

use serde_json::{json, Value};

use crate::error::{Error, Result};
use crate::intel::Intel;
use crate::types::{ChartKind, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framing {
    Newline,
    ContentLength,
}

pub struct Incoming {
    pub framing: Framing,
    pub body: String,
}

pub async fn handle_body(intel: &Intel, body: &str) -> Result<Option<Value>> {
    let value: Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => return Ok(Some(rpc_error(Value::Null, -32700, "parse error"))),
    };
    if value.is_array() {
        return Ok(Some(rpc_error(
            Value::Null,
            -32600,
            "batches are not supported",
        )));
    }
    let id = value.get("id").cloned();
    let method = value.get("method").and_then(Value::as_str).unwrap_or("");
    if id.is_none() {
        return Ok(None);
    }
    let id = id.unwrap_or(Value::Null);
    let result = match method {
        "initialize" => {
            let protocol = value
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            json!({
                "protocolVersion": protocol,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "app-intel", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Observed store fields and modeled download or revenue bands are separate. app-intel never reports ad spend."
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tool_defs() }),
        "resources/list" => json!({ "resources": [] }),
        "prompts/list" => json!({ "prompts": [] }),
        "tools/call" => {
            let name = value
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let args = value
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            return Ok(Some(match call_tool(intel, name, &args).await {
                Ok(payload) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": tool_content(false, &serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
                }),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": tool_content(true, &err.to_string())
                }),
            }));
        }
        _ => return Ok(Some(rpc_error(id, -32601, "method not found"))),
    };
    Ok(Some(
        json!({ "jsonrpc": "2.0", "id": id, "result": result }),
    ))
}

pub fn blocking_loop(rt: &tokio::runtime::Runtime, intel: Intel) -> Result<()> {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = input.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        while let Some(message) = pop_message(&mut buf) {
            if let Some(response) = rt.block_on(handle_body(&intel, &message.body))? {
                write_frame(message.framing, &response)?;
            }
        }
    }
    Ok(())
}

pub fn pop_message(buf: &mut Vec<u8>) -> Option<Incoming> {
    loop {
        let skip = buf
            .iter()
            .take_while(|byte| byte.is_ascii_whitespace())
            .count();
        if skip > 0 {
            buf.drain(..skip);
        }
        if buf.is_empty() {
            return None;
        }
        if buf[0] == b'{' {
            let nl = buf.iter().position(|b| *b == b'\n')?;
            let line: Vec<u8> = buf.drain(..=nl).collect();
            let text = String::from_utf8_lossy(&line).trim().to_string();
            if text.is_empty() {
                continue;
            }
            return Some(Incoming {
                framing: Framing::Newline,
                body: text,
            });
        }
        let sep = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| (i, 4))
            .or_else(|| buf.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)));
        let (end, sep_len) = sep?;
        let header = String::from_utf8_lossy(&buf[..end]).to_string();
        let mut len = None;
        for line in header.split('\n') {
            if let Some((name, value)) = line.trim().split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    len = value.trim().parse::<usize>().ok();
                }
            }
        }
        let Some(len) = len else {
            buf.drain(..end + sep_len);
            continue;
        };
        if len > 1_000_000 {
            buf.drain(..end + sep_len);
            continue;
        }
        let start = end + sep_len;
        if buf.len() < start + len {
            return None;
        }
        let body = String::from_utf8_lossy(&buf[start..start + len]).to_string();
        buf.drain(..start + len);
        return Some(Incoming {
            framing: Framing::ContentLength,
            body,
        });
    }
}

fn write_frame(framing: Framing, response: &Value) -> Result<()> {
    let body = serde_json::to_string(response)?;
    let mut out = std::io::stdout().lock();
    match framing {
        Framing::Newline => writeln!(out, "{body}")?,
        Framing::ContentLength => {
            write!(out, "Content-Length: {}\r\n\r\n{body}", body.len())?;
        }
    }
    out.flush()?;
    Ok(())
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

fn tool_content(is_error: bool, text: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error
    })
}

fn tool_defs() -> Value {
    json!([
        tool("search_apps", "Search the App Store or Google Play.", &[
            ("query", "string", true), ("store", "string", true), ("country", "string", false), ("limit", "integer", false)
        ]),
        tool("get_app", "Fetch one app's observed public metadata.", &[
            ("store", "string", true), ("country", "string", false), ("app_id", "string", true)
        ]),
        tool("get_charts", "Fetch a top chart. kind is top-free, top-paid, or top-grossing.", &[
            ("store", "string", true), ("country", "string", false), ("kind", "string", false), ("genre", "string", false), ("limit", "integer", false)
        ]),
        tool("get_reviews", "Fetch a short page of public reviews.", &[
            ("store", "string", true), ("country", "string", false), ("app_id", "string", true), ("limit", "integer", false)
        ]),
        tool("estimate_app", "Return observed inputs and modeled download/revenue bands. Bands are not measurements.", &[
            ("store", "string", true), ("country", "string", false), ("app_id", "string", true)
        ]),
        tool("list_tracked", "List tracked apps with snapshot deltas.", &[]),
        tool("track_app", "Add an app to the local watchlist.", &[
            ("store", "string", true), ("country", "string", false), ("app_id", "string", true), ("label", "string", false)
        ]),
        tool("check_keyword_ranks", "Check saved keyword ranks. Pass keyword_id, or store/country/term/app_id to save and check one. iOS rank is an iTunes Search proxy.", &[
            ("keyword_id", "integer", false),
            ("store", "string", false),
            ("country", "string", false),
            ("term", "string", false),
            ("app_id", "string", false)
        ]),
        tool("get_ad_proxies", "Meta Ad Library counts when a token is set, plus public lookup URLs. No spend.", &[
            ("query", "string", true), ("country", "string", false)
        ])
    ])
}

fn tool(name: &str, description: &str, fields: &[(&str, &str, bool)]) -> Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for (key, kind, req) in fields {
        properties.insert((*key).to_string(), json!({ "type": kind }));
        if *req {
            required.push(Value::String((*key).to_string()));
        }
    }
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required
        }
    })
}

async fn call_tool(intel: &Intel, name: &str, args: &Value) -> Result<Value> {
    match name {
        "search_apps" => {
            let rows = intel
                .search(
                    Store::parse(need(args, "store")?)?,
                    arg_str(args, "country").unwrap_or("us"),
                    need(args, "query")?,
                    arg_u32(args, "limit", 25)?,
                )
                .await?;
            Ok(json!(rows))
        }
        "get_app" => Ok(json!(
            intel
                .app(store_arg(args)?, country_arg(args), need(args, "app_id")?)
                .await?
        )),
        "get_charts" => Ok(json!(
            intel
                .charts(
                    store_arg(args)?,
                    country_arg(args),
                    ChartKind::parse(arg_str(args, "kind").unwrap_or("top-free"))?,
                    arg_str(args, "genre"),
                    arg_u32(args, "limit", 50)?,
                )
                .await?
        )),
        "get_reviews" => Ok(json!(
            intel
                .reviews(
                    store_arg(args)?,
                    country_arg(args),
                    need(args, "app_id")?,
                    arg_u32(args, "limit", 20)?,
                )
                .await?
        )),
        "estimate_app" => Ok(json!(
            intel
                .estimate(store_arg(args)?, country_arg(args), need(args, "app_id")?)
                .await?
        )),
        "list_tracked" => Ok(json!(intel.watchlist()?)),
        "track_app" => Ok(intel
            .track_add(
                store_arg(args)?,
                country_arg(args),
                need(args, "app_id")?,
                arg_str(args, "label").map(str::to_string),
            )
            .await?),
        "check_keyword_ranks" => {
            if let Some(id) = args.get("keyword_id").and_then(Value::as_i64) {
                return Ok(json!(intel.keyword_check(Some(id)).await?));
            }
            if arg_str(args, "term").is_some() && arg_str(args, "app_id").is_some() {
                let keyword = intel
                    .keyword_add(
                        store_arg(args)?,
                        country_arg(args),
                        need(args, "term")?,
                        need(args, "app_id")?,
                    )
                    .await?;
                return Ok(json!(intel.keyword_check(Some(keyword.id)).await?));
            }
            Ok(json!(intel.keyword_check(None).await?))
        }
        "get_ad_proxies" => Ok(json!(
            intel.ads(need(args, "query")?, country_arg(args)).await?
        )),
        _ => Err(Error::Invalid(format!("unknown tool {name}"))),
    }
}

fn store_arg(args: &Value) -> Result<Store> {
    Store::parse(need(args, "store")?)
}

fn country_arg(args: &Value) -> &str {
    arg_str(args, "country").unwrap_or("us")
}

fn need<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Invalid(format!("missing {key}")))
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn arg_u32(args: &Value, key: &str, default: u32) -> Result<u32> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| Error::Invalid(format!("{key} must be an integer"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpClient;

    fn intel() -> Intel {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "app-intel-mcp-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        Intel::open(&path, HttpClient::mock(vec![], 1)).unwrap()
    }

    #[test]
    fn pop_reads_newline_and_content_length() {
        let mut buf = b"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_vec();
        let msg = pop_message(&mut buf).unwrap();
        assert_eq!(msg.framing, Framing::Newline);
        assert!(msg.body.contains("ping"));
        assert!(buf.is_empty());
        let body = b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}";
        let mut framed = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        framed.extend_from_slice(body);
        let msg = pop_message(&mut framed).unwrap();
        assert_eq!(msg.framing, Framing::ContentLength);
        assert!(msg.body.contains("\"id\":2"));
    }

    #[tokio::test]
    async fn protocol_and_offline_tools() {
        let intel = intel();
        let init = handle_body(
            &intel,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "app-intel");
        let note = handle_body(
            &intel,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        )
        .await
        .unwrap();
        assert!(note.is_none());
        let tools = handle_body(&intel, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .unwrap()
            .unwrap();
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for name in [
            "search_apps",
            "get_app",
            "get_charts",
            "get_reviews",
            "estimate_app",
            "list_tracked",
            "track_app",
            "check_keyword_ranks",
            "get_ad_proxies",
        ] {
            assert!(names.contains(&name), "missing {name}");
        }
        let tracked = handle_body(
            &intel,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"track_app","arguments":{"store":"ios","country":"us","app_id":"42","label":"Notes"}}}"#,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(tracked["result"]["isError"], false);
        let listed = handle_body(
            &intel,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_tracked","arguments":{}}}"#,
        )
        .await
        .unwrap()
        .unwrap();
        let text = listed["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("\"app_id\": \"42\"") || text.contains("\"app_id\":\"42\""));
        let ads = handle_body(
            &intel,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_ad_proxies","arguments":{"query":"acme","country":"us"}}}"#,
        )
        .await
        .unwrap()
        .unwrap();
        let text = ads["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("token_missing"));
        assert!(text.contains("not estimated"));
        assert!(!text.to_ascii_lowercase().contains("\"spend\""));
        let missing = handle_body(&intel, r#"{"jsonrpc":"2.0","id":6,"method":"nope"}"#)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(missing["error"]["code"], -32601);
    }
}
