use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::error::Result;
use crate::types::{ChartKind, Keyword, KeywordRank, RankedApp, Sighting, Store, WatchItem};
use crate::util::{days_between, now_rfc3339, round3};
use crate::AppRecord;

#[derive(Clone, Debug)]
pub struct Db {
    path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct TrackedRow {
    pub store: Store,
    pub app_id: String,
    pub country: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewSnapshot {
    pub store: Store,
    pub app_id: String,
    pub country: String,
    pub captured_at: String,
    pub chart_kind: Option<ChartKind>,
    pub chart_rank: Option<i64>,
    pub charts_json: Option<String>,
    pub rating: Option<f64>,
    pub rating_count: Option<i64>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub version: Option<String>,
    pub install_bucket: Option<String>,
    pub has_iap: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct SnapshotView {
    pub captured_at: String,
    pub chart_kind: Option<ChartKind>,
    pub chart_rank: Option<i64>,
    pub charts_json: Option<String>,
    pub rating_count: Option<i64>,
    pub install_bucket: Option<String>,
    pub install_low: Option<i64>,
    pub install_high: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Pragmas {
    pub journal_mode: String,
    pub cache_size: i64,
    pub mmap_size: i64,
    pub temp_store: i64,
}

#[derive(Debug, Clone)]
pub struct NewAd {
    pub query: String,
    pub country: String,
    pub captured_at: String,
    pub status: String,
    pub active_count: Option<i64>,
    pub lower_bound: bool,
    pub lookup_meta: String,
    pub lookup_google: String,
    pub detail_json: String,
}

pub fn default_path() -> PathBuf {
    if let Ok(path) = std::env::var("APP_INTEL_DB") {
        let path = path.trim();
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    if cfg!(target_os = "macos") {
        PathBuf::from(home).join("Library/Application Support/app-intel/app-intel.db")
    } else {
        PathBuf::from(home).join(".local/share/app-intel/app-intel.db")
    }
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let db = Self {
            path: path.to_path_buf(),
        };
        let conn = db.conn()?;
        conn.execute_batch(SCHEMA)?;
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn pragmas(&self) -> Result<Pragmas> {
        let conn = self.conn()?;
        Ok(Pragmas {
            journal_mode: conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?,
            cache_size: conn.query_row("PRAGMA cache_size", [], |row| row.get(0))?,
            mmap_size: conn.query_row("PRAGMA mmap_size", [], |row| row.get(0))?,
            temp_store: conn.query_row("PRAGMA temp_store", [], |row| row.get(0))?,
        })
    }

    fn conn(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path)?;
        // Cache is about 2 MiB. mmap is off so the process RSS stays near the
        // working set instead of the whole file. Temp tables spill to disk.
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA cache_size = -2000;
            PRAGMA mmap_size = 0;
            PRAGMA temp_store = FILE;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 3000;
            ",
        )?;
        Ok(conn)
    }

    pub fn track_add(
        &self,
        store: Store,
        app_id: &str,
        country: &str,
        label: Option<&str>,
    ) -> Result<bool> {
        let conn = self.conn()?;
        let existed: bool = conn
            .query_row(
                "SELECT 1 FROM tracked WHERE store=?1 AND app_id=?2 AND country=?3",
                params![store.as_str(), app_id, country],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        conn.execute(
            "INSERT INTO tracked(store, app_id, country, label, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(store, app_id, country) DO UPDATE SET
               label = COALESCE(excluded.label, tracked.label)",
            params![store.as_str(), app_id, country, label, now_rfc3339()],
        )?;
        Ok(!existed)
    }

    pub fn track_remove(&self, store: Store, app_id: &str, country: &str) -> Result<bool> {
        let conn = self.conn()?;
        let n = conn.execute(
            "DELETE FROM tracked WHERE store=?1 AND app_id=?2 AND country=?3",
            params![store.as_str(), app_id, country],
        )?;
        Ok(n > 0)
    }

    pub fn tracked(&self) -> Result<Vec<TrackedRow>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT store, app_id, country, label FROM tracked ORDER BY store, country, app_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (store, app_id, country, label) = row?;
            out.push(TrackedRow {
                store: Store::parse(&store)?,
                app_id,
                country,
                label,
            });
        }
        Ok(out)
    }

    pub fn upsert_cache(&self, app: &AppRecord) -> Result<()> {
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO app_cache(
                store, app_id, country, name, developer, bundle_id, genre, price_cents, currency,
                version, rating, rating_count, install_bucket, install_low, install_high, has_iap,
                contains_ads, icon_url, store_url, summary, updated_on, fetched_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)
             ON CONFLICT(store, app_id, country) DO UPDATE SET
                name=excluded.name, developer=excluded.developer, bundle_id=excluded.bundle_id,
                genre=excluded.genre, price_cents=excluded.price_cents, currency=excluded.currency,
                version=excluded.version, rating=excluded.rating, rating_count=excluded.rating_count,
                install_bucket=excluded.install_bucket, install_low=excluded.install_low,
                install_high=excluded.install_high, has_iap=excluded.has_iap,
                contains_ads=excluded.contains_ads, icon_url=excluded.icon_url,
                store_url=excluded.store_url, summary=excluded.summary,
                updated_on=excluded.updated_on, fetched_at=excluded.fetched_at",
            params![
                app.store.as_str(),
                app.app_id,
                app.country,
                app.name,
                app.developer,
                app.bundle_id,
                app.genre,
                app.price_cents,
                app.currency,
                app.version,
                app.rating,
                app.rating_count,
                app.install_bucket,
                app.install_low,
                app.install_high,
                bool_to_sql(app.has_iap),
                bool_to_sql(app.contains_ads),
                app.icon_url,
                app.store_url,
                app.summary,
                app.updated_on,
                now_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn get_cache(
        &self,
        store: Store,
        app_id: &str,
        country: &str,
    ) -> Result<Option<AppRecord>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT store, app_id, country, name, developer, bundle_id, genre, price_cents, currency,
                    version, rating, rating_count, install_bucket, install_low, install_high, has_iap,
                    contains_ads, icon_url, store_url, summary, updated_on
             FROM app_cache WHERE store=?1 AND app_id=?2 AND country=?3",
        )?;
        let row = stmt
            .query_row(params![store.as_str(), app_id, country], read_app)
            .optional()?;
        Ok(row)
    }

    pub fn insert_snapshot(&self, snap: &NewSnapshot) -> Result<()> {
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO snapshots(
                store, app_id, country, captured_at, chart_kind, chart_rank, charts_json,
                rating, rating_count, price_cents, currency, version, install_bucket, has_iap
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                snap.store.as_str(),
                snap.app_id,
                snap.country,
                snap.captured_at,
                snap.chart_kind.map(ChartKind::as_str),
                snap.chart_rank,
                snap.charts_json,
                snap.rating,
                snap.rating_count,
                snap.price_cents,
                snap.currency,
                snap.version,
                snap.install_bucket,
                bool_to_sql(snap.has_iap),
            ],
        )?;
        Ok(())
    }

    pub fn recent_snapshots(
        &self,
        store: Store,
        app_id: &str,
        country: &str,
        limit: u32,
    ) -> Result<Vec<SnapshotView>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT captured_at, chart_kind, chart_rank, charts_json, rating_count, install_bucket
             FROM snapshots
             WHERE store=?1 AND app_id=?2 AND country=?3
             ORDER BY captured_at DESC, id DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![store.as_str(), app_id, country, limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (captured_at, kind, chart_rank, charts_json, rating_count, install_bucket) = row?;
            let (install_low, install_high) = install_bucket
                .as_deref()
                .and_then(crate::util::parse_install_bucket)
                .map_or((None, None), |(low, high)| (Some(low), high));
            out.push(SnapshotView {
                captured_at,
                chart_kind: kind.as_deref().and_then(|k| ChartKind::parse(k).ok()),
                chart_rank,
                charts_json,
                rating_count,
                install_bucket,
                install_low,
                install_high,
            });
        }
        Ok(out)
    }

