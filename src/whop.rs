//! Whop's public platform trends: revenue, businesses and growth summed over
//! every Whop business, broken down by industry, product category or
//! business type. The report is read with `mode=public` and no API key; Whop
//! answers a company key on this report with 403. Rows too small to publish
//! are left out by Whop.

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::http::HttpClient;

pub const TRENDS_URL: &str = "https://api.whop.com/api/v1/stats/reports/platform_trends";
const COLUMNS: &str = "gross_revenue,businesses,customers,new_businesses,whop_index";
const PAGE: u32 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Breakdown {
    IndustryType,
    ProductCategory,
    BusinessType,
}

impl Breakdown {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "industry" | "industry_type" => Ok(Self::IndustryType),
            "category" | "product_category" => Ok(Self::ProductCategory),
            "business_type" | "business_model" | "model" => Ok(Self::BusinessType),
            other => Err(Error::Invalid(format!(
                "unknown breakdown '{other}'. Use industry_type, product_category or business_type"
            ))),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::IndustryType => "industry_type",
            Self::ProductCategory => "product_category",
            Self::BusinessType => "business_type",
        }
    }
}

/// Only these windows go into the URL; each is compared with the window
/// just before it.
pub fn window(raw: Option<&str>) -> Result<&'static str> {
    match raw.map(str::trim).unwrap_or("30d") {
        "" | "30d" => Ok("30d"),
        "7d" => Ok("7d"),
        "90d" => Ok("90d"),
        other => Err(Error::Invalid(format!(
            "unknown window '{other}'. Use 7d, 30d or 90d"
        ))),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Trend {
    pub id: String,
    pub name: String,
    pub revenue_usd: f64,
    pub prev_revenue_usd: Option<f64>,
    /// Percent change against the previous window. None when the previous
    /// window has no published figure.
    pub growth_pct: Option<f64>,
    pub businesses: Option<i64>,
    pub new_businesses: Option<i64>,
    pub customers: Option<i64>,
    pub revenue_per_business_usd: Option<f64>,
    /// Whop's own 0-100 "market opportunity" score.
    pub whop_index: Option<i64>,
}

#[derive(Debug, Default, Clone)]
pub struct Page {
    pub trends: Vec<Trend>,
    pub data_as_of: Option<String>,
    pub window_from: Option<String>,
    pub window_to: Option<String>,
    pub next: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TrendReport {
    pub source: &'static str,
    pub breakdown: Breakdown,
    pub business_type: Option<&'static str>,
    pub window: &'static str,
    pub window_from: Option<String>,
    pub window_to: Option<String>,
    pub data_as_of: Option<String>,
    pub rows_read: usize,
    pub rows_matching: usize,
    pub sort: String,
    pub trends: Vec<Trend>,
    pub notes: Vec<String>,
}

/// Whop's seven business models. Only these reach the URL.
pub const BUSINESS_TYPES: &[&str] = &[
    "software",
    "education",
    "services",
    "platform",
    "ecommerce",
    "events",
    "brick_and_mortar",
];

pub fn business_type(raw: Option<&str>) -> Result<Option<&'static str>> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    // "Brick & mortar" and "brick-and-mortar" both become brick_and_mortar.
    let want = raw
        .to_ascii_lowercase()
        .replace('&', " and ")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    BUSINESS_TYPES
        .iter()
        .find(|t| **t == want)
        .map(|t| Some(*t))
        .ok_or_else(|| {
            Error::Invalid(format!(
                "unknown business_type '{raw}'. Use one of {}",
                BUSINESS_TYPES.join(", ")
            ))
        })
}

pub fn trends_url(
    breakdown: Breakdown,
    window: &str,
    business_type: Option<&str>,
    after: Option<&str>,
) -> String {
    let mut url = format!(
        "{TRENDS_URL}?mode=public&breakdown_by={}&columns={COLUMNS}&windows={window},prev:{window}&first={PAGE}",
        breakdown.key()
    );
    if let Some(kind) = business_type {
        url.push_str("&business_type=");
        url.push_str(kind);
    }
    if let Some(cursor) = after {
        url.push_str("&after=");
        url.push_str(&crate::util::percent_encode(cursor));
    }
    url
}

/// Parse one page. The current window comes first and the previous window
/// second; Whop returns both with the same rows in the same order, and the
/// rows are matched by id so a reordering cannot pair the wrong figures.
pub fn parse_trends(body: &str, breakdown: Breakdown) -> Result<Page> {
    let root: Value =
        serde_json::from_str(body).map_err(|e| Error::Parse(format!("whop trends json: {e}")))?;
    let data = root
        .get("data")
        .ok_or_else(|| Error::Parse("whop trends response has no data".into()))?;
    let reports = data
        .get("reports")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Parse("whop trends response has no reports".into()))?;
    let current = reports
        .first()
        .and_then(|r| r.get("rows"))
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Parse("whop trends report has no rows".into()))?;
    let key = breakdown.key();
    let mut previous = std::collections::HashMap::new();
    if let Some(rows) = reports
        .get(1)
        .and_then(|r| r.get("rows"))
        .and_then(Value::as_array)
    {
        for row in rows {
            if let Some(id) = row.pointer(&format!("/{key}/id")).and_then(Value::as_str) {
                previous.insert(id.to_string(), money(row.get("gross_revenue")));
            }
        }
    }
    let mut trends = Vec::new();
    for row in current {
        let Some(id) = row.pointer(&format!("/{key}/id")).and_then(Value::as_str) else {
            continue;
        };
        let Some(revenue) = money(row.get("gross_revenue")) else {
            continue;
        };
        let name = row
            .pointer(&format!("/{key}/name"))
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_string();
        let prev = previous.get(id).copied().flatten();
        let businesses = row.get("businesses").and_then(Value::as_i64);
        trends.push(Trend {
            id: id.to_string(),
            name,
            revenue_usd: round2(revenue),
            prev_revenue_usd: prev.map(round2),
            growth_pct: prev
                .filter(|p| *p > 0.0)
                .map(|p| round1((revenue / p - 1.0) * 100.0)),
            businesses,
            new_businesses: row.get("new_businesses").and_then(Value::as_i64),
            customers: row.get("customers").and_then(Value::as_i64),
            revenue_per_business_usd: businesses
                .filter(|b| *b > 0)
                .map(|b| round2(revenue / b as f64)),
            whop_index: row.get("whop_index").and_then(Value::as_i64),
        });
    }
    let window = reports.first().and_then(|r| r.get("window"));
    let info = root.get("page_info");
    let next = info
        .filter(|i| i.get("has_next_page").and_then(Value::as_bool) == Some(true))
        .and_then(|i| i.get("end_cursor"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(Page {
        trends,
        data_as_of: text(data.get("data_as_of")),
        window_from: text(window.and_then(|w| w.get("from"))),
        window_to: text(window.and_then(|w| w.get("to"))),
        next,
    })
}

#[derive(Debug, Clone)]
pub struct Filter<'a> {
    pub sort: &'a str,
    pub min_revenue_usd: f64,
    pub query: Option<&'a str>,
    pub limit: usize,
}

