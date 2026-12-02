//! Niche signals from store charts, and the match between a trend term and
//! the apps that serve it. Everything here is computed from chart ranks.
//!
//! Dollars come only from the overall grossing chart, because the revenue
//! curve is fitted to overall ranks: #1 in Weather is not #1 overall. Genre
//! charts give ranks inside a genre, and the earn ratio compares two ranks
//! from the same genre, so it needs no dollar calibration.

use std::collections::HashMap;

use serde::Serialize;

use crate::error::{Error, Result};
use crate::intel::{ExploreReport, ExploreRow};
use crate::types::{AppRecord, Sighting, Store};

/// An app whose genre download rank is at least this many times its genre
/// grossing rank earns far more than its audience size suggests.
pub const SMALL_AUDIENCE_RATIO: f64 = 3.0;
/// An earner rated under this is a weak incumbent.
pub const WEAK_RATING: f64 = 4.0;
/// Weak incumbents are counted among the top of the genre grossing chart.
pub const WEAK_TOP: u32 = 25;

pub const METHOD: &str = "Ranks come from the store's public top grossing, free and paid charts, read to depth 100. \
earn_ratio = genre download rank / genre grossing rank; 3 or more means the app earns far above its audience size \
(is_floor: it is not on the download chart, so the ratio is at least that). revenue_usd_per_day is the modeled mid \
for the app's overall grossing rank (1.5M * rank^-0.95 * country factor), an order-of-magnitude band, not a measurement. \
Apps below the overall top 100 carry revenue_under_usd_per_day instead: the modeled figure for overall rank 100, \
a ceiling on what they take through the store (money charged outside the store, such as broker fees, never shows). \
Apps off every grossing chart today can carry last_seen (the latest saved day they ranked in this country, within 90 days) \
and seen_elsewhere (their best rank in another country over the last 7 saved days), from daily chart snapshots. \
On Google Play the games chart is top-level, because Play's all-apps chart leaves games out. \
A missing field means the app is not on that chart or the store did not publish the value.";