    pub fn watchlist(&self) -> Result<Vec<WatchItem>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(WATCH_SQL)?;
        let rows = stmt.query_map([], read_watch)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn keyword_add(
        &self,
        store: Store,
        country: &str,
        term: &str,
        app_id: &str,
    ) -> Result<i64> {
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO keywords(store, country, term, app_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(store, country, term, app_id) DO NOTHING",
            params![store.as_str(), country, term, app_id, now_rfc3339()],
        )?;
        let id = conn.query_row(
            "SELECT id FROM keywords WHERE store=?1 AND country=?2 AND term=?3 AND app_id=?4",
            params![store.as_str(), country, term, app_id],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    pub fn keyword_remove(&self, id: i64) -> Result<bool> {
        let conn = self.conn()?;
        let n = conn.execute("DELETE FROM keywords WHERE id=?1", params![id])?;
        Ok(n > 0)
    }

    pub fn keywords(&self) -> Result<Vec<Keyword>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, store, country, term, app_id, created_at FROM keywords ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, store, country, term, app_id, created_at) = row?;
            let mut keyword = Keyword {
                id,
                store: Store::parse(&store)?,
                country,
                term,
                app_id,
                created_at,
                latest_rank: None,
                previous_rank: None,
                rank_delta: None,
                latest_at: None,
                rank_source: None,
            };
            let history = self.keyword_history(id, 2)?;
            if let Some(latest) = history.last() {
                keyword.latest_rank = latest.rank;
                keyword.latest_at = Some(latest.captured_at.clone());
                keyword.rank_source = Some(latest.rank_source.clone());
            }
            if history.len() == 2 {
                keyword.previous_rank = history[0].rank;
                keyword.rank_delta = match (history[0].rank, history[1].rank) {
                    (Some(prev), Some(cur)) => Some(prev - cur),
                    _ => None,
                };
            }
            out.push(keyword);
        }
        Ok(out)
    }

    pub fn keyword_by_id(&self, id: i64) -> Result<Option<Keyword>> {
        Ok(self.keywords()?.into_iter().find(|k| k.id == id))
    }

    pub fn insert_keyword_rank(
        &self,
        keyword_id: i64,
        captured_at: &str,
        rank: Option<i64>,
        result_count: i64,
        rank_source: &str,
        top: &[RankedApp],
    ) -> Result<()> {
        let conn = self.conn()?;
        let top_json = serde_json::to_string(top)?;
        conn.execute(
            "INSERT INTO keyword_ranks(keyword_id, captured_at, rank, result_count, rank_source, top_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![keyword_id, captured_at, rank, result_count, rank_source, top_json],
        )?;
        Ok(())
    }

    pub fn keyword_history(&self, id: i64, limit: u32) -> Result<Vec<KeywordRank>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT captured_at, rank, result_count, rank_source, top_json FROM (
                SELECT captured_at, rank, result_count, rank_source, top_json, id
                FROM keyword_ranks WHERE keyword_id=?1
                ORDER BY captured_at DESC, id DESC LIMIT ?2
             ) ORDER BY captured_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![id, limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (captured_at, rank, result_count, rank_source, top_json) = row?;
            let top = serde_json::from_str(&top_json).unwrap_or_default();
            out.push(KeywordRank {
                captured_at,
                rank,
                result_count,
                rank_source,
                top,
            });
        }
        Ok(out)
    }

    pub fn insert_ad(&self, row: &NewAd) -> Result<()> {
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO ad_snapshots(
                query, country, captured_at, status, active_count, lower_bound,
                lookup_meta, lookup_google, detail_json
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                row.query,
                row.country,
                row.captured_at,
                row.status,
                row.active_count,
                i64::from(row.lower_bound),
                row.lookup_meta,
                row.lookup_google,
                row.detail_json,
            ],
        )?;
        Ok(())
    }

    /// Save one day's top grossing chart as (rank, app id) pairs. Reading the
    /// same chart again on the same day replaces that day's rows.
    pub fn record_grossing(
        &self,
        store: Store,
        country: &str,
        genre: &str,
        day: &str,
        rows: &[(u32, &str)],
    ) -> Result<usize> {
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM chart_ranks WHERE store=?1 AND country=?2 AND genre=?3 AND day=?4",
            params![store.as_str(), country, genre, day],
        )?;
        {
            let mut insert = tx.prepare(
                "INSERT OR IGNORE INTO chart_ranks(store, country, genre, day, rank, app_id)
                 VALUES (?1,?2,?3,?4,?5,?6)",
            )?;
            for (rank, app_id) in rows {
                insert.execute(params![store.as_str(), country, genre, day, rank, app_id])?;
            }
        }
        tx.commit()?;
        Ok(rows.len())
    }

    /// Every saved grossing-chart day since `since` (YYYY-MM-DD) for these
    /// apps, in any country, newest first.
    pub fn grossing_sightings(
        &self,
        store: Store,
        app_ids: &[&str],
        since: &str,
    ) -> Result<Vec<(String, Sighting)>> {
        if app_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn()?;
        let marks = (0..app_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT app_id, country, genre, rank, day FROM chart_ranks
             WHERE store=?1 AND day>=?2 AND app_id IN ({marks})
             ORDER BY day DESC, rank ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let store_name = store.as_str();
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&store_name, &since];
        values.extend(app_ids.iter().map(|id| id as &dyn rusqlite::ToSql));
        let rows = stmt
            .query_map(values.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Sighting {
                        country: row.get(1)?,
                        genre: row.get(2)?,
                        rank: row.get(3)?,
                        day: row.get(4)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn latest_ad_detail(&self, query: &str) -> Result<Option<String>> {
        let conn = self.conn()?;
        let detail = conn
            .query_row(
                "SELECT detail_json FROM ad_snapshots WHERE query=?1 ORDER BY id DESC LIMIT 1",
                params![query],
                |row| row.get(0),
            )
            .optional()?;
        Ok(detail)
    }
}

fn bool_to_sql(value: Option<bool>) -> Option<i64> {
    value.map(i64::from)
}

fn sql_bool(value: Option<i64>) -> Option<bool> {
    value.map(|n| n != 0)
}

fn read_app(row: &Row<'_>) -> rusqlite::Result<AppRecord> {
    let store = Store::parse(&row.get::<_, String>(0)?).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
    })?;
    Ok(AppRecord {
        store,
        app_id: row.get(1)?,
        country: row.get(2)?,
        name: row.get(3)?,
        developer: row.get(4)?,
        bundle_id: row.get(5)?,
        genre: row.get(6)?,
        price_cents: row.get(7)?,
        currency: row.get(8)?,
        version: row.get(9)?,
        rating: row.get(10)?,
        rating_count: row.get(11)?,
        install_bucket: row.get(12)?,
        install_low: row.get(13)?,
        install_high: row.get(14)?,
        has_iap: sql_bool(row.get(15)?),
        contains_ads: sql_bool(row.get(16)?),
        icon_url: row.get(17)?,
        store_url: row.get(18)?,
        summary: row.get(19)?,
        updated_on: row.get(20)?,
        screenshots: Vec::new(),
    })
}

