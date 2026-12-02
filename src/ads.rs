use serde::Serialize;
use serde_json::{json, Value};

use crate::db::{Db, NewAd};
use crate::error::{Error, Result};
use crate::http::HttpClient;
use crate::types::country_code;
use crate::util::{now_rfc3339, percent_encode, scrub_secrets, truncate_chars};

#[derive(Debug, Clone, Serialize)]
pub struct AdLink {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdSample {
    pub id: String,
    pub page_name: Option<String>,
    pub body: Option<String>,
    pub title: Option<String>,
    pub started: Option<String>,
    pub platforms: Vec<String>,
    /// Public Ad Library page for this ad. Never the API snapshot URL,
    /// which can carry the caller's access token.
    pub url: String,
}

/// Meta's API returns commercial ads only when they reached the EU or UK.
/// Anywhere else it returns political and issue ads alone.
const EU_UK: &[&str] = &[
    "AT", "BE", "BG", "HR", "CY", "CZ", "DK", "EE", "FI", "FR", "DE", "GR", "HU", "IE", "IT", "LV",
    "LT", "LU", "MT", "NL", "PL", "PT", "RO", "SK", "SI", "ES", "SE", "GB",
];

pub fn commercial_ads_visible(country: &str) -> bool {
    EU_UK.iter().any(|c| c.eq_ignore_ascii_case(country))
}

#[derive(Debug, Clone, Serialize)]
pub struct AdReport {
    pub query: String,
    pub country: String,
    pub meta_api_status: String,
    pub active_creative_count: Option<u32>,
    pub active_creative_count_is_lower_bound: bool,
    pub sample: Vec<AdSample>,
    pub lookup_urls: Vec<AdLink>,
    pub notes: Vec<String>,
    pub error: Option<String>,
}

pub fn token_from_env() -> Option<String> {
    std::env::var("META_AD_LIBRARY_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

pub async fn proxies(
    http: &HttpClient,
    db: &Db,
    query: &str,
    country: &str,
    token: Option<&str>,
) -> Result<AdReport> {
    let query = query.trim();
    if query.is_empty() || query.chars().count() > 120 {
        return Err(Error::Invalid("ad query must be 1-120 characters".into()));
    }
    let country = country_code(country)?.to_ascii_uppercase();
    let lookup_urls = vec![
        AdLink {
            name: "Meta Ad Library".into(),
            url: format!(
                "https://www.facebook.com/ads/library/?active_status=active&ad_type=all&country={country}&q={}&search_type=keyword_unordered",
                percent_encode(query)
            ),
        },
        AdLink {
            name: "Google Ads Transparency".into(),
            url: format!(
                "https://adstransparency.google.com/?region={country}&query={}",
                percent_encode(query)
            ),
        },
    ];
    let mut notes = vec![
        "Counts are observed Meta Ad Library rows, not spend.".into(),
        "Dollar spend is not estimated.".into(),
    ];
    let (status, count, lower_bound, sample, error): (
        String,
        Option<u32>,
        bool,
        Vec<AdSample>,
        Option<String>,
    ) = match token {
        None => {
            notes.push(
                "META_AD_LIBRARY_TOKEN is not set, so only public lookup URLs were recorded."
                    .into(),
            );
            ("token_missing".into(), None, false, Vec::new(), None)
        }
        Some(_) if !commercial_ads_visible(&country) => {
            notes.push(format!(
                "Meta's API returns commercial ads only when they reached the EU or UK. For {country} it would return political ads alone, so no count was taken. Pick an EU country or the UK, or open the public library link."
            ));
            ("outside_eu_uk".into(), None, false, Vec::new(), None)
        }
        Some(token) => match fetch_meta(http, query, &country, token).await {
            Ok(page) => (
                "ok".into(),
                Some(page.count),
                page.lower_bound,
                page.sample,
                None,
            ),
            Err(err) => {
                let message = scrub_secrets(&err.to_string());
                let status = if message.contains("429") {
                    "rate_limited"
                } else {
                    "error"
                };
                (status.into(), None, false, Vec::new(), Some(message))
            }
        },
    };
    if lower_bound {
        notes.push(
            "active_creative_count is a lower bound; paging stopped before the archive ended."
                .into(),
        );
    }
    let detail = json!({
        "pages_sample": sample,
        "lower_bound": lower_bound,
    });
    db.insert_ad(&NewAd {
        query: query.to_string(),
        country: country.clone(),
        captured_at: now_rfc3339(),
        status: status.clone(),
        active_count: count.map(i64::from),
        lower_bound,
        lookup_meta: lookup_urls[0].url.clone(),
        lookup_google: lookup_urls[1].url.clone(),
        detail_json: detail.to_string(),
    })?;
    Ok(AdReport {
        query: query.to_string(),
        country,
        meta_api_status: status,
        active_creative_count: count,
        active_creative_count_is_lower_bound: lower_bound,
        sample,
        lookup_urls,
        notes,
        error,
    })
}

struct MetaPage {
    count: u32,
    lower_bound: bool,
    sample: Vec<AdSample>,
}

async fn fetch_meta(
    http: &HttpClient,
    query: &str,
    country: &str,
    token: &str,
) -> Result<MetaPage> {
    let mut next = Some(format!(
        "https://graph.facebook.com/v21.0/ads_archive?search_terms={}&ad_reached_countries=%5B%22{country}%22%5D&ad_active_status=ACTIVE&ad_type=ALL&fields=id,page_name,ad_delivery_start_time,publisher_platforms,ad_creative_bodies,ad_creative_link_titles&limit=50&access_token={}",
        percent_encode(query),
        percent_encode(token)
    ));
    let mut count = 0u32;
    let mut pages = 0u32;
    let mut lower_bound = false;
    let mut sample: Vec<AdSample> = Vec::new();
    while let Some(url) = next.take() {
        if !url.starts_with("https://graph.facebook.com/") {
            break;
        }
        pages += 1;
        let body = http.get(&url).await?.body;
        let value: Value = serde_json::from_str(&body)
            .map_err(|err| Error::Parse(format!("meta ad library: {err}")))?;
        if let Some(err) = value.get("error") {
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("meta ad library error");
            return Err(Error::Http(scrub_secrets(message)));
        }
        let rows = value
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Parse("meta ad library response has no data array".into()))?;
        for row in rows {
            count += 1;
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if sample.len() < 12 && !id.is_empty() && sample.iter().all(|item| item.id != id) {
                sample.push(sample_from_row(row, id));
            }
            if count >= 200 {
                lower_bound = true;
                break;
            }
        }
        let paging = value
            .pointer("/paging/next")
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("https://graph.facebook.com/"))
            .map(str::to_string);
        if lower_bound || pages >= 3 {
            if paging.is_some() {
                lower_bound = true;
            }
            break;
        }
        next = paging;
    }
    Ok(MetaPage {
        count,
        lower_bound,
        sample,
    })
}

fn sample_from_row(row: &Value, id: String) -> AdSample {
    let first = |key: &str| {
        row.get(key)
            .and_then(Value::as_array)
            .and_then(|items| items.iter().find_map(Value::as_str))
            .map(|text| truncate_chars(text.trim(), 280))
            .filter(|text| !text.is_empty())
    };
    AdSample {
        url: format!(
            "https://www.facebook.com/ads/library/?id={}",
            percent_encode(&id)
        ),
        page_name: row
            .get("page_name")
            .and_then(Value::as_str)
            .map(str::to_string),
        body: first("ad_creative_bodies"),
        title: first("ad_creative_link_titles"),
        started: row
            .get("ad_delivery_start_time")
            .and_then(Value::as_str)
            .map(str::to_string),
        platforms: row
            .get("publisher_platforms")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{HttpClient, MockRoute};

    fn tmp_db() -> Db {
        let mut path = std::env::temp_dir();
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        path.push(format!(
            "app-intel-ads-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        Db::open(&path).unwrap()
    }

    fn assert_no_spend_keys(value: &Value) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    let lower = key.to_ascii_lowercase();
                    assert!(
                        !lower.contains("spend")
                            && !lower.contains("budget")
                            && lower != "cost"
                            && lower != "cpm",
                        "unexpected money key {key}"
                    );
                    assert_no_spend_keys(child);
                }
            }
            Value::Array(rows) => rows.iter().for_each(assert_no_spend_keys),
            _ => {}
        }
    }

