use std::collections::{BTreeSet, HashMap};

use serde_json::{json, Value};

use crate::ads::{self, AdReport};
use crate::apple;
use crate::db::{Db, NewSnapshot};
use crate::error::{Error, Result};
use crate::estimate::{self, Estimate, EstimateInput};
use crate::google;
use crate::http::HttpClient;
use crate::types::{
    country_code, resolve_genre, validate_app_id, validate_label, validate_term, AppRecord,
    ChartEntry, ChartKind, Keyword, KeywordCheck, KeywordRank, RankedApp, RanksReport, ReviewPage,
    SnapshotReport, Store, WatchItem,
};
use crate::util::{days_between, now_rfc3339};

pub const IOS_RANK_SOURCE: &str = "itunes_search_api_proxy";
pub const IOS_RANK_CAVEAT: &str = "iOS rank is the position in the iTunes Search API, a public proxy for App Store search, not a rank measured on a device.";
pub const ANDROID_RANK_SOURCE: &str = "play_store_search_html";
pub const ANDROID_RANK_CAVEAT: &str = "Android rank is the order of apps in the public Play search HTML, which can differ from a signed-in device search.";

#[derive(Clone)]
pub struct Intel {
    pub db: Db,
    pub http: HttpClient,
}

impl Intel {
    pub fn open(path: &std::path::Path, http: HttpClient) -> Result<Self> {
        Ok(Self {
            db: Db::open(path)?,
            http,
        })
    }

    pub async fn search(
        &self,
        store: Store,
        country: &str,
        query: &str,
        limit: u32,
    ) -> Result<Vec<AppRecord>> {
        let country = country_code(country)?;
        let query = query.trim();
        if query.is_empty() {
            return Err(Error::Invalid("search query is empty".into()));
        }
        match store {
            Store::Ios => apple::search(&self.http, &country, query, limit).await,
            Store::Android => google::search(&self.http, &country, query, limit).await,
        }
    }

    pub async fn charts(
        &self,
        store: Store,
        country: &str,
        kind: ChartKind,
        genre: Option<&str>,
        limit: u32,
    ) -> Result<Vec<ChartEntry>> {
        let country = country_code(country)?;
        let genre = resolve_genre(genre)?;
        match store {
            Store::Ios => apple::charts(&self.http, &country, kind, &genre, limit).await,
            Store::Android => google::charts(&self.http, &country, kind, &genre, limit).await,
        }
    }

    pub async fn app(&self, store: Store, country: &str, app_id: &str) -> Result<AppRecord> {
        let country = country_code(country)?;
        let app_id = validate_app_id(store, app_id)?;
        let app = self.fetch_app(store, &country, &app_id).await?;
        self.db.upsert_cache(&app)?;
        Ok(app)
    }

    pub async fn reviews(
        &self,
        store: Store,
        country: &str,
        app_id: &str,
        limit: u32,
    ) -> Result<ReviewPage> {
        let country = country_code(country)?;
        let app_id = validate_app_id(store, app_id)?;
        let (source, caveat, reviews) = match store {
            Store::Ios => (
                "itunes_customer_reviews_rss",
                "Sorted by most recent. The public RSS page is a short slice, not the full history.",
                apple::reviews(&self.http, &country, &app_id, limit).await?,
            ),
            Store::Android => (
                "play_store_page_visible",
                "Only the reviews embedded in the public Play page. This is not the full review set.",
                google::reviews(&self.http, &country, &app_id, limit).await?,
            ),
        };
        Ok(ReviewPage {
            store,
            country,
            app_id,
            source: source.into(),
            caveat: caveat.into(),
            reviews,
        })
    }