fn read_watch(row: &Row<'_>) -> rusqlite::Result<WatchItem> {
    let store = Store::parse(&row.get::<_, String>(0)?).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let chart_kind: Option<String> = row.get(7)?;
    let chart_rank: Option<i64> = row.get(8)?;
    let charts_json: Option<String> = row.get(9)?;
    let rating_count: Option<i64> = row.get(11)?;
    let price_cents: Option<i64> = row.get(12)?;
    let version: Option<String> = row.get(14)?;
    let captured_at: Option<String> = row.get(17)?;
    let prev_rank: Option<i64> = row.get(18)?;
    let prev_rating: Option<i64> = row.get(19)?;
    let prev_price: Option<i64> = row.get(20)?;
    let prev_version: Option<String> = row.get(21)?;
    let prev_at: Option<String> = row.get(22)?;
    let (velocity, window) = match (&prev_rating, &rating_count, &prev_at, &captured_at) {
        (Some(prev), Some(cur), Some(earlier), Some(later)) => match days_between(earlier, later) {
            Some(days) if days >= 1.0 / 24.0 => (
                Some(round3((*cur - *prev) as f64 / days)),
                Some(round3(days)),
            ),
            _ => (None, None),
        },
        _ => (None, None),
    };
    Ok(WatchItem {
        store,
        app_id: row.get(1)?,
        country: row.get(2)?,
        label: row.get(3)?,
        name: row.get(4)?,
        developer: row.get(5)?,
        icon_url: row.get(6)?,
        genre: row.get(23)?,
        chart_kind: chart_kind.as_deref().and_then(|k| ChartKind::parse(k).ok()),
        chart_rank,
        rank_delta: match (prev_rank, chart_rank) {
            (Some(prev), Some(cur)) => Some(prev - cur),
            _ => None,
        },
        charts: charts_json.and_then(|s| serde_json::from_str(&s).ok()),
        rating: row.get(10)?,
        rating_count,
        rating_count_delta: match (prev_rating, rating_count) {
            (Some(prev), Some(cur)) => Some(cur - prev),
            _ => None,
        },
        rating_velocity_per_day: velocity,
        velocity_window_days: window,
        price_cents,
        currency: row.get(13)?,
        price_changed: match (prev_price, price_cents) {
            (Some(prev), Some(cur)) => prev != cur,
            _ => false,
        },
        version,
        version_changed: match (&prev_version, &row.get::<_, Option<String>>(14)?) {
            (Some(prev), Some(cur)) => prev != cur,
            _ => false,
        },
        install_bucket: row.get(15)?,
        has_iap: sql_bool(row.get(16)?),
        captured_at,
        previous_captured_at: prev_at,
    })
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tracked (
    id INTEGER PRIMARY KEY,
    store TEXT NOT NULL,
    app_id TEXT NOT NULL,
    country TEXT NOT NULL,
    label TEXT,
    created_at TEXT NOT NULL,
    UNIQUE(store, app_id, country)
);
CREATE TABLE IF NOT EXISTS app_cache (
    store TEXT NOT NULL,
    app_id TEXT NOT NULL,
    country TEXT NOT NULL,
    name TEXT,
    developer TEXT,
    bundle_id TEXT,
    genre TEXT,
    price_cents INTEGER,
    currency TEXT,
    version TEXT,
    rating REAL,
    rating_count INTEGER,
    install_bucket TEXT,
    install_low INTEGER,
    install_high INTEGER,
    has_iap INTEGER,
    contains_ads INTEGER,
    icon_url TEXT,
    store_url TEXT,
    summary TEXT,
    updated_on TEXT,
    fetched_at TEXT NOT NULL,
    PRIMARY KEY (store, app_id, country)
);
CREATE TABLE IF NOT EXISTS snapshots (
    id INTEGER PRIMARY KEY,
    store TEXT NOT NULL,
    app_id TEXT NOT NULL,
    country TEXT NOT NULL,
    captured_at TEXT NOT NULL,
    chart_kind TEXT,
    chart_rank INTEGER,
    charts_json TEXT,
    rating REAL,
    rating_count INTEGER,
    price_cents INTEGER,
    currency TEXT,
    version TEXT,
    install_bucket TEXT,
    has_iap INTEGER
);
CREATE INDEX IF NOT EXISTS idx_snap_app
    ON snapshots(store, app_id, country, captured_at DESC, id DESC);
CREATE TABLE IF NOT EXISTS keywords (
    id INTEGER PRIMARY KEY,
    store TEXT NOT NULL,
    country TEXT NOT NULL,
    term TEXT NOT NULL,
    app_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(store, country, term, app_id)
);
CREATE TABLE IF NOT EXISTS keyword_ranks (
    id INTEGER PRIMARY KEY,
    keyword_id INTEGER NOT NULL REFERENCES keywords(id) ON DELETE CASCADE,
    captured_at TEXT NOT NULL,
    rank INTEGER,
    result_count INTEGER NOT NULL,
    rank_source TEXT NOT NULL,
    top_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_kw_ranks
    ON keyword_ranks(keyword_id, captured_at DESC, id DESC);
CREATE TABLE IF NOT EXISTS chart_ranks (
    store TEXT NOT NULL,
    country TEXT NOT NULL,
    genre TEXT NOT NULL,
    day TEXT NOT NULL,
    rank INTEGER NOT NULL,
    app_id TEXT NOT NULL,
    PRIMARY KEY (store, country, genre, day, app_id)
);
CREATE INDEX IF NOT EXISTS idx_chart_ranks_app
    ON chart_ranks(store, app_id, day DESC);
CREATE TABLE IF NOT EXISTS ad_snapshots (
    id INTEGER PRIMARY KEY,
    query TEXT NOT NULL,
    country TEXT NOT NULL,
    captured_at TEXT NOT NULL,
    status TEXT NOT NULL,
    active_count INTEGER,
    lower_bound INTEGER NOT NULL,
    lookup_meta TEXT NOT NULL,
    lookup_google TEXT NOT NULL,
    detail_json TEXT NOT NULL
);
";

const WATCH_SQL: &str = "
WITH ranked AS (
    SELECT store, app_id, country, captured_at, chart_kind, chart_rank, charts_json,
           rating, rating_count, price_cents, currency, version, install_bucket, has_iap,
           ROW_NUMBER() OVER (
               PARTITION BY store, app_id, country
               ORDER BY captured_at DESC, id DESC
           ) AS rn
    FROM snapshots
)
SELECT t.store, t.app_id, t.country, t.label,
       c.name, c.developer, c.icon_url,
       l.chart_kind, l.chart_rank, l.charts_json, l.rating, l.rating_count,
       l.price_cents, l.currency, l.version, l.install_bucket, l.has_iap, l.captured_at,
       p.chart_rank, p.rating_count, p.price_cents, p.version, p.captured_at,
       c.genre
FROM tracked t
LEFT JOIN app_cache c
  ON c.store = t.store AND c.app_id = t.app_id AND c.country = t.country
LEFT JOIN ranked l
  ON l.store = t.store AND l.app_id = t.app_id AND l.country = t.country AND l.rn = 1
LEFT JOIN ranked p
  ON p.store = t.store AND p.app_id = t.app_id AND p.country = t.country AND p.rn = 2
ORDER BY t.store, t.country, t.app_id
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::RankedApp;

    fn tmp_db() -> Db {
        let mut path = std::env::temp_dir();
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        path.push(format!(
            "app-intel-db-{}-{}.db",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        Db::open(&path).unwrap()
    }

    #[test]
    fn a_second_read_of_a_chart_on_the_same_day_replaces_the_first() {
        let db = tmp_db();
        db.record_grossing(
            Store::Ios,
            "us",
            "finance",
            "2026-12-01",
            &[(1, "a"), (2, "b")],
        )
        .unwrap();
        db.record_grossing(Store::Ios, "us", "finance", "2026-12-02", &[(7, "a")])
            .unwrap();
        db.record_grossing(Store::Ios, "us", "finance", "2026-12-02", &[(9, "a")])
            .unwrap();
        db.record_grossing(Store::Android, "us", "finance", "2026-12-02", &[(1, "a")])
            .unwrap();
        let seen = db
            .grossing_sightings(Store::Ios, &["a", "b"], "2026-12-01")
            .unwrap();
        let got: Vec<(&str, u32, &str)> = seen
            .iter()
            .map(|(id, s)| (id.as_str(), s.rank, s.day.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("a", 9, "2026-12-02"),
                ("a", 1, "2026-12-01"),
                ("b", 2, "2026-12-01")
            ],
            "newest day first, the later read of a day kept, the other store left out"
        );
        assert!(db
            .grossing_sightings(Store::Ios, &["a"], "2026-12-03")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn sqlite_pragmas_cap_cache_and_disable_mmap() {
        let db = tmp_db();
        let p = db.pragmas().unwrap();
        assert_eq!(p.journal_mode.to_ascii_lowercase(), "wal");
        assert_eq!(p.cache_size, -2000);
        assert_eq!(p.mmap_size, 0);
        assert_eq!(p.temp_store, 1);
    }

    #[test]
    fn watchlist_computes_rank_and_rating_velocity() {
        let db = tmp_db();
        assert!(db.track_add(Store::Ios, "10", "us", Some("Notes")).unwrap());
        assert!(!db.track_add(Store::Ios, "10", "us", None).unwrap());
        let mut app = AppRecord::new(Store::Ios, "us", "10", "Notes");
        app.developer = Some("Apple".into());
        db.upsert_cache(&app).unwrap();
        db.insert_snapshot(&NewSnapshot {
            store: Store::Ios,
            app_id: "10".into(),
            country: "us".into(),
            captured_at: "2024-01-01T00:00:00.000Z".into(),
            chart_kind: Some(ChartKind::TopFree),
            chart_rank: Some(10),
            charts_json: Some(r#"{"top-free":10}"#.into()),
            rating: Some(4.5),
            rating_count: Some(100),
            price_cents: Some(0),
            currency: Some("USD".into()),
            version: Some("1.0".into()),
            install_bucket: None,
            has_iap: Some(false),
        })
        .unwrap();
        db.insert_snapshot(&NewSnapshot {
            store: Store::Ios,
            app_id: "10".into(),
            country: "us".into(),
            captured_at: "2024-01-03T00:00:00.000Z".into(),
            chart_kind: Some(ChartKind::TopFree),
            chart_rank: Some(3),
            charts_json: Some(r#"{"top-free":3}"#.into()),
            rating: Some(4.6),
            rating_count: Some(300),
            price_cents: Some(99),
            currency: Some("USD".into()),
            version: Some("1.1".into()),
            install_bucket: None,
            has_iap: Some(true),
        })
        .unwrap();
        let rows = db.watchlist().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.name.as_deref(), Some("Notes"));
        assert_eq!(row.chart_rank, Some(3));
        assert_eq!(row.rank_delta, Some(7));
        assert_eq!(row.rating_count_delta, Some(200));
        assert_eq!(row.rating_velocity_per_day, Some(100.0));
        assert_eq!(row.velocity_window_days, Some(2.0));
        assert!(row.price_changed);
        assert!(row.version_changed);
        db.track_remove(Store::Ios, "10", "us").unwrap();
        assert!(db.watchlist().unwrap().is_empty());
    }

    #[test]
    fn keyword_history_is_chronological_and_cascades() {
        let db = tmp_db();
        let id = db
            .keyword_add(Store::Android, "us", "notes", "com.example.notes")
            .unwrap();
        assert_eq!(
            db.keyword_add(Store::Android, "us", "notes", "com.example.notes")
                .unwrap(),
            id
        );
        let top = vec![RankedApp {
            rank: 1,
            app_id: "com.example.notes".into(),
            name: "Notes".into(),
        }];
        db.insert_keyword_rank(id, "2024-01-01T00:00:00.000Z", Some(4), 10, "play", &top)
            .unwrap();
        db.insert_keyword_rank(id, "2024-01-02T00:00:00.000Z", Some(2), 10, "play", &top)
            .unwrap();
        let history = db.keyword_history(id, 10).unwrap();
        assert_eq!(history[0].rank, Some(4));
        assert_eq!(history[1].rank, Some(2));
        let listed = db.keywords().unwrap();
        assert_eq!(listed[0].rank_delta, Some(2));
        assert!(db.keyword_remove(id).unwrap());
        assert!(db.keyword_history(id, 10).unwrap().is_empty());
    }
}