    #[tokio::test]
    async fn missing_token_records_lookup_urls_only() {
        let db = tmp_db();
        let http = HttpClient::mock(vec![], 1);
        let report = proxies(&http, &db, "acme", "us", None).await.unwrap();
        assert_eq!(report.meta_api_status, "token_missing");
        assert!(report.active_creative_count.is_none());
        assert!(report
            .lookup_urls
            .iter()
            .any(|l| l.url.contains("facebook.com/ads/library")));
        assert!(report
            .lookup_urls
            .iter()
            .any(|l| l.url.contains("adstransparency.google.com")));
        assert!(report.notes.iter().any(|n| n.contains("not estimated")));
        assert_eq!(http.hits("graph.facebook.com"), 0);
        let value = serde_json::to_value(&report).unwrap();
        assert_no_spend_keys(&value);
    }

    #[tokio::test]
    async fn token_counts_pages_and_does_not_store_the_token() {
        let db = tmp_db();
        let body = r#"{"data":[{"id":"1","page_name":"Acme","ad_creative_bodies":["Try Acme free"],"ad_creative_link_titles":["Acme"],"publisher_platforms":["facebook","instagram"]},{"id":"2","page_name":"Acme"}],"paging":{"next":"https://graph.facebook.com/v21.0/ads_archive?after=1"}}"#;
        let http = HttpClient::mock(
            vec![MockRoute {
                method: None,
                contains: "graph.facebook.com".into(),
                responses: vec![(200, body.into())],
            }],
            2,
        );
        let report = proxies(&http, &db, "acme", "fr", Some("SECRETTOKEN"))
            .await
            .unwrap();
        assert_eq!(report.meta_api_status, "ok");
        assert_eq!(report.sample[0].body.as_deref(), Some("Try Acme free"));
        assert_eq!(report.sample[0].platforms, vec!["facebook", "instagram"]);
        assert_eq!(
            report.sample[0].url,
            "https://www.facebook.com/ads/library/?id=1"
        );
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("SECRETTOKEN"));
        assert_eq!(report.active_creative_count, Some(6));
        assert!(report.active_creative_count_is_lower_bound);
        assert_eq!(report.sample.len(), 2);
        assert_eq!(http.hits("graph.facebook.com"), 3);
        let stored = db.latest_ad_detail("acme").unwrap().unwrap();
        assert!(!stored.contains("SECRETTOKEN"));
        assert_no_spend_keys(&serde_json::to_value(&report).unwrap());
    }

    #[tokio::test]
    async fn token_outside_eu_uk_skips_the_api_instead_of_counting_political_ads() {
        let db = tmp_db();
        let http = HttpClient::mock(vec![], 1);
        let report = proxies(&http, &db, "acme", "us", Some("SECRETTOKEN"))
            .await
            .unwrap();
        assert_eq!(report.meta_api_status, "outside_eu_uk");
        assert!(report.active_creative_count.is_none());
        assert!(report.notes.iter().any(|n| n.contains("EU or UK")));
        assert_eq!(http.hits("graph.facebook.com"), 0);
    }
}
