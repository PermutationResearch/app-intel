use serde_json::Value;

use crate::error::{Error, Result};
use crate::http::HttpClient;
use crate::types::{AppRecord, ChartEntry, ChartKind, GenreChoice, Review, Store};
use crate::util::{cap_limit, json_f64, json_i64, percent_encode, truncate_chars};

pub async fn search(
    http: &HttpClient,
    country: &str,
    term: &str,
    limit: u32,
) -> Result<Vec<AppRecord>> {
    let limit = cap_limit(limit, 200)?;
    let url = format!(
        "https://itunes.apple.com/search?term={}&country={}&entity=software&limit={limit}",
        percent_encode(term),
        percent_encode(country)
    );
    let body = http.get(&url).await?.body;
    let value: Value =
        serde_json::from_str(&body).map_err(|err| Error::Parse(format!("itunes search: {err}")))?;
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Parse("itunes search response has no results array".into()))?;
    Ok(results
        .iter()
        .filter_map(|row| app_from_itunes(row, country))
        .collect())
}

pub async fn lookup(http: &HttpClient, country: &str, app_id: &str) -> Result<AppRecord> {
    let url = format!(
        "https://itunes.apple.com/lookup?id={}&country={}",
        percent_encode(app_id),
        percent_encode(country)
    );
    let body = http.get(&url).await?.body;
    let value: Value =
        serde_json::from_str(&body).map_err(|err| Error::Parse(format!("itunes lookup: {err}")))?;
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Parse("itunes lookup response has no results array".into()))?;
    results
        .iter()
        .find_map(|row| app_from_itunes(row, country))
        .ok_or_else(|| Error::NotFound(format!("ios app {app_id} in {country}")))
}

/// Look up many apps at once. The iTunes lookup takes a comma-separated id
/// list, so 100 chart apps cost one request instead of 100.
pub async fn lookup_many(
    http: &HttpClient,
    country: &str,
    app_ids: &[String],
) -> Result<Vec<AppRecord>> {
    let mut out = Vec::new();
    for chunk in app_ids.chunks(100) {
        let ids: Vec<String> = chunk.iter().map(|id| percent_encode(id)).collect();
        let url = format!(
            "https://itunes.apple.com/lookup?id={}&country={}",
            ids.join(","),
            percent_encode(country)
        );
        let body = http.get(&url).await?.body;
        let value: Value = serde_json::from_str(&body)
            .map_err(|err| Error::Parse(format!("itunes lookup: {err}")))?;
        let results = value
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Parse("itunes lookup response has no results array".into()))?;
        out.extend(
            results
                .iter()
                .filter_map(|row| app_from_itunes(row, country)),
        );
    }
    Ok(out)
}

