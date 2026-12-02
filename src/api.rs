use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::error::{status_code, Error, Result};
use crate::intel::Intel;
use crate::types::{ChartKind, Store};
use crate::util::{path_decode, query_pairs};
use crate::whop;

const DASHBOARD: &str = include_str!("dashboard.html");

pub async fn serve(intel: Intel, addr: SocketAddr) -> Result<()> {
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    println!("listening http://{bound}");
    let _ = std::io::stdout().flush();
    serve_listener(intel, listener).await
}

pub async fn serve_listener(intel: Intel, listener: TcpListener) -> Result<()> {
    let state = Arc::new(intel);
    loop {
        let (sock, _) = listener.accept().await?;
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            if let Err(err) = handle_conn(sock, state).await {
                eprintln!("http: {err}");
            }
        });
    }
}

async fn handle_conn(mut sock: TcpStream, intel: Arc<Intel>) -> Result<()> {
    let Some(request) = read_request(&mut sock).await? else {
        return Ok(());
    };
    let response = match dispatch(&intel, &request).await {
        Ok(response) => response,
        Err(err) => Response {
            status: status_code(&err),
            content_type: "application/json; charset=utf-8",
            body: json!({ "error": err.to_string() }).to_string().into_bytes(),
        },
    };
    write_response(&mut sock, response).await
}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    body: String,
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

