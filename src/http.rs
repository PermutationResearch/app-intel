use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::Semaphore;

use crate::error::{Error, Result};
use crate::util::{brief, log_url};

#[derive(Clone, Debug)]
pub struct MockRoute {
    pub method: Option<String>,
    pub contains: String,
    pub responses: Vec<(u16, String)>,
}

struct Route {
    method: Option<String>,
    contains: String,
    responses: Mutex<VecDeque<(u16, String)>>,
    last: Mutex<Option<(u16, String)>>,
    hits: AtomicU32,
}

enum Inner {
    Live(reqwest::Client),
    Mock(Vec<Route>),
}

struct Shared {
    inner: Inner,
    sem: Semaphore,
    fast_retry: bool,
}

#[derive(Clone)]
pub struct HttpClient {
    shared: Arc<Shared>,
}

#[derive(Debug)]
pub struct Fetch {
    pub status: u16,
    pub body: String,
}

enum Attempt {
    Done(Fetch),
    Retry(Error),
    Fail(Error),
}

impl HttpClient {
    pub fn live(concurrency: usize) -> Result<Self> {
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(4)
            .pool_idle_timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(5))
            .tcp_keepalive(Duration::from_secs(30))
            .user_agent(concat!(
                "app-intel/",
                env!("CARGO_PKG_VERSION"),
                " (local research)"
            ))
            .build()
            .map_err(|e| Error::Http(format!("http client: {e}")))?;
        Ok(Self {
            shared: Arc::new(Shared {
                inner: Inner::Live(client),
                sem: Semaphore::new(concurrency.clamp(1, 8)),
                fast_retry: false,
            }),
        })
    }

    pub fn mock(routes: Vec<MockRoute>, concurrency: usize) -> Self {
        let routes = routes
            .into_iter()
            .map(|route| {
                let last = route.responses.last().cloned();
                Route {
                    method: route.method.map(|m| m.to_ascii_uppercase()),
                    contains: route.contains,
                    responses: Mutex::new(VecDeque::from(route.responses)),
                    last: Mutex::new(last),
                    hits: AtomicU32::new(0),
                }
            })
            .collect();
        Self {
            shared: Arc::new(Shared {
                inner: Inner::Mock(routes),
                sem: Semaphore::new(concurrency.clamp(1, 8)),
                fast_retry: true,
            }),
        }
    }

    pub fn from_fixture_file(path: &Path, concurrency: usize) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let value: Value = serde_json::from_str(&text)?;
        let rows = value
            .get("routes")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Invalid("fixture file needs a routes array".into()))?;
        let mut routes = Vec::new();
        for row in rows {
            let contains = row
                .get("contains")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if contains.is_empty() {
                return Err(Error::Invalid("fixture route is missing contains".into()));
            }
            let method = row
                .get("method")
                .and_then(Value::as_str)
                .map(|m| m.to_ascii_uppercase());
            let status = row.get("status").and_then(Value::as_u64).unwrap_or(200);
            let status = u16::try_from(status).unwrap_or(200);
            let body = if let Some(body) = row.get("body").and_then(Value::as_str) {
                body.to_string()
            } else if let Some(file) = row.get("file").and_then(Value::as_str) {
                let rel = Path::new(file);
                let full = if rel.is_absolute() {
                    rel.to_path_buf()
                } else {
                    path.parent().unwrap_or(Path::new(".")).join(rel)
                };
                std::fs::read_to_string(full)?
            } else {
                return Err(Error::Invalid("fixture route needs body or file".into()));
            };
            routes.push(MockRoute {
                method,
                contains,
                responses: vec![(status, body)],
            });
        }
        Ok(Self::mock(routes, concurrency))
    }

    pub fn from_env(concurrency: usize) -> Result<Self> {
        if let Ok(path) = std::env::var("APP_INTEL_HTTP_FIXTURES") {
            let path = path.trim();
            if !path.is_empty() {
                return Self::from_fixture_file(Path::new(path), concurrency);
            }
        }
        Self::live(concurrency)
    }

    pub fn hits(&self, contains: &str) -> u32 {
        let Inner::Mock(routes) = &self.shared.inner else {
            return 0;
        };
        routes
            .iter()
            .find(|r| r.contains == contains)
            .map(|r| r.hits.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub async fn get(&self, url: &str) -> Result<Fetch> {
        self.send("GET", url, None).await
    }

    pub async fn post(&self, url: &str, content_type: &str, body: &str) -> Result<Fetch> {
        self.send("POST", url, Some((content_type, body))).await
    }

    async fn send(&self, method: &str, url: &str, body: Option<(&str, &str)>) -> Result<Fetch> {
        let _permit = self
            .shared
            .sem
            .acquire()
            .await
            .map_err(|_| Error::Http("request limiter closed".into()))?;
        let mut last = None;
        for attempt in 0..3 {
            match self.once(method, url, body).await {
                Attempt::Done(fetch) => return Ok(fetch),
                Attempt::Fail(err) => return Err(err),
                Attempt::Retry(err) => {
                    last = Some(err);
                    if attempt == 2 {
                        break;
                    }
                    let delay = if self.shared.fast_retry {
                        Duration::ZERO
                    } else {
                        Duration::from_millis(200 * 3u64.pow(attempt))
                    };
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        }
        Err(last.unwrap_or_else(|| Error::Http("request failed".into())))
    }

    async fn once(&self, method: &str, url: &str, body: Option<(&str, &str)>) -> Attempt {
        match &self.shared.inner {
            Inner::Mock(routes) => {
                mock_once(routes, method, url, body.map(|(_, b)| b).unwrap_or(""))
            }
            Inner::Live(client) => live_once(client, method, url, body).await,
        }
    }
}

fn mock_once(routes: &[Route], method: &str, url: &str, body: &str) -> Attempt {
    let route = routes.iter().find(|route| {
        if let Some(want) = &route.method {
            if !want.eq_ignore_ascii_case(method) {
                return false;
            }
        }
        url.contains(&route.contains) || (!body.is_empty() && body.contains(&route.contains))
    });
    let Some(route) = route else {
        return Attempt::Fail(Error::Http(format!(
            "no mock for {method} {}",
            log_url(url)
        )));
    };
    route.hits.fetch_add(1, Ordering::Relaxed);
    let mut queue = route.responses.lock().unwrap_or_else(|e| e.into_inner());
    let response = if let Some(next) = queue.pop_front() {
        *route.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(next.clone());
        next
    } else if let Some(last) = route.last.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        last
    } else {
        return Attempt::Fail(Error::Http(format!(
            "mock {} has no response",
            route.contains
        )));
    };
    classify(method, url, response.0, response.1)
}

async fn live_once(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    body: Option<(&str, &str)>,
) -> Attempt {
    let mut req = match method {
        "POST" => client.post(url),
        _ => client.get(url),
    };
    if let Some((content_type, payload)) = body {
        req = req
            .header("content-type", content_type)
            .body(payload.to_string());
    }
    let response = match req.send().await {
        Ok(response) => response,
        Err(err) => {
            return Attempt::Retry(Error::Http(format!(
                "{method} {} failed: {}",
                log_url(url),
                brief(&err.to_string())
            )));
        }
    };
    let status = response.status().as_u16();
    let text = match response.text().await {
        Ok(text) => text,
        Err(err) => {
            return Attempt::Retry(Error::Http(format!(
                "{method} {} body: {}",
                log_url(url),
                brief(&err.to_string())
            )));
        }
    };
    classify(method, url, status, text)
}

fn classify(method: &str, url: &str, status: u16, body: String) -> Attempt {
    if (200..300).contains(&status) {
        return Attempt::Done(Fetch { status, body });
    }
    let err = Error::Http(format!(
        "{method} {} returned {status}: {}",
        log_url(url),
        brief(&body)
    ));
    if status == 429 || status >= 500 {
        Attempt::Retry(err)
    } else {
        Attempt::Fail(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retries_server_errors_then_returns_success() {
        let http = HttpClient::mock(
            vec![MockRoute {
                method: None,
                contains: "example.com".into(),
                responses: vec![(500, "no".into()), (500, "no".into()), (200, "yes".into())],
            }],
            2,
        );
        let got = http.get("https://example.com/a").await.unwrap();
        assert_eq!(got.body, "yes");
        assert_eq!(http.hits("example.com"), 3);
    }

    #[tokio::test]
    async fn does_not_retry_not_found() {
        let http = HttpClient::mock(
            vec![MockRoute {
                method: None,
                contains: "example.com/missing".into(),
                responses: vec![(404, "gone".into())],
            }],
            2,
        );
        let err = http.get("https://example.com/missing").await.unwrap_err();
        assert!(err.to_string().contains("404"));
        assert_eq!(http.hits("example.com/missing"), 1);
    }

    #[tokio::test]
    async fn post_matches_body_marker() {
        let http = HttpClient::mock(
            vec![
                MockRoute {
                    method: Some("POST".into()),
                    contains: "topselling_paid".into(),
                    responses: vec![(200, "paid".into())],
                },
                MockRoute {
                    method: Some("POST".into()),
                    contains: "topselling_free".into(),
                    responses: vec![(200, "free".into())],
                },
            ],
            2,
        );
        let paid = http
            .post(
                "https://play.google.com/batch",
                "text/plain",
                "topselling_paid",
            )
            .await
            .unwrap();
        assert_eq!(paid.body, "paid");
        let free = http
            .post(
                "https://play.google.com/batch",
                "text/plain",
                "topselling_free",
            )
            .await
            .unwrap();
        assert_eq!(free.body, "free");
    }
}
