use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;
use serde_json::{json, Value};

use crate::ads::{self, AdReport};
use crate::apple;
use crate::db::{Db, NewSnapshot};
use crate::error::{Error, Result};
use crate::estimate::{self, CountBand, Estimate, EstimateInput, MoneyBand};
use crate::google;
use crate::http::HttpClient;
use crate::niche::{self, ChartIndex, NicheReport, TermMatch};
use crate::types::{
    country_code, genre_keys, resolve_genre, validate_app_id, validate_label, validate_term,
    AppRecord, ChartEntry, ChartKind, Keyword, KeywordCheck, KeywordRank, RankedApp, RanksReport,
    ReviewPage, SnapshotReport, Store, WatchItem,
};
use crate::util::{days_between, now_rfc3339, utc_day};
use crate::whop::{self, TrendReport};

/// How long a built chart index is reused before the charts are read again.
const INDEX_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const INDEX_DEPTH: u32 = 100;
/// How far back a saved grossing rank still counts as "last seen".
const SIGHTING_DAYS: i64 = 90;

#[derive(Debug, Serialize)]
pub struct ChartSnapshotReport {
    pub day: String,
    pub charts_saved: usize,
    pub ranks_saved: usize,
    pub errors: Vec<String>,
}

type IndexCache = Arc<Mutex<HashMap<(Store, String), (Instant, Arc<ChartIndex>)>>>;
/// Whop recomputes the report about once a day; ten minutes keeps the page
/// and agents from asking for the same 2000 rows again and again.
const WHOP_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);
type WhopCache = Arc<Mutex<HashMap<String, (Instant, Arc<whop::Page>)>>>;

pub const IOS_RANK_SOURCE: &str = "itunes_search_api_proxy";
pub const IOS_RANK_CAVEAT: &str = "iOS rank is the position in the iTunes Search API, a public proxy for App Store search, not a rank measured on a device.";
pub const ANDROID_RANK_SOURCE: &str = "play_store_search_html";
pub const ANDROID_RANK_CAVEAT: &str = "Android rank is the order of apps in the public Play search HTML, which can differ from a signed-in device search.";

#[derive(Clone)]
pub struct Intel {
    pub db: Db,
    pub http: HttpClient,
    index: IndexCache,
    whop: WhopCache,
}

impl Intel {
    pub fn open(path: &std::path::Path, http: HttpClient) -> Result<Self> {
        Ok(Self {
            db: Db::open(path)?,
            http,
            index: Arc::default(),
            whop: Arc::default(),
        })
    }