async fn dispatch(intel: &Intel, req: &Request) -> Result<Response> {
    let parts: Vec<&str> = req.path.split('/').filter(|s| !s.is_empty()).collect();
    let method = req.method.as_str();
    if method == "GET" && (req.path == "/" || req.path == "/index.html") {
        return Ok(html(DASHBOARD.as_bytes().to_vec()));
    }
    if method == "GET" && req.path == "/favicon.ico" {
        return Ok(Response {
            status: 204,
            content_type: "text/plain",
            body: Vec::new(),
        });
    }
    if method == "GET" && req.path == "/api/health" {
        return Ok(json_ok(json!({
            "ok": true,
            "name": "app-intel",
            "version": env!("CARGO_PKG_VERSION")
        })));
    }
    match (method, parts.as_slice()) {
        ("GET", ["api", "charts"]) => {
            let rows = intel
                .charts(
                    q_store(req)?,
                    q_country(req),
                    ChartKind::parse(
                        req.query
                            .get("kind")
                            .map(String::as_str)
                            .unwrap_or("top-free"),
                    )?,
                    req.query.get("genre").map(String::as_str),
                    q_limit(req, 50)?,
                )
                .await?;
            Ok(json_ok(rows))
        }
        ("GET", ["api", "explore"]) => Ok(json_ok(
            intel
                .explore(
                    q_store(req)?,
                    q_country(req),
                    req.query.get("genre").map(String::as_str),
                    q_limit(req, 100)?,
                )
                .await?,
        )),
        ("GET", ["api", "search"]) => {
            let q = req.query.get("q").map(String::as_str).unwrap_or("");
            let rows = intel
                .search(q_store(req)?, q_country(req), q, q_limit(req, 25)?)
                .await?;
            Ok(json_ok(rows))
        }
        ("GET", ["api", "apps", store, country, id]) => {
            Ok(json_ok(intel.app(Store::parse(store)?, country, id).await?))
        }
        ("GET", ["api", "reviews", store, country, id]) => Ok(json_ok(
            intel
                .reviews(Store::parse(store)?, country, id, q_limit(req, 20)?)
                .await?,
        )),
        ("GET", ["api", "estimate", store, country, id]) => Ok(json_ok(
            intel.estimate(Store::parse(store)?, country, id).await?,
        )),
        ("GET", ["api", "whop", "trends"]) => {
            let q = |key: &str| {
                req.query
                    .get(key)
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
            };
            let min_revenue_usd = match q("min_revenue") {
                None => 0.0,
                Some(raw) => raw
                    .parse::<f64>()
                    .ok()
                    .filter(|n| *n >= 0.0)
                    .ok_or_else(|| Error::Invalid("min_revenue must be a number".into()))?,
            };
            let filter = whop::Filter {
                sort: q("sort").unwrap_or("revenue"),
                min_revenue_usd,
                query: q("q"),
                limit: q_limit(req, 100)?.clamp(1, 2000) as usize,
            };
            Ok(json_ok(
                intel
                    .whop_trends(
                        whop::Breakdown::parse(q("breakdown").unwrap_or(""))?,
                        q("window"),
                        q("business_type"),
                        &filter,
                    )
                    .await?,
            ))
        }
        ("GET", ["api", "trend-apps"]) => {
            let term = q_req(req, "term")?.to_string();
            let mut found = intel
                .trend_apps(
                    q_store(req)?,
                    q_country(req),
                    &[term],
                    q_limit(req, 12)?.min(25) as usize,
                )
                .await?;
            Ok(json_ok(found.pop()))
        }
        ("GET", ["api", "watchlist"]) => Ok(json_ok(intel.watchlist()?)),
        ("GET", ["api", "movers"]) => Ok(json_ok(intel.movers()?)),
        ("GET", ["api", "ranks"]) => Ok(json_ok(intel.ranks()?)),
        ("GET", ["api", "track"]) => Ok(json_ok(intel.watchlist()?)),
        ("POST", ["api", "track"]) => {
            let body: Value = parse_body(&req.body)?;
            let value = intel
                .track_add(
                    Store::parse(body_str(&body, &["store"])?)?,
                    body_str(&body, &["country"]).unwrap_or("us"),
                    body_str(&body, &["app_id", "id"])?,
                    body.get("label")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                )
                .await?;
            Ok(json_ok(value))
        }
        ("DELETE", ["api", "track"]) => {
            let value = intel.track_remove(q_store(req)?, q_country(req), q_req(req, "app_id")?)?;
            Ok(json_ok(value))
        }
        ("GET", ["api", "keywords"]) => Ok(json_ok(intel.keyword_list()?)),
        ("POST", ["api", "keywords"]) => {
            let body: Value = parse_body(&req.body)?;
            let row = intel
                .keyword_add(
                    Store::parse(body_str(&body, &["store"])?)?,
                    body_str(&body, &["country"]).unwrap_or("us"),
                    body_str(&body, &["term"])?,
                    body_str(&body, &["app_id", "app"])?,
                )
                .await?;
            Ok(json_ok(row))
        }
        ("DELETE", ["api", "keywords", id]) => {
            let id = id
                .parse::<i64>()
                .map_err(|_| Error::Invalid("keyword id must be an integer".into()))?;
            Ok(json_ok(intel.keyword_remove(id)?))
        }
        ("POST", ["api", "keywords", id, "check"]) => {
            let id = id
                .parse::<i64>()
                .map_err(|_| Error::Invalid("keyword id must be an integer".into()))?;
            Ok(json_ok(intel.keyword_check(Some(id)).await?))
        }
        ("GET", ["api", "keywords", id, "history"]) => {
            let id = id
                .parse::<i64>()
                .map_err(|_| Error::Invalid("keyword id must be an integer".into()))?;
            Ok(json_ok(intel.keyword_history(id, q_limit(req, 100)?)?))
        }
        ("POST", ["api", "snapshot"]) => Ok(json_ok(intel.snapshot().await?)),
        ("GET", ["api", "ads"]) => {
            let q = req.query.get("q").map(String::as_str).unwrap_or("");
            Ok(json_ok(intel.ads(q, q_country(req)).await?))
        }
        _ => Err(Error::NotFound(format!("no route {method} {}", req.path))),
    }
}

fn json_ok(value: impl serde::Serialize) -> Response {
    Response {
        status: 200,
        content_type: "application/json; charset=utf-8",
        body: serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec()),
    }
}

fn html(body: Vec<u8>) -> Response {
    Response {
        status: 200,
        content_type: "text/html; charset=utf-8",
        body,
    }
}

fn q_store(req: &Request) -> Result<Store> {
    Store::parse(req.query.get("store").map(String::as_str).unwrap_or(""))
}

fn q_country(req: &Request) -> &str {
    req.query.get("country").map(String::as_str).unwrap_or("us")
}

fn q_req<'a>(req: &'a Request, key: &str) -> Result<&'a str> {
    req.query
        .get(key)
        .map(String::as_str)
        .ok_or_else(|| Error::Invalid(format!("missing {key}")))
}