    pub async fn estimate(&self, store: Store, country: &str, app_id: &str) -> Result<Estimate> {
        let country = country_code(country)?;
        let app_id = validate_app_id(store, app_id)?;
        let mut fetch_note = None;
        let app = match self.fetch_app(store, &country, &app_id).await {
            Ok(app) => {
                self.db.upsert_cache(&app)?;
                app
            }
            Err(err) => {
                fetch_note = Some(format!(
                    "live fetch failed ({err}); estimate used the local cache"
                ));
                self.db.get_cache(store, &app_id, &country)?.ok_or(err)?
            }
        };
        let snaps = self.db.recent_snapshots(store, &app_id, &country, 1)?;
        let snap = snaps.first();
        let now = now_rfc3339();
        let (velocity, window) = match (app.rating_count, snap) {
            (Some(current), Some(prev)) => match prev.rating_count {
                Some(previous) => match days_between(&prev.captured_at, &now) {
                    Some(days) if days >= 1.0 / 24.0 => {
                        (Some((current - previous) as f64 / days), Some(days))
                    }
                    _ => (None, None),
                },
                None => (None, None),
            },
            _ => (None, None),
        };
        let (chart_rank, chart_kind, grossing_rank) = chart_fields(snap);
        let install_bucket = app
            .install_bucket
            .clone()
            .or_else(|| snap.and_then(|s| s.install_bucket.clone()));
        let install_low = app.install_low.or_else(|| snap.and_then(|s| s.install_low));
        let install_high = app.install_high.or(snap.and_then(|s| s.install_high));
        let mut input = EstimateInput::bare(store, &country, &app_id);
        input.name = Some(app.name.clone());
        input.chart_rank = chart_rank;
        input.chart_kind = chart_kind;
        input.grossing_rank = grossing_rank;
        input.rating = app.rating;
        input.rating_count = app.rating_count;
        input.rating_velocity_per_day = velocity;
        input.velocity_window_days = window;
        input.install_bucket = install_bucket;
        input.install_low = install_low;
        input.install_high = install_high;
        input.price_cents = app.price_cents;
        input.currency = app.currency.clone();
        input.has_iap = app.has_iap;
        input.version = app.version.clone();
        let mut est = estimate::estimate(&input);
        let source = "Chart rank, when present, comes from the latest local snapshot; this command does not refetch charts.";
        est.modeled.notes.push(source.into());
        est.confidence.explanation.push(' ');
        est.confidence.explanation.push_str(source);
        if let Some(note) = fetch_note {
            est.modeled.notes.push(note.clone());
            est.confidence.explanation.push(' ');
            est.confidence.explanation.push_str(&note);
        }
        Ok(est)
    }

    pub async fn track_add(
        &self,
        store: Store,
        country: &str,
        app_id: &str,
        label: Option<String>,
    ) -> Result<Value> {
        let country = country_code(country)?;
        let app_id = validate_app_id(store, app_id)?;
        let label = validate_label(label)?;
        let created = self
            .db
            .track_add(store, &app_id, &country, label.as_deref())?;
        let fetch_error = match self.fetch_app(store, &country, &app_id).await {
            Ok(app) => {
                self.db.upsert_cache(&app)?;
                None
            }
            Err(err) => Some(err.to_string()),
        };
        Ok(json!({
            "store": store,
            "app_id": app_id,
            "country": country,
            "label": label,
            "created": created,
            "fetch_error": fetch_error,
        }))
    }

    pub fn track_remove(&self, store: Store, country: &str, app_id: &str) -> Result<Value> {
        let country = country_code(country)?;
        let app_id = validate_app_id(store, app_id)?;
        let removed = self.db.track_remove(store, &app_id, &country)?;
        Ok(json!({ "removed": removed, "store": store, "app_id": app_id, "country": country }))
    }

    pub fn watchlist(&self) -> Result<Vec<WatchItem>> {
        self.db.watchlist()
    }