pub async fn charts(
    http: &HttpClient,
    country: &str,
    kind: ChartKind,
    genre: &GenreChoice,
    limit: u32,
) -> Result<Vec<ChartEntry>> {
    let limit = cap_limit(limit, 100)?;
    let genre_part = genre
        .apple_id
        .map(|id| format!("genre={id}/"))
        .unwrap_or_default();
    let url = format!(
        "https://itunes.apple.com/{}/rss/{}/limit={limit}/{genre_part}json",
        percent_encode(country),
        kind.apple_feed()
    );
    let body = http.get(&url).await?.body;
    let value: Value =
        serde_json::from_str(&body).map_err(|err| Error::Parse(format!("apple charts: {err}")))?;
    let feed = value
        .get("feed")
        .filter(|feed| feed.is_object())
        .ok_or_else(|| Error::Parse("apple chart response has no feed".into()))?;
    let entries = match feed.get("entry") {
        Some(Value::Array(rows)) => rows.clone(),
        Some(row @ Value::Object(_)) => vec![row.clone()],
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for (index, row) in entries.iter().enumerate() {
        let Some(id) = row.pointer("/id/attributes/im:id").and_then(Value::as_str) else {
            continue;
        };
        let name = row
            .pointer("/im:name/label")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_string();
        let mut app = AppRecord::new(Store::Ios, country, id, name);
        app.developer = row
            .pointer("/im:artist/label")
            .and_then(Value::as_str)
            .map(str::to_string);
        app.bundle_id = row
            .pointer("/id/attributes/im:bundleId")
            .and_then(Value::as_str)
            .map(str::to_string);
        app.icon_url = row
            .get("im:image")
            .and_then(Value::as_array)
            .and_then(|images| images.last())
            .and_then(label);
        app.store_url = row
            .pointer("/id/label")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(price) = row
            .pointer("/im:price/attributes/amount")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok())
        {
            app.price_cents = Some((price * 100.0).round() as i64);
            app.currency = row
                .pointer("/im:price/attributes/currency")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        app.genre = row
            .pointer("/category/attributes/label")
            .and_then(Value::as_str)
            .map(str::to_string);
        if genre.apple_id.is_some() {
            app.genre = app.genre.or_else(|| Some(genre.apple.to_string()));
        }
        out.push(ChartEntry {
            rank: index as u32 + 1,
            app,
        });
        if out.len() as u32 >= limit {
            break;
        }
    }
    Ok(out)
}

pub async fn reviews(
    http: &HttpClient,
    country: &str,
    app_id: &str,
    limit: u32,
) -> Result<Vec<Review>> {
    let limit = cap_limit(limit, 50)?;
    let url = format!(
        "https://itunes.apple.com/{country}/rss/customerreviews/id={}/sortBy=mostRecent/json",
        percent_encode(app_id)
    );
    let body = http.get(&url).await?.body;
    let value: Value = serde_json::from_str(&body)
        .map_err(|err| Error::Parse(format!("itunes reviews: {err}")))?;
    let entries = match value.pointer("/feed/entry") {
        Some(Value::Array(rows)) => rows.clone(),
        Some(row @ Value::Object(_)) => vec![row.clone()],
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for entry in entries {
        let Some(rating) = label(&entry["im:rating"]).and_then(|s| s.parse::<u8>().ok()) else {
            continue;
        };
        out.push(Review {
            author: entry
                .pointer("/author/name")
                .and_then(label)
                .unwrap_or_else(|| "Unknown".into()),
            title: label(&entry["title"]),
            body: label(&entry["content"]).unwrap_or_default(),
            rating: Some(rating),
            version: label(&entry["im:version"]),
            updated: label(&entry["updated"]),
        });
        if out.len() as u32 >= limit {
            break;
        }
    }
    Ok(out)
}

fn app_from_itunes(row: &Value, country: &str) -> Option<AppRecord> {
    let id = row
        .get("trackId")
        .and_then(json_i64)
        .map(|n| n.to_string())
        .or_else(|| {
            row.get("trackId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })?;
    let name = row.get("trackName").and_then(Value::as_str)?.to_string();
    let mut app = AppRecord::new(Store::Ios, country, id, name);
    app.developer = row
        .get("artistName")
        .and_then(Value::as_str)
        .map(str::to_string);
    app.bundle_id = row
        .get("bundleId")
        .and_then(Value::as_str)
        .map(str::to_string);
    app.genre = row
        .get("primaryGenreName")
        .and_then(Value::as_str)
        .map(str::to_string);
    app.currency = row
        .get("currency")
        .and_then(Value::as_str)
        .map(str::to_string);
    app.version = row
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string);
    app.rating = row.get("averageUserRating").and_then(json_f64);
    app.rating_count = row.get("userRatingCount").and_then(json_i64).or_else(|| {
        row.get("userRatingCountForCurrentVersion")
            .and_then(json_i64)
    });
    if let Some(price) = row.get("price").and_then(json_f64) {
        app.price_cents = Some((price * 100.0).round() as i64);
    }
    app.icon_url = row
        .get("artworkUrl100")
        .and_then(Value::as_str)
        .map(str::to_string);
    app.store_url = row
        .get("trackViewUrl")
        .and_then(Value::as_str)
        .map(str::to_string);
    app.summary = row
        .get("description")
        .and_then(Value::as_str)
        .map(|s| truncate_chars(s, 320));
    app.updated_on = row
        .get("currentVersionReleaseDate")
        .and_then(Value::as_str)
        .map(str::to_string);
    app.screenshots = ["screenshotUrls", "ipadScreenshotUrls"]
        .iter()
        .find_map(|key| {
            let urls: Vec<String> = row
                .get(*key)
                .and_then(Value::as_array)?
                .iter()
                .filter_map(Value::as_str)
                .take(10)
                .map(str::to_string)
                .collect();
            (!urls.is_empty()).then_some(urls)
        })
        .unwrap_or_default();
    Some(app)
}

fn label(value: &Value) -> Option<String> {
    value
        .get("label")
        .and_then(Value::as_str)
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{HttpClient, MockRoute};

    fn client(contains: &str, body: &str) -> HttpClient {
        HttpClient::mock(
            vec![MockRoute {
                method: None,
                contains: contains.into(),
                responses: vec![(200, body.into())],
            }],
            2,
        )
    }

    #[tokio::test]
    async fn parses_search_and_lookup() {
        let body = r#"{"resultCount":1,"results":[{
            "trackId":111,"trackName":"Notes","artistName":"Apple","bundleId":"com.apple.notes",
            "averageUserRating":4.5,"userRatingCount":10,"price":0,"currency":"USD",
            "primaryGenreName":"Productivity","version":"2.0",
            "trackViewUrl":"https://apps.apple.com/us/app/notes/id111",
            "description":"A place for notes"
        }]}"#;
        let http = client("itunes.apple.com/search", body);
        let rows = search(&http, "us", "notes", 5).await.unwrap();
        assert_eq!(rows[0].app_id, "111");
        assert_eq!(rows[0].price_cents, Some(0));
        assert_eq!(rows[0].rating_count, Some(10));
        let http = client("itunes.apple.com/lookup", body);
        let app = lookup(&http, "us", "111").await.unwrap();
        assert_eq!(app.bundle_id.as_deref(), Some("com.apple.notes"));
    }

    #[tokio::test]
    async fn lookup_missing_is_not_found() {
        let http = client(
            "itunes.apple.com/lookup",
            r#"{"resultCount":0,"results":[]}"#,
        );
        let err = lookup(&http, "us", "1").await.unwrap_err();
        assert!(matches!(err, Error::NotFound(_)));
    }

    #[tokio::test]
    async fn parses_charts_and_reviews() {
        let charts_body = r#"{"feed":{"entry":[
            {"im:name":{"label":"One"},"im:artist":{"label":"A"},
             "id":{"label":"https://apps.apple.com/a","attributes":{"im:id":"9","im:bundleId":"com.a"}},
             "category":{"attributes":{"label":"Games"}}},
            {"im:name":{"label":"Two"},"im:artist":{"label":"B"},
             "id":{"label":"https://apps.apple.com/b","attributes":{"im:id":"8"}}}
        ]}}"#;
        let http = client(
            "itunes.apple.com/us/rss/topfreeapplications/limit=10/json",
            charts_body,
        );
        let genre = GenreChoice {
            apple: "apps",
            apple_id: None,
            google: "APPLICATION",
        };
        let rows = charts(&http, "us", ChartKind::TopFree, &genre, 10)
            .await
            .unwrap();
        assert_eq!(rows[0].rank, 1);
        assert_eq!(rows[1].app.app_id, "8");
        assert_eq!(rows[0].app.genre.as_deref(), Some("Games"));
        assert_eq!(rows[0].app.bundle_id.as_deref(), Some("com.a"));
        assert_eq!(
            rows[0].app.store_url.as_deref(),
            Some("https://apps.apple.com/a")
        );

        let reviews_body = r#"{"feed":{"entry":[
            {"author":{"name":{"label":"Ada"}},"title":{"label":"Good"},"content":{"label":"Yes"},
             "im:rating":{"label":"5"},"im:version":{"label":"1.2"},"updated":{"label":"2024-01-01T00:00:00-07:00"}},
            {"im:name":{"label":"App itself"}}
        ]}}"#;
        let http = client("customerreviews", reviews_body);
        let reviews = reviews(&http, "us", "9", 10).await.unwrap();
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].author, "Ada");
        assert_eq!(reviews[0].rating, Some(5));
    }

    #[tokio::test]
    async fn top_grossing_genre_chart_reads_the_app_store_rss_feed() {
        let body = r#"{"feed":{"entry":
            {"im:name":{"label":"Ledger"},"im:artist":{"label":"Fin"},
             "id":{"label":"https://apps.apple.com/l","attributes":{"im:id":"77"}}}
        }}"#;
        let http = client(
            "itunes.apple.com/ca/rss/topgrossingapplications/limit=5/genre=6015/json",
            body,
        );
        let genre = crate::types::resolve_genre(Some("finance")).unwrap();
        let rows = charts(&http, "ca", ChartKind::TopGrossing, &genre, 5)
            .await
            .expect("top-grossing finance chart should parse");
        assert_eq!(
            rows.len(),
            1,
            "a single-entry feed is an object, not an array"
        );
        assert_eq!(rows[0].app.app_id, "77");
        assert_eq!(rows[0].app.genre.as_deref(), Some("finance"));
    }
}