    /// The overall charts plus every genre's charts for one store and
    /// country, read to depth 100 and kept for 30 minutes. A genre that fails
    /// is listed in `errors`; the rest still count.
    pub async fn chart_index(&self, store: Store, country: &str) -> Result<Arc<ChartIndex>> {
        let country = country_code(country)?;
        let key = (store, country.clone());
        if let Some((at, index)) = self
            .index
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            if at.elapsed() < INDEX_TTL {
                return Ok(index.clone());
            }
        }
        // Every genre needs the overall charts for its modeled bands; read
        // them once here instead of once per genre.
        let mut shared = Charts::new();
        for kind in CHART_KINDS {
            if let Ok(rows) = self.charts(store, &country, kind, None, INDEX_DEPTH).await {
                shared.insert(kind, rows);
            }
        }
        let shared = Arc::new(shared);
        let mut jobs = Vec::new();
        for genre in std::iter::once("apps").chain(genre_keys()) {
            let intel = self.clone();
            let country = country.clone();
            let shared = shared.clone();
            jobs.push(tokio::spawn(async move {
                let report = intel
                    .explore_with(store, &country, Some(genre), INDEX_DEPTH, Some(shared))
                    .await;
                (genre, report)
            }));
        }
        let mut overall = None;
        let mut genres = Vec::new();
        let mut errors = Vec::new();
        for job in jobs {
            match job.await {
                Ok((genre, Ok(report))) => {
                    errors.extend(report.errors.iter().map(|e| format!("{genre}: {e}")));
                    if genre == "apps" {
                        overall = Some(report);
                    } else {
                        genres.push(report);
                    }
                }
                Ok((genre, Err(err))) => errors.push(format!("{genre}: {err}")),
                Err(err) => errors.push(format!("chart task: {err}")),
            }
        }
        if overall.is_none() && genres.is_empty() {
            return Err(Error::Http(format!(
                "every chart failed: {}",
                errors.join("; ")
            )));
        }
        // Every read also saves the day's grossing ranks, so an app that later
        // falls off a chart still shows where it last ranked.
        let day = utc_day(0);
        for report in overall.iter().chain(&genres) {
            let rows: Vec<(u32, &str)> = report
                .rows
                .iter()
                .filter_map(|r| r.grossing_rank.map(|k| (k, r.app.app_id.as_str())))
                .collect();
            if rows.is_empty() {
                continue;
            }
            if let Err(err) = self
                .db
                .record_grossing(store, &country, &report.genre, &day, &rows)
            {
                errors.push(format!("saving the {} grossing chart: {err}", report.genre));
            }
        }
        let index = Arc::new(ChartIndex {
            store,
            country,
            depth: INDEX_DEPTH,
            overall,
            genres,
            errors,
            built_at: now_rfc3339(),
        });
        self.index
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (Instant::now(), index.clone()));
        Ok(index)
    }

    pub async fn niches(
        &self,
        store: Store,
        country: &str,
        sort: &str,
        genres: &[String],
        examples: usize,
        standouts: usize,
    ) -> Result<NicheReport> {
        let index = self.chart_index(store, country).await?;
        niche::niches(&index, sort, genres, examples, standouts)
    }

    /// Search the store for each term and place the results on the charts.
    pub async fn trend_apps(
        &self,
        store: Store,
        country: &str,
        terms: &[String],
        limit: usize,
    ) -> Result<Vec<TermMatch>> {
        let terms: Vec<&str> = terms
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .collect();
        if terms.is_empty() {
            return Err(Error::Invalid("give at least one term".into()));
        }
        if terms.len() > 10 {
            return Err(Error::Invalid("at most 10 terms per call".into()));
        }
        let index = self.chart_index(store, country).await?;
        let (since, week) = (utc_day(SIGHTING_DAYS), utc_day(7));
        let mut out = Vec::new();
        for term in terms {
            let results = self.search(store, &index.country, term, 25).await?;
            let mut found = niche::match_term(&index, term, &results, limit);
            let ids: Vec<&str> = found.apps.iter().map(|a| a.app_id.as_str()).collect();
            let seen = self.db.grossing_sightings(store, &ids, &since)?;
            niche::attach_sightings(&mut found.apps, &index.country, &seen, &week);
            out.push(found);
        }
        Ok(out)
    }

    /// Save today's top grossing charts, overall and for every genre, for
    /// each store and country. Meant to run once a day: an app that falls off
    /// a chart then shows where it last ranked.
    pub async fn chart_snapshot(
        &self,
        stores: &[Store],
        countries: &[String],
    ) -> Result<ChartSnapshotReport> {
        let countries = countries
            .iter()
            .map(|c| country_code(c))
            .collect::<Result<Vec<_>>>()?;
        let day = utc_day(0);
        let mut report = ChartSnapshotReport {
            day: day.clone(),
            charts_saved: 0,
            ranks_saved: 0,
            errors: Vec::new(),
        };
        for &store in stores {
            for country in &countries {
                let mut jobs = Vec::new();
                for genre in std::iter::once("apps").chain(genre_keys()) {
                    let intel = self.clone();
                    let country = country.clone();
                    jobs.push(tokio::spawn(async move {
                        let rows = intel
                            .charts(
                                store,
                                &country,
                                ChartKind::TopGrossing,
                                Some(genre),
                                INDEX_DEPTH,
                            )
                            .await;
                        (genre, rows)
                    }));
                }
                for job in jobs {
                    let (genre, rows) = match job.await {
                        Ok(done) => done,
                        Err(err) => {
                            report.errors.push(format!("chart task: {err}"));
                            continue;
                        }
                    };
                    let rows = match rows {
                        Ok(rows) if !rows.is_empty() => rows,
                        Ok(_) => {
                            report
                                .errors
                                .push(format!("{store} {country} {genre}: empty chart"));
                            continue;
                        }
                        Err(err) => {
                            report
                                .errors
                                .push(format!("{store} {country} {genre}: {err}"));
                            continue;
                        }
                    };
                    let pairs: Vec<(u32, &str)> = rows
                        .iter()
                        .map(|e| (e.rank, e.app.app_id.as_str()))
                        .collect();
                    match self.db.record_grossing(store, country, genre, &day, &pairs) {
                        Ok(n) => {
                            report.charts_saved += 1;
                            report.ranks_saved += n;
                        }
                        Err(err) => report
                            .errors
                            .push(format!("{store} {country} {genre}: {err}")),
                    }
                }
            }
        }
        Ok(report)
    }

    /// Whop's public platform trends, filtered and sorted. No API key is sent.
    pub async fn whop_trends(
        &self,
        breakdown: whop::Breakdown,
        window: Option<&str>,
        business_type: Option<&str>,
        filter: &whop::Filter<'_>,
    ) -> Result<TrendReport> {
        let window = whop::window(window)?;
        let business_type = whop::business_type(business_type)?;
        let key = format!(
            "{}|{window}|{}",
            breakdown.key(),
            business_type.unwrap_or("")
        );
        let cached = self
            .whop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .filter(|(at, _)| at.elapsed() < WHOP_TTL)
            .map(|(_, page)| page.clone());
        let page = match cached {
            Some(page) => page,
            None => {
                let page = Arc::new(
                    whop::fetch(
                        &self.http,
                        breakdown,
                        window,
                        business_type,
                        2,
                        std::time::Duration::from_secs(4),
                    )
                    .await?,
                );
                self.whop
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, (Instant::now(), page.clone()));
                page
            }
        };
        let (trends, rows_matching) = whop::rank(&page.trends, filter)?;
        let mut notes = vec![
            "Whop public platform trends: sums over every Whop business, not one seller. Whop leaves out rows too small to publish.".to_string(),
            format!("growth_pct compares {window} with the {window} before it."),
        ];
        if let Some(kind) = business_type {
            notes.push(format!("Only businesses whose model is {kind}."));
        }
        if page.next.is_some() {
            notes.push("Only the largest 2000 rows were read; smaller ones were not.".into());
        }
        Ok(TrendReport {
            source: whop::TRENDS_URL,
            breakdown,
            business_type,
            window,
            window_from: page.window_from.clone(),
            window_to: page.window_to.clone(),
            data_as_of: page.data_as_of.clone(),
            rows_read: page.trends.len(),
            rows_matching,
            sort: filter.sort.to_string(),
            trends,
            notes,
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

    /// Grossing, free and paid charts for one store, country and genre,
    /// merged per app. Modeled bands come from the app's overall ranks,
    /// because the curves are fitted to overall charts: #1 in Weather is not
    /// #1 overall. A chart that fails is reported in `errors`; the others
    /// still show.
    pub async fn explore(
        &self,
        store: Store,
        country: &str,
        genre: Option<&str>,
        depth: u32,
    ) -> Result<ExploreReport> {
        self.explore_with(store, country, genre, depth, None).await
    }

    /// `overall`: the all-apps charts at this store, country and depth, when
    /// the caller has already read them.
    async fn explore_with(
        &self,
        store: Store,
        country: &str,
        genre: Option<&str>,
        depth: u32,
        overall: Option<Arc<Charts>>,
    ) -> Result<ExploreReport> {
        let country = country_code(country)?;
        let genre_choice = resolve_genre(genre)?;
        let top_level = is_top_level(store, genre_choice.apple);
        let read_overall = !top_level && overall.is_none();
        let mut jobs = Vec::new();
        for (is_overall, kind) in CHART_KINDS.iter().map(|k| (false, *k)).chain(
            CHART_KINDS
                .iter()
                .map(|k| (true, *k))
                .filter(|_| read_overall),
        ) {
            let intel = self.clone();
            let country = country.clone();
            let genre = if is_overall {
                None
            } else {
                genre.map(str::to_string)
            };
            jobs.push(tokio::spawn(async move {
                let result = intel
                    .charts(store, &country, kind, genre.as_deref(), depth)
                    .await;
                (is_overall, kind, result)
            }));
        }
        let mut charts = Charts::new();
        let mut overall_read = Charts::new();
        let mut errors = Vec::new();
        for job in jobs {
            match job.await {
                Ok((false, kind, Ok(rows))) => {
                    charts.insert(kind, rows);
                }
                Ok((true, kind, Ok(rows))) => {
                    overall_read.insert(kind, rows);
                }
                Ok((false, kind, Err(err))) => errors.push(format!("{kind}: {err}")),
                Ok((true, kind, Err(err))) => errors.push(format!(
                    "overall {kind}: {err}; apps of this genre get no modeled band from it"
                )),
                Err(err) => errors.push(format!("chart task: {err}")),
            }
        }
        if charts.is_empty() {
            return Err(Error::Http(format!(
                "every chart failed: {}",
                errors.join("; ")
            )));
        }
        if store == Store::Ios {
            let ids: Vec<String> = charts
                .values()
                .flatten()
                .map(|entry| entry.app.app_id.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            match apple::lookup_many(&self.http, &country, &ids).await {
                Ok(details) => {
                    let by_id: HashMap<String, AppRecord> = details
                        .into_iter()
                        .map(|app| (app.app_id.clone(), app))
                        .collect();
                    for entry in charts.values_mut().flatten() {
                        if let Some(detail) = by_id.get(&entry.app.app_id) {
                            fill_from_lookup(&mut entry.app, detail);
                        }
                    }
                }
                Err(err) => errors.push(format!("app details: {err}")),
            }
        }
        let tracked: BTreeSet<String> = self
            .db
            .tracked()?
            .into_iter()
            .filter(|row| row.store == store && row.country == country)
            .map(|row| row.app_id)
            .collect();
        let overall: &Charts = if top_level {
            &charts
        } else {
            overall.as_deref().unwrap_or(&overall_read)
        };
        let rows = merge_explore(store, &country, &charts, overall, &tracked);
        let (revenue_floor, downloads_floor) = floors(store, &country, overall);
        Ok(ExploreReport {
            store,
            country,
            genre: genre_choice.apple.to_string(),
            depth,
            top_level,
            revenue_floor,
            downloads_floor,
            rows,
            errors,
        })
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

type Charts = HashMap<ChartKind, Vec<ChartEntry>>;

const CHART_KINDS: [ChartKind; 3] = [
    ChartKind::TopGrossing,
    ChartKind::TopFree,
    ChartKind::TopPaid,
];

/// The all-apps charts are top-level. So is Google Play's games chart,
/// because Play's all-apps chart leaves games out.
pub fn is_top_level(store: Store, genre: &str) -> bool {
    genre == "apps" || (store == Store::Android && genre == "games")
}

#[derive(Debug, Clone, Serialize)]
pub struct ExploreRow {
    pub app: AppRecord,
    /// Ranks on this view's charts (the genre's, in a genre view).
    pub grossing_rank: Option<u32>,
    pub free_rank: Option<u32>,
    pub paid_rank: Option<u32>,
    /// Ranks on the top-level charts, which the modeled bands come from.
    pub overall_grossing_rank: Option<u32>,
    pub overall_free_rank: Option<u32>,
    pub overall_paid_rank: Option<u32>,
    pub revenue_usd_per_day: Option<MoneyBand>,
    pub downloads_per_day: Option<CountBand>,
    pub confidence: u32,
    pub confidence_label: String,
    pub tracked: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExploreReport {
    pub store: Store,
    pub country: String,
    pub genre: String,
    /// How deep each chart was read. An app missing from a chart ranks below this.
    pub depth: u32,
    /// True when this view's charts are the top-level ones, so its ranks and
    /// the overall ranks are the same.
    pub top_level: bool,
    /// The last app on the overall grossing chart: an app off that chart
    /// earns less than this.
    pub revenue_floor: Option<ChartFloor>,
    /// The last app on the overall free chart.
    pub downloads_floor: Option<ChartFloor>,
    pub rows: Vec<ExploreRow>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChartFloor {
    pub rank: u32,
    pub name: String,
    /// Modeled mid: US dollars a day for revenue, installs a day for downloads.
    pub per_day: f64,
}

fn floors(
    store: Store,
    country: &str,
    overall: &Charts,
) -> (Option<ChartFloor>, Option<ChartFloor>) {
    let last = |kind| {
        overall
            .get(&kind)
            .and_then(|rows: &Vec<ChartEntry>| rows.iter().max_by_key(|e| e.rank))
    };
    let revenue = last(ChartKind::TopGrossing).and_then(|entry| {
        let mut input = EstimateInput::bare(store, country, &entry.app.app_id);
        input.grossing_rank = Some(entry.rank);
        let band = estimate::estimate(&input).modeled.daily_revenue_usd?;
        Some(ChartFloor {
            rank: entry.rank,
            name: entry.app.name.clone(),
            per_day: band.mid,
        })
    });
    let downloads = last(ChartKind::TopFree).and_then(|entry| {
        let mut input = EstimateInput::bare(store, country, &entry.app.app_id);
        input.chart_rank = Some(entry.rank);
        input.chart_kind = Some(ChartKind::TopFree);
        let band = estimate::estimate(&input).modeled.daily_downloads?;
        Some(ChartFloor {
            rank: entry.rank,
            name: entry.app.name.clone(),
            per_day: band.mid as f64,
        })
    });
    (revenue, downloads)
}

/// Chart feeds carry rank and identity; the lookup adds what they leave out.
fn fill_from_lookup(app: &mut AppRecord, detail: &AppRecord) {
    if app.screenshots.is_empty() {
        app.screenshots = detail.screenshots.clone();
    }
    app.rating = app.rating.or(detail.rating);
    app.rating_count = app.rating_count.or(detail.rating_count);
    app.genre = app.genre.take().or_else(|| detail.genre.clone());
    app.developer = app.developer.take().or_else(|| detail.developer.clone());
    app.version = app.version.take().or_else(|| detail.version.clone());
    app.summary = app.summary.take().or_else(|| detail.summary.clone());
    if app.price_cents.is_none() {
        app.price_cents = detail.price_cents;
        app.currency = detail.currency.clone();
    }
}

/// Merge charts per app id, ordered grossing first, then free, then paid.
/// Ranks shown are the view's own; the modeled bands use the app's ranks on
/// `overall`, the top-level charts (the same map when the view is top-level).
fn merge_explore(
    store: Store,
    country: &str,
    charts: &Charts,
    overall: &Charts,
    tracked: &BTreeSet<String>,
) -> Vec<ExploreRow> {
    let index = |charts: &Charts| {
        let mut ranks: HashMap<(String, ChartKind), u32> = HashMap::new();
        for (kind, rows) in charts {
            for entry in rows {
                ranks.insert((entry.app.app_id.clone(), *kind), entry.rank);
            }
        }
        ranks
    };
    let own = index(charts);
    let top = index(overall);
    let mut order: Vec<String> = Vec::new();
    let mut apps: HashMap<String, AppRecord> = HashMap::new();
    for kind in CHART_KINDS {
        for entry in charts.get(&kind).into_iter().flatten() {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                apps.entry(entry.app.app_id.clone())
            {
                order.push(slot.key().clone());
                slot.insert(entry.app.clone());
            }
        }
    }
    order
        .into_iter()
        .filter_map(|id| {
            let app = apps.remove(&id)?;
            let rank = |ranks: &HashMap<(String, ChartKind), u32>, kind| {
                ranks.get(&(id.clone(), kind)).copied()
            };
            let overall_grossing_rank = rank(&top, ChartKind::TopGrossing);
            let overall_free_rank = rank(&top, ChartKind::TopFree);
            let overall_paid_rank = rank(&top, ChartKind::TopPaid);
            let mut input = EstimateInput::bare(store, country, &id);
            input.name = Some(app.name.clone());
            input.grossing_rank = overall_grossing_rank;
            (input.chart_rank, input.chart_kind) = match (overall_free_rank, overall_paid_rank) {
                (Some(rank), _) => (Some(rank), Some(ChartKind::TopFree)),
                (None, Some(rank)) => (Some(rank), Some(ChartKind::TopPaid)),
                (None, None) => (None, None),
            };
            input.price_cents = app.price_cents;
            input.currency = app.currency.clone();
            input.rating = app.rating;
            input.rating_count = app.rating_count;
            let est = estimate::estimate(&input);
            Some(ExploreRow {
                tracked: tracked.contains(&id),
                grossing_rank: rank(&own, ChartKind::TopGrossing),
                free_rank: rank(&own, ChartKind::TopFree),
                paid_rank: rank(&own, ChartKind::TopPaid),
                overall_grossing_rank,
                overall_free_rank,
                overall_paid_rank,
                revenue_usd_per_day: est.modeled.daily_revenue_usd,
                downloads_per_day: est.modeled.daily_downloads,
                confidence: est.confidence.score,
                confidence_label: est.confidence.label,
                app,
            })
        })
        .collect()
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
                    contains: "itunes.apple.com/us/rss/top".into(),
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
        r#"{"feed":{"entry":[
            {"im:name":{"label":"Other"},"im:artist":{"label":"A"},"id":{"attributes":{"im:id":"1"}}},
            {"im:name":{"label":"Notes"},"im:artist":{"label":"Dev"},"id":{"attributes":{"im:id":"111"}}}
        ]}}"#
            .into()
    }

    fn entry(id: &str, rank: u32) -> ChartEntry {
        ChartEntry {
            rank,
            app: AppRecord::new(Store::Ios, "us", id, id.to_uppercase()),
        }
    }

    #[test]
    fn a_genre_view_models_from_overall_ranks() {
        let mut genre = HashMap::new();
        genre.insert(ChartKind::TopGrossing, vec![entry("a", 1), entry("b", 2)]);
        genre.insert(ChartKind::TopFree, vec![entry("c", 1)]);
        let mut overall = HashMap::new();
        overall.insert(ChartKind::TopGrossing, vec![entry("x", 1), entry("a", 40)]);
        overall.insert(ChartKind::TopFree, vec![entry("y", 1)]);
        let rows = merge_explore(Store::Ios, "us", &genre, &overall, &BTreeSet::new());
        let a = &rows[0];
        assert_eq!(
            (a.grossing_rank, a.overall_grossing_rank),
            (Some(1), Some(40))
        );
        let mut at40 = EstimateInput::bare(Store::Ios, "us", "a");
        at40.grossing_rank = Some(40);
        assert_eq!(
            a.revenue_usd_per_day.map(|b| b.mid),
            estimate::estimate(&at40)
                .modeled
                .daily_revenue_usd
                .map(|b| b.mid),
            "#1 in the genre is modeled as #40 overall"
        );
        assert!(
            rows[1].revenue_usd_per_day.is_none(),
            "#2 in the genre is off the overall grossing chart"
        );
        assert!(
            rows[2].downloads_per_day.is_none(),
            "#1 free in the genre is off the overall free chart"
        );
        let (revenue, downloads) = floors(Store::Ios, "us", &overall);
        let revenue = revenue.unwrap();
        assert_eq!((revenue.rank, revenue.name.as_str()), (40, "A"));
        assert_eq!(Some(revenue.per_day), a.revenue_usd_per_day.map(|b| b.mid));
        assert_eq!(downloads.unwrap().rank, 1);
    }

    #[test]
    fn play_games_and_all_apps_are_top_level() {
        assert!(is_top_level(Store::Ios, "apps"));
        assert!(is_top_level(Store::Android, "apps"));
        assert!(is_top_level(Store::Android, "games"));
        assert!(!is_top_level(Store::Ios, "games"));
        assert!(!is_top_level(Store::Android, "weather"));
    }

    #[test]
    fn explore_merges_charts_per_app_and_models_from_ranks() {
        let mut charts = HashMap::new();
        charts.insert(ChartKind::TopGrossing, vec![entry("a", 1), entry("b", 2)]);
        charts.insert(ChartKind::TopFree, vec![entry("b", 1), entry("c", 2)]);
        let tracked: BTreeSet<String> = ["c".to_string()].into();
        let rows = merge_explore(Store::Ios, "us", &charts, &charts, &tracked);
        let ids: Vec<&str> = rows.iter().map(|r| r.app.app_id.as_str()).collect();
        assert_eq!(
            ids,
            ["a", "b", "c"],
            "grossing order first, then new free apps"
        );
        assert_eq!(
            (rows[1].grossing_rank, rows[1].free_rank),
            (Some(2), Some(1))
        );
        assert!(
            rows[0].revenue_usd_per_day.is_some(),
            "grossing rank gives revenue"
        );
        assert!(
            rows[0].downloads_per_day.is_none(),
            "grossing alone gives no downloads"
        );
        assert!(
            rows[2].revenue_usd_per_day.is_none(),
            "a free app with no grossing rank"
        );
        assert!(rows[2].downloads_per_day.is_some());
        assert!(rows[2].tracked && !rows[0].tracked);
    }

    #[tokio::test]
    async fn explore_keeps_the_charts_that_loaded_when_one_fails() {
        let chart = play_like_apple_chart();
        let http = HttpClient::mock(
            vec![
                MockRoute {
                    method: None,
                    contains: "rss/topgrossingapplications".into(),
                    responses: vec![(404, "{}".into())],
                },
                MockRoute {
                    method: None,
                    contains: "itunes.apple.com/us/rss/top".into(),
                    responses: vec![(200, chart)],
                },
                MockRoute {
                    method: None,
                    contains: "itunes.apple.com/lookup?id=1,111".into(),
                    responses: vec![(
                        200,
                        r#"{"results":[{"trackId":111,"trackName":"Notes","userRatingCount":40,
                            "screenshotUrls":["https://a/1.jpg","https://a/2.jpg"]}]}"#
                            .into(),
                    )],
                },
            ],
            4,
        );
        let intel = Intel::open(&tmp(), http).unwrap();
        let report = intel.explore(Store::Ios, "us", None, 50).await.unwrap();
        let notes = report.rows.iter().find(|r| r.app.app_id == "111").unwrap();
        assert_eq!(
            notes.app.screenshots,
            ["https://a/1.jpg", "https://a/2.jpg"],
            "one batched lookup fills screenshots"
        );
        assert_eq!(notes.app.rating_count, Some(40));
        assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
        assert!(report.errors[0].contains("top-grossing"));
        assert_eq!(report.rows.len(), 2);
        assert_eq!(report.rows[0].free_rank, Some(1));
        assert_eq!(report.rows[0].paid_rank, Some(1));
        assert!(report.rows.iter().all(|r| r.grossing_rank.is_none()));
    }
}