/// Keep rows at or above the revenue floor whose id or name contains the
/// query, then sort. Growth sorting drops rows with no previous figure.
pub fn rank(trends: &[Trend], filter: &Filter) -> Result<(Vec<Trend>, usize)> {
    let query = filter.query.map(|q| q.trim().to_ascii_lowercase());
    let mut rows: Vec<Trend> = trends
        .iter()
        .filter(|t| t.revenue_usd >= filter.min_revenue_usd)
        .filter(|t| match &query {
            Some(q) if !q.is_empty() => {
                t.id.contains(q.replace(' ', "_").as_str())
                    || t.name.to_ascii_lowercase().contains(q.as_str())
            }
            _ => true,
        })
        .cloned()
        .collect();
    let key: fn(&Trend) -> Option<f64> = match filter.sort {
        "growth" => |t| t.growth_pct,
        "revenue" => |t| Some(t.revenue_usd),
        "new_businesses" => |t| t.new_businesses.map(|n| n as f64),
        "revenue_per_business" => |t| t.revenue_per_business_usd,
        "whop_index" => |t| t.whop_index.map(|n| n as f64),
        other => {
            return Err(Error::Invalid(format!(
                "unknown sort '{other}'. Use growth, revenue, new_businesses, revenue_per_business or whop_index"
            )))
        }
    };
    rows.retain(|t| key(t).is_some());
    let matching = rows.len();
    rows.sort_by(|a, b| {
        key(b)
            .partial_cmp(&key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    rows.truncate(filter.limit);
    Ok((rows, matching))
}

/// Read up to `pages` pages. Whop answers 429 `report_still_loading` while it
/// builds a report it has not cached; that is retried after `wait`.
pub async fn fetch(
    http: &HttpClient,
    breakdown: Breakdown,
    window: &str,
    business_type: Option<&str>,
    pages: u32,
    wait: Duration,
) -> Result<Page> {
    let mut all = Page::default();
    let mut after: Option<String> = None;
    for _ in 0..pages.max(1) {
        let url = trends_url(breakdown, window, business_type, after.as_deref());
        let page = fetch_page(http, &url, breakdown, wait).await?;
        all.trends.extend(page.trends);
        all.data_as_of = all.data_as_of.or(page.data_as_of);
        all.window_from = all.window_from.or(page.window_from);
        all.window_to = all.window_to.or(page.window_to);
        all.next = page.next;
        match &all.next {
            Some(cursor) => after = Some(cursor.clone()),
            None => break,
        }
    }
    Ok(all)
}

async fn fetch_page(
    http: &HttpClient,
    url: &str,
    breakdown: Breakdown,
    wait: Duration,
) -> Result<Page> {
    let mut tries = 0;
    loop {
        match http.get(url).await {
            Ok(fetch) => return parse_trends(&fetch.body, breakdown),
            Err(err) if tries < 4 && err.to_string().contains("report_still_loading") => {
                tries += 1;
                tokio::time::sleep(wait).await;
            }
            Err(err) => return Err(err),
        }
    }
}

fn money(value: Option<&Value>) -> Option<f64> {
    let amount = value?.get("amount")?;
    match amount {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::MockRoute;

    /// Shape captured from the live report on 2026-12-02, cut to three rows.
    /// The third row is new this window, so it has no previous figure.
    const BODY: &str = r#"{"data":{"report":"platform_trends","breakdown_by":"industry_type","data_as_of":"2026-12-02T22:05:06Z",
      "reports":[
        {"window":{"key":"30d","from":"2026-11-02T00:00:00Z","to":"2026-12-02T00:00:00Z"},"rows":[
          {"industry_type":{"id":"womens_clothing","name":"Women's clothing"},"gross_revenue":{"currency":"usd","amount":"37808404.18"},"businesses":1164,"customers":475512,"new_businesses":403,"whop_index":64},
          {"industry_type":{"id":"digital_product_business_training","name":"Digital product business training"},"gross_revenue":{"currency":"usd","amount":"20793535.59"},"businesses":111,"customers":12643,"new_businesses":30,"whop_index":30},
          {"industry_type":{"id":"quant_career_training","name":"Quant career training"},"gross_revenue":{"currency":"usd","amount":"90000.00"},"businesses":4,"customers":80,"new_businesses":4,"whop_index":50}]},
        {"window":{"key":"prev:30d","from":"2026-10-03T00:00:00Z","to":"2026-11-02T00:00:00Z"},"rows":[
          {"industry_type":{"id":"womens_clothing","name":"Women's clothing"},"gross_revenue":{"currency":"usd","amount":"26988121.75"},"businesses":933},
          {"industry_type":{"id":"digital_product_business_training","name":"Digital product business training"},"gross_revenue":{"currency":"usd","amount":"4481470.55"},"businesses":96},
          {"industry_type":{"id":"quant_career_training","name":"Quant career training"},"gross_revenue":null,"businesses":null}]}]},
      "page_info":{"end_cursor":"MTAwMA","has_next_page":true}}"#;

    #[test]
    fn parses_rows_and_growth_against_the_previous_window() {
        let page = parse_trends(BODY, Breakdown::IndustryType).unwrap();
        assert_eq!(page.trends.len(), 3);
        let first = &page.trends[0];
        assert_eq!(first.name, "Women's clothing");
        assert_eq!(first.revenue_usd, 37808404.18);
        assert_eq!(first.growth_pct, Some(40.1), "37.81M against 26.99M");
        assert_eq!(first.revenue_per_business_usd, Some(32481.45));
        let new = &page.trends[2];
        assert_eq!(new.prev_revenue_usd, None);
        assert_eq!(new.growth_pct, None, "no previous figure means no growth");
        assert_eq!(page.next.as_deref(), Some("MTAwMA"));
        assert_eq!(page.data_as_of.as_deref(), Some("2026-12-02T22:05:06Z"));
    }

    #[test]
    fn ranks_by_growth_with_a_revenue_floor_and_query() {
        let page = parse_trends(BODY, Breakdown::IndustryType).unwrap();
        let filter = Filter {
            sort: "growth",
            min_revenue_usd: 1_000_000.0,
            query: None,
            limit: 10,
        };
        let (rows, matching) = rank(&page.trends, &filter).unwrap();
        let ids: Vec<&str> = rows.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            ["digital_product_business_training", "womens_clothing"]
        );
        assert_eq!(matching, 2, "the small new row is under the floor");
        let filter = Filter {
            query: Some("business training"),
            sort: "revenue",
            ..filter
        };
        let (rows, _) = rank(&page.trends, &filter).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rank(
            &page.trends,
            &Filter {
                sort: "vibes",
                ..filter
            }
        )
        .is_err());
    }

    #[tokio::test]
    async fn sends_no_key_and_follows_the_cursor() {
        let last = BODY.replace(r#""has_next_page":true"#, r#""has_next_page":false"#);
        let http = HttpClient::mock(
            vec![
                MockRoute {
                    method: Some("GET".into()),
                    contains: "after=MTAwMA".into(),
                    responses: vec![(200, last)],
                },
                MockRoute {
                    method: Some("GET".into()),
                    contains: "&business_type=software".into(),
                    responses: vec![(200, BODY.into())],
                },
            ],
            1,
        );
        let page = fetch(
            &http,
            Breakdown::IndustryType,
            "30d",
            Some("software"),
            5,
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(page.trends.len(), 6);
        assert_eq!(http.hits("after=MTAwMA"), 1);
        assert!(page.next.is_none());
    }

    #[test]
    fn only_known_windows_reach_the_url() {
        assert_eq!(window(None).unwrap(), "30d");
        assert!(window(Some("30d&x=1")).is_err());
        assert!(Breakdown::parse("nope").is_err());
        assert_eq!(
            business_type(Some("Brick & mortar")).unwrap(),
            Some("brick_and_mortar")
        );
        assert_eq!(business_type(None).unwrap(), None);
        assert!(business_type(Some("software&x=1")).is_err());
    }
}