pub struct ChartIndex {
    pub store: Store,
    pub country: String,
    pub depth: u32,
    /// The all-apps charts: the only ranks the revenue curve fits.
    pub overall: Option<ExploreReport>,
    pub genres: Vec<ExploreReport>,
    pub errors: Vec<String>,
    pub built_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NicheApp {
    pub name: String,
    pub app_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub developer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre_grossing_rank: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre_download_rank: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earn_ratio: Option<f64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub earn_ratio_is_floor: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overall_grossing_rank: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revenue_usd_per_day: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revenue_under_usd_per_day: Option<f64>,
    /// Off today's grossing charts: the latest saved day this app was on one
    /// in this country.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<Sighting>,
    /// Off today's grossing charts: its best rank in another country over
    /// the last week of saved charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen_elsewhere: Option<Sighting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_cents: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating_count: Option<i64>,
    /// Set on trend matches, for the page; left out of find_niches to keep
    /// that answer small.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_url: Option<String>,
}

impl NicheApp {
    fn without_links(mut self) -> Self {
        self.icon_url = None;
        self.store_url = None;
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GenreNiche {
    pub genre: String,
    pub apps_on_grossing_chart: usize,
    /// Genre apps that also rank on the overall top grossing chart.
    pub overall_top_earners: usize,
    pub modeled_revenue_usd_per_day: f64,
    /// Share of that revenue held by the top three; None under three earners.
    pub top3_share: Option<f64>,
    pub small_audience_earners: usize,
    pub weak_incumbents: usize,
    pub paid_upfront_earners: usize,
    pub examples: Vec<NicheApp>,
}

#[derive(Debug, Serialize)]
pub struct NicheReport {
    pub store: Store,
    pub country: String,
    pub depth: u32,
    pub built_at: String,
    pub method: &'static str,
    pub sort: String,
    pub genres: Vec<GenreNiche>,
    pub standouts: Vec<NicheApp>,
    pub errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct TermMatch {
    pub term: String,
    pub found: usize,
    /// Results that rank on some genre's top grossing chart.
    pub earning: usize,
    pub on_overall_top_grossing: usize,
    pub modeled_revenue_usd_per_day: f64,
    pub apps: Vec<NicheApp>,
}

/// Every charted app by id: genre rows first, so an app keeps its genre
/// ranks, then the overall rows for apps no genre chart carries.
struct Lookup<'a> {
    depth: u32,
    rows: HashMap<&'a str, (Option<&'a str>, &'a ExploreRow)>,
    floor: Option<f64>,
}

impl<'a> Lookup<'a> {
    fn new(index: &'a ChartIndex) -> Self {
        let mut rows = HashMap::new();
        for report in &index.genres {
            for row in &report.rows {
                rows.entry(row.app.app_id.as_str())
                    .or_insert((Some(report.genre.as_str()), row));
            }
        }
        for row in index.overall.iter().flat_map(|r| &r.rows) {
            rows.entry(row.app.app_id.as_str()).or_insert((None, row));
        }
        let floor = index
            .overall
            .iter()
            .chain(&index.genres)
            .find_map(|r| r.revenue_floor.as_ref())
            .map(|f| f.per_day);
        Self {
            depth: index.depth,
            rows,
            floor,
        }
    }

    fn app(&self, app: &AppRecord) -> NicheApp {
        let found = self.rows.get(app.app_id.as_str());
        let row = found.map(|(_, row)| *row);
        let genre = found.and_then(|(genre, _)| *genre);
        let base = row.map(|r| &r.app).unwrap_or(app);
        let (genre_grossing_rank, genre_download_rank) = match (genre, row) {
            (Some(_), Some(row)) => (row.grossing_rank, row.free_rank.or(row.paid_rank)),
            _ => (None, None),
        };
        let (earn_ratio, earn_ratio_is_floor) =
            earn_ratio(genre_grossing_rank, genre_download_rank, self.depth);
        let overall_grossing_rank = row.and_then(|r| r.overall_grossing_rank);
        // Only a grossing rank gives dollars here; the price-times-downloads
        // band a paid app can carry is left out.
        let revenue_usd_per_day = overall_grossing_rank
            .and(row.and_then(|r| r.revenue_usd_per_day))
            .map(|band| band.mid);
        NicheApp {
            name: base.name.clone(),
            app_id: app.app_id.clone(),
            developer: base.developer.clone(),
            genre: genre.map(str::to_string).or_else(|| base.genre.clone()),
            genre_grossing_rank,
            genre_download_rank,
            earn_ratio,
            earn_ratio_is_floor,
            overall_grossing_rank,
            revenue_usd_per_day,
            revenue_under_usd_per_day: if revenue_usd_per_day.is_none() {
                self.floor
            } else {
                None
            },
            last_seen: None,
            seen_elsewhere: None,
            price_cents: base.price_cents.filter(|p| *p > 0),
            rating: base.rating.or(app.rating),
            rating_count: base.rating_count.or(app.rating_count),
            icon_url: base.icon_url.clone().or_else(|| app.icon_url.clone()),
            store_url: base.store_url.clone().or_else(|| app.store_url.clone()),
        }
    }
}

/// Download rank over grossing rank, inside one genre. Missing from the
/// download chart means the download rank is below `depth`, so the ratio is
/// a floor.
pub fn earn_ratio(grossing: Option<u32>, download: Option<u32>, depth: u32) -> (Option<f64>, bool) {
    match (grossing, download) {
        (Some(g), Some(d)) if g > 0 => (Some(round1(d as f64 / g as f64)), false),
        (Some(g), None) if g > 0 => (Some(round1((depth + 1) as f64 / g as f64)), true),
        _ => (None, false),
    }
}

pub fn niches(
    index: &ChartIndex,
    sort: &str,
    genres: &[String],
    examples: usize,
    standouts: usize,
) -> Result<NicheReport> {
    let lookup = Lookup::new(index);
    let wanted: Vec<String> = genres
        .iter()
        .map(|g| g.trim().to_ascii_lowercase())
        .collect();
    let mut out = Vec::new();
    let mut stand = Vec::new();
    for report in &index.genres {
        if !wanted.is_empty() && !wanted.contains(&report.genre) {
            continue;
        }
        let mut earners: Vec<NicheApp> = report
            .rows
            .iter()
            .filter(|row| row.grossing_rank.is_some())
            .map(|row| lookup.app(&row.app).without_links())
            .collect();
        earners.sort_by_key(|app| app.genre_grossing_rank);
        let mut revenue: Vec<f64> = earners
            .iter()
            .filter_map(|a| a.revenue_usd_per_day)
            .collect();
        revenue.sort_by(|a, b| b.total_cmp(a));
        let total = sum(&revenue);
        let small: Vec<&NicheApp> = earners
            .iter()
            .filter(|a| a.earn_ratio.is_some_and(|r| r >= SMALL_AUDIENCE_RATIO))
            .collect();
        let weak: Vec<&NicheApp> = earners
            .iter()
            .filter(|a| a.genre_grossing_rank.is_some_and(|r| r <= WEAK_TOP))
            .filter(|a| a.rating.is_some_and(|r| r < WEAK_RATING))
            .collect();
        // The best of each kind first, then the rest of each kind.
        let mut picked: Vec<NicheApp> = Vec::new();
        let order = small
            .iter()
            .take(1)
            .chain(weak.iter().take(1))
            .chain(small.iter().skip(1))
            .chain(weak.iter().skip(1));
        for app in order {
            if picked.len() == examples {
                break;
            }
            if !picked.iter().any(|e| e.app_id == app.app_id) {
                picked.push((*app).clone());
            }
        }
        stand.extend(small.iter().map(|a| (*a).clone()));
        out.push(GenreNiche {
            genre: report.genre.clone(),
            apps_on_grossing_chart: earners.len(),
            overall_top_earners: revenue.len(),
            modeled_revenue_usd_per_day: round2(total),
            top3_share: (revenue.len() >= 3 && total > 0.0)
                .then(|| round3(revenue.iter().take(3).sum::<f64>() / total)),
            small_audience_earners: small.len(),
            weak_incumbents: weak.len(),
            paid_upfront_earners: earners.iter().filter(|a| a.price_cents.is_some()).count(),
            examples: picked,
        });
    }
    match sort {
        "small_audience" => out.sort_by_key(|g| std::cmp::Reverse(g.small_audience_earners)),
        "revenue" => out.sort_by(|a, b| {
            b.modeled_revenue_usd_per_day
                .total_cmp(&a.modeled_revenue_usd_per_day)
        }),
        "weak_incumbents" => out.sort_by_key(|g| std::cmp::Reverse(g.weak_incumbents)),
        "fragmented" => out.sort_by(|a, b| match (a.top3_share, b.top3_share) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }),
        other => {
            return Err(Error::Invalid(format!(
                "unknown sort '{other}'. Use small_audience, revenue, weak_incumbents or fragmented"
            )))
        }
    }
    stand.sort_by(|a, b| {
        b.earn_ratio
            .unwrap_or(0.0)
            .total_cmp(&a.earn_ratio.unwrap_or(0.0))
            .then(a.genre_grossing_rank.cmp(&b.genre_grossing_rank))
    });
    stand.truncate(standouts);
    Ok(NicheReport {
        store: index.store,
        country: index.country.clone(),
        depth: index.depth,
        built_at: index.built_at.clone(),
        method: METHOD,
        sort: sort.to_string(),
        genres: out,
        standouts: stand,
        errors: index.errors.clone(),
    })
}

/// Place store search results for a term on the charts. Earning apps come
/// first, best genre grossing rank first; the rest keep search order.
pub fn match_term(
    index: &ChartIndex,
    term: &str,
    results: &[AppRecord],
    limit: usize,
) -> TermMatch {
    let lookup = Lookup::new(index);
    let mut apps: Vec<NicheApp> = results.iter().map(|app| lookup.app(app)).collect();
    let earning = apps
        .iter()
        .filter(|a| a.genre_grossing_rank.is_some())
        .count();
    let on_overall = apps
        .iter()
        .filter(|a| a.overall_grossing_rank.is_some())
        .count();
    let revenue = sum(&apps
        .iter()
        .filter_map(|a| a.revenue_usd_per_day)
        .collect::<Vec<_>>());
    apps.sort_by_key(|a| (a.genre_grossing_rank.is_none(), a.genre_grossing_rank));
    apps.truncate(limit);
    TermMatch {
        term: term.to_string(),
        found: results.len(),
        earning,
        on_overall_top_grossing: on_overall,
        modeled_revenue_usd_per_day: round2(revenue),
        apps,
    }
}

/// Give each app that is off today's grossing charts its saved sightings:
/// the latest day it was on one in `country`, and its best rank in another
/// country on or after `elsewhere_since`. `seen` is (app id, sighting).
pub fn attach_sightings(
    apps: &mut [NicheApp],
    country: &str,
    seen: &[(String, Sighting)],
    elsewhere_since: &str,
) {
    for app in apps
        .iter_mut()
        .filter(|a| a.genre_grossing_rank.is_none() && a.overall_grossing_rank.is_none())
    {
        let mine = seen
            .iter()
            .filter(|(id, _)| *id == app.app_id)
            .map(|(_, s)| s);
        app.last_seen = mine
            .clone()
            .filter(|s| s.country == country)
            .min_by(|a, b| b.day.cmp(&a.day).then(a.rank.cmp(&b.rank)))
            .cloned();
        app.seen_elsewhere = mine
            .filter(|s| s.country != country && s.day.as_str() >= elsewhere_since)
            .min_by(|a, b| a.rank.cmp(&b.rank).then(b.day.cmp(&a.day)))
            .cloned();
    }
}

/// Starts from +0.0: an empty f64 `sum()` is -0.0 and prints as "-0".
fn sum(values: &[f64]) -> f64 {
    values.iter().fold(0.0, |a, b| a + b)
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::MoneyBand;
    use crate::intel::ChartFloor;

    /// A row as explore returns it: the view's ranks, plus the overall
    /// grossing rank and the band modeled from overall ranks.
    fn row(
        id: &str,
        grossing: Option<u32>,
        free: Option<u32>,
        rating: Option<f64>,
        overall: Option<u32>,
        revenue: Option<f64>,
    ) -> ExploreRow {
        let mut app = AppRecord::new(Store::Ios, "us", id, format!("App {id}"));
        app.rating = rating;
        ExploreRow {
            app,
            grossing_rank: grossing,
            free_rank: free,
            paid_rank: None,
            overall_grossing_rank: overall,
            overall_free_rank: None,
            overall_paid_rank: None,
            revenue_usd_per_day: revenue.map(|mid| MoneyBand {
                low: mid * 0.3,
                mid,
                high: mid * 3.0,
            }),
            downloads_per_day: None,
            confidence: 0,
            confidence_label: String::new(),
            tracked: false,
        }
    }

    fn report(genre: &str, rows: Vec<ExploreRow>) -> ExploreReport {
        ExploreReport {
            store: Store::Ios,
            country: "us".into(),
            genre: genre.into(),
            depth: 100,
            top_level: genre == "apps",
            revenue_floor: Some(ChartFloor {
                rank: 100,
                name: "App big".into(),
                per_day: 18_500.0,
            }),
            downloads_floor: None,
            rows,
            errors: vec![],
        }
    }

    fn index() -> ChartIndex {
        ChartIndex {
            store: Store::Ios,
            country: "us".into(),
            depth: 100,
            overall: Some(report(
                "apps",
                vec![
                    row("w1", Some(40), None, None, Some(40), Some(45_000.0)),
                    row("big", Some(100), Some(2), None, Some(100), Some(18_500.0)),
                ],
            )),
            genres: vec![
                report(
                    "weather",
                    vec![
                        // #1 in weather and #40 overall; #30 on weather downloads: ratio 30.
                        row("w1", Some(1), Some(30), Some(4.7), Some(40), Some(45_000.0)),
                        // Not on the download chart at all: ratio >= 101/2.
                        row("w2", Some(2), None, Some(3.1), None, None),
                        // A paid app's price-times-downloads band, with no
                        // grossing rank behind it: not counted as dollars.
                        row("w3", Some(3), Some(4), Some(4.8), None, Some(900.0)),
                    ],
                ),
                report(
                    "games",
                    vec![row(
                        "big",
                        Some(1),
                        Some(1),
                        Some(4.5),
                        Some(100),
                        Some(18_500.0),
                    )],
                ),
            ],
            errors: vec![],
            built_at: "2026-12-02T00:00:00Z".into(),
        }
    }

    #[test]
    fn dollars_need_an_overall_grossing_rank() {
        let found = niches(&index(), "small_audience", &[], 10, 10).unwrap();
        let weather = found.genres.iter().find(|g| g.genre == "weather").unwrap();
        assert_eq!(
            weather.modeled_revenue_usd_per_day, 45_000.0,
            "only w1 has an overall grossing rank"
        );
        assert_eq!(weather.overall_top_earners, 1);
        let w2 = weather.examples.iter().find(|a| a.app_id == "w2").unwrap();
        assert_eq!(w2.revenue_usd_per_day, None);
        assert_eq!(w2.revenue_under_usd_per_day, Some(18_500.0));
        let mut idx = index();
        idx.genres.push(report(
            "news",
            vec![row("n1", Some(1), None, None, None, None)],
        ));
        let news = niches(&idx, "revenue", &["news".into()], 10, 10).unwrap();
        assert!(
            news.genres[0]
                .modeled_revenue_usd_per_day
                .is_sign_positive(),
            "an empty sum is 0, not -0"
        );
    }

    #[test]
    fn counts_small_audience_earners_and_weak_incumbents() {
        let report = niches(&index(), "small_audience", &[], 10, 10).unwrap();
        let weather = &report.genres[0];
        assert_eq!(
            weather.genre, "weather",
            "most small-audience earners first"
        );
        assert_eq!(
            weather.small_audience_earners, 2,
            "w1 (30.0) and w2 (floor 50.5)"
        );
        assert_eq!(weather.weak_incumbents, 1, "w2 is rated 3.1");
        assert_eq!(report.standouts[0].app_id, "w2");
        assert!(report.standouts[0].earn_ratio_is_floor);
        assert_eq!(report.standouts[0].earn_ratio, Some(50.5));
        assert!(niches(&index(), "luck", &[], 10, 10).is_err());
        let only = niches(&index(), "revenue", &["games".into()], 10, 10).unwrap();
        assert_eq!(only.genres.len(), 1);
        let one = niches(&index(), "small_audience", &["weather".into()], 1, 10).unwrap();
        assert_eq!(one.genres[0].examples.len(), 1);
    }

    #[test]
    fn a_term_match_puts_earning_results_first() {
        let results = vec![
            AppRecord::new(Store::Ios, "us", "nobody", "Unknown app".to_string()),
            AppRecord::new(Store::Ios, "us", "w3", "App w3".to_string()),
            AppRecord::new(Store::Ios, "us", "w1", "App w1".to_string()),
        ];
        let got = match_term(&index(), "weather radar", &results, 10);
        assert_eq!(got.found, 3);
        assert_eq!(got.earning, 2);
        assert_eq!(got.on_overall_top_grossing, 1);
        assert_eq!(got.modeled_revenue_usd_per_day, 45_000.0);
        let order: Vec<&str> = got.apps.iter().map(|a| a.app_id.as_str()).collect();
        assert_eq!(order, ["w1", "w3", "nobody"]);
        assert_eq!(got.apps[2].revenue_under_usd_per_day, Some(18_500.0));
    }

    #[test]
    fn off_chart_apps_get_their_latest_home_day_and_best_week_abroad() {
        let results = vec![
            AppRecord::new(Store::Ios, "us", "w1", "App w1".to_string()),
            AppRecord::new(Store::Ios, "us", "gone", "Gone".to_string()),
        ];
        let mut got = match_term(&index(), "weather", &results, 10);
        let seen = |id: &str, country: &str, rank: u32, day: &str| {
            (
                id.to_string(),
                Sighting {
                    country: country.into(),
                    genre: "weather".into(),
                    rank,
                    day: day.into(),
                },
            )
        };
        let saved = vec![
            seen("w1", "us", 3, "2026-12-01"),
            seen("gone", "us", 60, "2026-11-20"),
            seen("gone", "us", 95, "2026-11-28"),
            seen("gone", "ca", 12, "2026-11-20"),
            seen("gone", "ca", 30, "2026-11-30"),
            seen("gone", "gb", 41, "2026-12-01"),
        ];
        attach_sightings(&mut got.apps, "us", &saved, "2026-11-25");
        let w1 = got.apps.iter().find(|a| a.app_id == "w1").unwrap();
        assert_eq!(
            w1.last_seen, None,
            "an app on today's chart needs no sighting"
        );
        let gone = got.apps.iter().find(|a| a.app_id == "gone").unwrap();
        let last = gone.last_seen.as_ref().unwrap();
        assert_eq!(
            (last.rank, last.day.as_str()),
            (95, "2026-11-28"),
            "the latest home day wins over a better older rank"
        );
        let abroad = gone.seen_elsewhere.as_ref().unwrap();
        assert_eq!(
            (abroad.country.as_str(), abroad.rank),
            ("ca", 30),
            "the best rank inside the week; the older #12 is out of range"
        );
    }
}