    pub fn movers(&self) -> Result<Vec<WatchItem>> {
        let mut rows = self.db.watchlist()?;
        rows.sort_by(|a, b| match (a.rank_delta, b.rank_delta) {
            (Some(x), Some(y)) => y.cmp(&x).then(a.app_id.cmp(&b.app_id)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.app_id.cmp(&b.app_id),
        });
        Ok(rows)
    }

    pub fn ranks(&self) -> Result<RanksReport> {
        Ok(RanksReport {
            apps: self.db.watchlist()?,
            keywords: self.db.keywords()?,
            note:
                "rank_delta is previous rank minus current rank. Positive means the app moved up."
                    .into(),
        })
    }

    pub async fn keyword_add(
        &self,
        store: Store,
        country: &str,
        term: &str,
        app_id: &str,
    ) -> Result<Keyword> {
        let country = country_code(country)?;
        let app_id = validate_app_id(store, app_id)?;
        let term = validate_term(term)?;
        let id = self.db.keyword_add(store, &country, &term, &app_id)?;
        self.db
            .keyword_by_id(id)?
            .ok_or_else(|| Error::Db("keyword disappeared after insert".into()))
    }

    pub fn keyword_list(&self) -> Result<Vec<Keyword>> {
        self.db.keywords()
    }

    pub fn keyword_remove(&self, id: i64) -> Result<Value> {
        Ok(json!({ "removed": self.db.keyword_remove(id)?, "id": id }))
    }

    pub fn keyword_history(&self, id: i64, limit: u32) -> Result<Vec<KeywordRank>> {
        if self.db.keyword_by_id(id)?.is_none() {
            return Err(Error::NotFound(format!("keyword {id}")));
        }
        self.db.keyword_history(id, limit.clamp(1, 200))
    }

    pub async fn keyword_check(&self, id: Option<i64>) -> Result<Vec<KeywordCheck>> {
        let keywords = if let Some(id) = id {
            vec![self
                .db
                .keyword_by_id(id)?
                .ok_or_else(|| Error::NotFound(format!("keyword {id}")))?]
        } else {
            self.db.keywords()?
        };
        let mut out = Vec::new();
        for keyword in keywords {
            out.push(self.check_one(&keyword).await?);
        }
        Ok(out)
    }

    pub async fn snapshot(&self) -> Result<SnapshotReport> {
        let tracked = self.db.tracked()?;
        let keywords = self.db.keywords()?;
        let pairs: BTreeSet<(Store, String)> = tracked
            .iter()
            .map(|row| (row.store, row.country.clone()))
            .collect();
        let mut chart_jobs = Vec::new();
        for (store, country) in pairs {
            for kind in [
                ChartKind::TopFree,
                ChartKind::TopPaid,
                ChartKind::TopGrossing,
            ] {
                let intel = self.clone();
                let country = country.clone();
                chart_jobs.push(tokio::spawn(async move {
                    let result = intel.charts(store, &country, kind, None, 100).await;
                    (store, country, kind, result)
                }));
            }
        }
        let mut ranks: HashMap<(Store, String, String), Vec<(ChartKind, u32)>> = HashMap::new();
        let mut charts_fetched = 0u32;
        let mut errors = Vec::new();
        for job in chart_jobs {
            match job.await {
                Ok((store, country, kind, Ok(list))) => {
                    charts_fetched += 1;
                    for entry in list {
                        ranks
                            .entry((store, country.clone(), entry.app.app_id))
                            .or_default()
                            .push((kind, entry.rank));
                    }
                }
                Ok((store, country, kind, Err(err))) => {
                    push_error(
                        &mut errors,
                        format!("charts {store} {country} {kind}: {err}"),
                    );
                }
                Err(err) => push_error(&mut errors, format!("charts task: {err}")),
            }
        }
        let captured_at = now_rfc3339();
        let mut apps_ok = 0u32;
        let mut apps_failed = 0u32;
        let mut app_jobs = Vec::new();
        for row in tracked {
            let intel = self.clone();
            app_jobs.push(tokio::spawn(async move {
                let fetched = intel.fetch_app(row.store, &row.country, &row.app_id).await;
                (row, fetched)
            }));
        }
        for job in app_jobs {
            match job.await {
                Ok((row, Ok(app))) => {
                    if let Err(err) = self.db.upsert_cache(&app) {
                        apps_failed += 1;
                        push_error(
                            &mut errors,
                            format!("cache {} {}: {err}", row.store, row.app_id),
                        );
                        continue;
                    }
                    let found = ranks
                        .get(&(row.store, row.country.clone(), row.app_id.clone()))
                        .cloned()
                        .unwrap_or_default();
                    let snap = snapshot_from_app(&app, &found, &captured_at);
                    if let Err(err) = self.db.insert_snapshot(&snap) {
                        apps_failed += 1;
                        push_error(
                            &mut errors,
                            format!("snapshot {} {}: {err}", row.store, row.app_id),
                        );
                    } else {
                        apps_ok += 1;
                    }
                }
                Ok((row, Err(err))) => {
                    apps_failed += 1;
                    push_error(
                        &mut errors,
                        format!("app {} {} {}: {err}", row.store, row.country, row.app_id),
                    );
                }
                Err(err) => {
                    apps_failed += 1;
                    push_error(&mut errors, format!("app task: {err}"));
                }
            }
        }
        let mut keywords_ok = 0u32;
        let mut keywords_failed = 0u32;
        let mut keyword_jobs = Vec::new();
        for keyword in keywords {
            let intel = self.clone();
            keyword_jobs.push(tokio::spawn(async move {
                let result = intel.check_one(&keyword).await;
                (keyword.id, result)
            }));
        }
        for job in keyword_jobs {
            match job.await {
                Ok((_, Ok(_))) => keywords_ok += 1,
                Ok((id, Err(err))) => {
                    keywords_failed += 1;
                    push_error(&mut errors, format!("keyword {id}: {err}"));
                }
                Err(err) => {
                    keywords_failed += 1;
                    push_error(&mut errors, format!("keyword task: {err}"));
                }
            }
        }
        Ok(SnapshotReport {
            captured_at,
            apps_ok,
            apps_failed,
            keywords_ok,
            keywords_failed,
            charts_fetched,
            errors,
        })
    }

    pub async fn ads(&self, query: &str, country: &str) -> Result<AdReport> {
        ads::proxies(
            &self.http,
            &self.db,
            query,
            country,
            ads::token_from_env().as_deref(),
        )
        .await
    }

    async fn fetch_app(&self, store: Store, country: &str, app_id: &str) -> Result<AppRecord> {
        match store {
            Store::Ios => apple::lookup(&self.http, country, app_id).await,
            Store::Android => google::lookup(&self.http, country, app_id).await,
        }
    }

    async fn check_one(&self, keyword: &Keyword) -> Result<KeywordCheck> {
        let previous = self
            .db
            .keyword_history(keyword.id, 1)?
            .into_iter()
            .next_back()
            .and_then(|row| row.rank);
        let results = self
            .search(keyword.store, &keyword.country, &keyword.term, 50)
            .await?;
        let rank = results
            .iter()
            .position(|app| app.app_id == keyword.app_id)
            .map(|index| index as u32 + 1);
        let top = results
            .iter()
            .take(10)
            .enumerate()
            .map(|(index, app)| RankedApp {
                rank: index as u32 + 1,
                app_id: app.app_id.clone(),
                name: app.name.clone(),
            })
            .collect::<Vec<_>>();
        let (rank_source, caveat) = match keyword.store {
            Store::Ios => (IOS_RANK_SOURCE, IOS_RANK_CAVEAT),
            Store::Android => (ANDROID_RANK_SOURCE, ANDROID_RANK_CAVEAT),
        };
        let captured_at = now_rfc3339();
        self.db.insert_keyword_rank(
            keyword.id,
            &captured_at,
            rank.map(i64::from),
            results.len() as i64,
            rank_source,
            &top,
        )?;
        let rank_delta = match (previous, rank) {
            (Some(prev), Some(current)) => Some(prev - i64::from(current)),
            _ => None,
        };
        Ok(KeywordCheck {
            keyword_id: keyword.id,
            store: keyword.store,
            country: keyword.country.clone(),
            term: keyword.term.clone(),
            app_id: keyword.app_id.clone(),
            rank,
            result_count: results.len() as u32,
            rank_source: rank_source.into(),
            caveat: caveat.into(),
            top,
            previous_rank: previous,
            rank_delta,
        })
    }
}

fn chart_fields(
    snap: Option<&crate::db::SnapshotView>,
) -> (Option<u32>, Option<ChartKind>, Option<u32>) {
    let Some(snap) = snap else {
        return (None, None, None);
    };
    let mut free = None;
    let mut paid = None;
    let mut grossing = None;
    if let Some(raw) = &snap.charts_json {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
            free = json_u32(map.get("top-free"));
            paid = json_u32(map.get("top-paid"));
            grossing = json_u32(map.get("top-grossing"));
        }
    }
    let (chart_rank, chart_kind) = if let Some(rank) = free {
        (Some(rank), Some(ChartKind::TopFree))
    } else if let Some(rank) = paid {
        (Some(rank), Some(ChartKind::TopPaid))
    } else if snap.chart_kind != Some(ChartKind::TopGrossing) {
        (
            snap.chart_rank.and_then(|n| u32::try_from(n).ok()),
            snap.chart_kind,
        )
    } else {
        (None, None)
    };
    if grossing.is_none() && snap.chart_kind == Some(ChartKind::TopGrossing) {
        grossing = snap.chart_rank.and_then(|n| u32::try_from(n).ok());
    }
    (chart_rank, chart_kind, grossing)
}