fn q_limit(req: &Request, default: u32) -> Result<u32> {
    match req.query.get("limit") {
        None => Ok(default),
        Some(raw) => raw
            .parse::<u32>()
            .map_err(|_| Error::Invalid("limit must be an integer".into())),
    }
}

fn parse_body(body: &str) -> Result<Value> {
    if body.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    serde_json::from_str(body).map_err(|err| Error::Invalid(format!("json body: {err}")))
}

fn body_str<'a>(body: &'a Value, keys: &[&str]) -> Result<&'a str> {
    for key in keys {
        if let Some(value) = body.get(*key).and_then(Value::as_str) {
            if !value.is_empty() {
                return Ok(value);
            }
        }
    }
    Err(Error::Invalid(format!("missing {}", keys.join(" or "))))
}

async fn read_request(sock: &mut TcpStream) -> Result<Option<Request>> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if buf.len() > 64 * 1024 {
            return Err(Error::Invalid("request headers are too large".into()));
        }
        let n = tokio::time::timeout(Duration::from_secs(15), sock.read(&mut tmp))
            .await
            .map_err(|_| Error::Io("request timed out".into()))??;
        if n == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(Error::Invalid("incomplete request".into()))
            };
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(end) = find_header_end(&buf) {
            break end;
        }
    };
    let header = String::from_utf8_lossy(&buf[..header_end.0]).to_string();
    let mut lines = header.split('\n').map(|line| line.trim_end_matches('\r'));
    let request_line = lines.next().unwrap_or("");
    let mut pieces = request_line.split_whitespace();
    let method = pieces.next().unwrap_or("").to_ascii_uppercase();
    let target = pieces.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    if content_length > 64 * 1024 {
        return Err(Error::Invalid("request body is too large".into()));
    }
    let mut body = buf[header_end.1..].to_vec();
    while body.len() < content_length {
        let n = tokio::time::timeout(Duration::from_secs(15), sock.read(&mut tmp))
            .await
            .map_err(|_| Error::Io("body timed out".into()))??;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    let mut query_map = HashMap::new();
    for (key, value) in query_pairs(query) {
        query_map.insert(key, value);
    }
    Ok(Some(Request {
        method,
        path: path_decode(path),
        query: query_map,
        body: String::from_utf8_lossy(&body).into_owned(),
    }))
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, i + 4))
        .or_else(|| {
            buf.windows(2)
                .position(|w| w == b"\n\n")
                .map(|i| (i, i + 2))
        })
}

async fn write_response(sock: &mut TcpStream, response: Response) -> Result<()> {
    let reason = match response.status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        response.status,
        response.content_type,
        response.body.len()
    );
    sock.write_all(head.as_bytes()).await?;
    sock.write_all(&response.body).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> std::path::PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "app-intel-api-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        path
    }

    async fn exchange(addr: SocketAddr, raw: &str) -> String {
        let mut sock = TcpStream::connect(addr).await.unwrap();
        sock.write_all(raw.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), sock.read_to_end(&mut buf)).await;
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dashboard_track_and_health_round_trip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let intel = Intel::open(&tmp(), crate::http::HttpClient::mock(vec![], 1)).unwrap();
        tokio::spawn(async move {
            let _ = serve_listener(intel, listener).await;
        });
        let mut page = String::new();
        for _ in 0..20 {
            page = exchange(
                addr,
                "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            )
            .await;
            if page.contains("200") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(page.contains("app-intel"), "{page}");
        assert!(
            page.contains("/api/explore"),
            "the page reads the explore endpoint"
        );
        assert!(page.contains("observed") && page.contains("modeled"));
        let health = exchange(
            addr,
            "GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(health.contains("\"ok\":true"));
        let payload = r#"{"store":"ios","country":"us","app_id":"42","label":"Notes"}"#;
        let post = format!(
            "POST /api/track HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let created = exchange(addr, &post).await;
        assert!(created.contains("\"created\":true"), "{created}");
        let watch = exchange(
            addr,
            "GET /api/watchlist HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(watch.contains("\"app_id\":\"42\""), "{watch}");
        let missing = exchange(
            addr,
            "GET /api/missing HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(missing.contains("404"));
    }
}
