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

pub async fn charts(
    http: &HttpClient,
    country: &str,
    kind: ChartKind,
    genre: &GenreChoice,
    limit: u32,
) -> Result<Vec<ChartEntry>> {
    let limit = cap_limit(limit, 100)?;
    let url = format!(
        "https://rss.marketingtools.apple.com/api/v2/{country}/apps/{}/{limit}/{}.json",
        kind.as_str(),
        genre.apple
    );
    let body = http.get(&url).await?.body;
    let value: Value =
        serde_json::from_str(&body).map_err(|err| Error::Parse(format!("apple charts: {err}")))?;
    let results = value
        .pointer("/feed/results")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Parse("apple chart feed has no results".into()))?;
    let mut out = Vec::new();
    for (index, row) in results.iter().enumerate() {
        let Some(id) = row.get("id").and_then(Value::as_str) else {
            continue;
        };
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_string();
        let mut app = AppRecord::new(Store::Ios, country, id, name);
        app.developer = row
            .get("artistName")
            .and_then(Value::as_str)
            .map(str::to_string);
        app.icon_url = row
            .get("artworkUrl100")
            .and_then(Value::as_str)
            .map(str::to_string);
        app.store_url = row.get("url").and_then(Value::as_str).map(str::to_string);
        app.genre = row
            .get("genres")
            .and_then(Value::as_array)
            .and_then(|g| g.first())
            .and_then(|g| g.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if genre.apple != "apps" {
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
        let charts_body = r#"{"feed":{"title":"Top Free Apps","country":"us","results":[
            {"id":"9","name":"One","artistName":"A","url":"https://apps.apple.com/a","genres":[{"name":"Games"}]},
            {"id":"8","name":"Two","artistName":"B","genres":[]}
        ]}}"#;
        let http = client("rss.marketingtools.apple.com", charts_body);
        let genre = GenreChoice {
            apple: "apps",
            google: "APPLICATION",
        };
        let rows = charts(&http, "us", ChartKind::TopFree, &genre, 10)
            .await
            .unwrap();
        assert_eq!(rows[0].rank, 1);
        assert_eq!(rows[1].app.app_id, "8");
        assert_eq!(rows[0].app.genre.as_deref(), Some("Games"));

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
}