fn json_u32(value: Option<&Value>) -> Option<u32> {
    value
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

fn snapshot_from_app(
    app: &AppRecord,
    found: &[(ChartKind, u32)],
    captured_at: &str,
) -> NewSnapshot {
    let mut map = serde_json::Map::new();
    for (kind, rank) in found {
        map.insert(kind.as_str().to_string(), json!(rank));
    }
    let primary = [
        ChartKind::TopFree,
        ChartKind::TopPaid,
        ChartKind::TopGrossing,
    ]
    .into_iter()
    .find_map(|kind| {
        found
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, rank)| (kind, *rank))
    });
    NewSnapshot {
        store: app.store,
        app_id: app.app_id.clone(),
        country: app.country.clone(),
        captured_at: captured_at.to_string(),
        chart_kind: primary.map(|(kind, _)| kind),
        chart_rank: primary.map(|(_, rank)| i64::from(rank)),
        charts_json: if map.is_empty() {
            None
        } else {
            Some(Value::Object(map).to_string())
        },
        rating: app.rating,
        rating_count: app.rating_count,
        price_cents: app.price_cents,
        currency: app.currency.clone(),
        version: app.version.clone(),
        install_bucket: app.install_bucket.clone(),
        has_iap: app.has_iap,
    }
}

fn push_error(errors: &mut Vec<String>, message: String) {
    if errors.len() < 40 {
        errors.push(message);
    } else if errors.len() == 40 {
        errors.push("further errors omitted".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewSnapshot;
    use crate::http::MockRoute;
    use std::path::PathBuf;

    fn tmp() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "app-intel-intel-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        path
    }

    fn itunes(id: &str, name: &str, ratings: i64) -> String {
        format!(
            r#"{{"resultCount":1,"results":[{{"trackId":{id},"trackName":"{name}","artistName":"Dev","price":0,"currency":"USD","userRatingCount":{ratings},"averageUserRating":4.5,"version":"1.0"}}]}}"#
        )
    }

    #[tokio::test]
    async fn keyword_rank_uses_search_position_and_records_delta() {
        let first = r#"{"resultCount":2,"results":[
            {"trackId":1,"trackName":"Other","price":0,"currency":"USD"},
            {"trackId":111,"trackName":"Notes","price":0,"currency":"USD"}
        ]}"#;
        let second = r#"{"resultCount":2,"results":[
            {"trackId":111,"trackName":"Notes","price":0,"currency":"USD"},
            {"trackId":1,"trackName":"Other","price":0,"currency":"USD"}
        ]}"#;
        let http = HttpClient::mock(
            vec![MockRoute {
                method: None,
                contains: "itunes.apple.com/search".into(),
                responses: vec![(200, first.into()), (200, second.into())],
            }],
            2,
        );
        let intel = Intel::open(&tmp(), http).unwrap();
        let keyword = intel
            .keyword_add(Store::Ios, "us", "notes", "111")
            .await
            .unwrap();
        let first = intel.keyword_check(Some(keyword.id)).await.unwrap();
        assert_eq!(first[0].rank, Some(2));
        assert_eq!(first[0].rank_source, IOS_RANK_SOURCE);
        assert!(first[0].caveat.contains("not a rank measured"));
        let second = intel.keyword_check(Some(keyword.id)).await.unwrap();
        assert_eq!(second[0].rank, Some(1));
        assert_eq!(second[0].rank_delta, Some(1));
        let history = intel.keyword_history(keyword.id, 10).unwrap();
        assert_eq!(history.len(), 2);
    }

    #[tokio::test]
    async fn estimate_reads_chart_rank_and_rating_velocity_from_sqlite() {
        let http = HttpClient::mock(
            vec![MockRoute {
                method: None,
                contains: "itunes.apple.com/lookup".into(),
                responses: vec![(200, itunes("111", "Notes", 300))],
            }],
            2,
        );
        let intel = Intel::open(&tmp(), http).unwrap();
        intel.db.track_add(Store::Ios, "111", "us", None).unwrap();
        intel
            .db
            .insert_snapshot(&NewSnapshot {
                store: Store::Ios,
                app_id: "111".into(),
                country: "us".into(),
                captured_at: "2024-01-01T00:00:00.000Z".into(),
                chart_kind: Some(ChartKind::TopFree),
                chart_rank: Some(10),
                charts_json: Some(r#"{"top-free":10,"top-grossing":4}"#.into()),
                rating: Some(4.2),
                rating_count: Some(100),
                price_cents: Some(0),
                currency: Some("USD".into()),
                version: Some("1.0".into()),
                install_bucket: None,
                has_iap: Some(false),
            })
            .unwrap();
        let est = intel.estimate(Store::Ios, "us", "111").await.unwrap();
        assert!(est.observed.rating_velocity_per_day.unwrap() > 0.0);
        assert_eq!(est.observed.chart_rank, Some(10));
        assert_eq!(est.observed.grossing_rank, Some(4));
        assert!(est.modeled.daily_downloads.is_some());
        assert_eq!(est.modeled.revenue_basis, "grossing_rank_curve");
        assert!(est.confidence.inputs_used.iter().any(|s| s == "chart_rank"));
        assert!(est
            .confidence
            .inputs_used
            .iter()
            .any(|s| s == "rating_velocity"));
        assert!(est.confidence.explanation.contains("local snapshot"));
    }

    #[tokio::test]
    async fn snapshot_stores_rank_for_a_tracked_app() {
        let lookup = itunes("111", "Notes", 10);
        let chart = play_like_apple_chart();
        let http = HttpClient::mock(
            vec![
                MockRoute {
                    method: None,
                    contains: "itunes.apple.com/lookup".into(),
                    responses: vec![(200, lookup)],
                },
                MockRoute {
                    method: None,
                    contains: "rss.marketingtools.apple.com".into(),
                    responses: vec![(200, chart)],
                },
            ],
            4,
        );
        let intel = Intel::open(&tmp(), http).unwrap();
        intel
            .track_add(Store::Ios, "us", "111", Some("Notes".into()))
            .await
            .unwrap();
        let report = intel.snapshot().await.unwrap();
        assert_eq!(report.apps_ok, 1);
        assert_eq!(report.charts_fetched, 3);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let watch = intel.watchlist().unwrap();
        assert_eq!(watch[0].chart_rank, Some(2));
        assert_eq!(watch[0].name.as_deref(), Some("Notes"));
        assert!(watch[0].charts.is_some());
    }

    fn play_like_apple_chart() -> String {
        r#"{"feed":{"results":[
            {"id":"1","name":"Other","artistName":"A"},
            {"id":"111","name":"Notes","artistName":"Dev"}
        ]}}"#
            .into()
    }
}
