use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Store {
    Ios,
    Android,
}

impl Store {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ios" | "apple" | "appstore" | "app-store" | "mac" => Ok(Self::Ios),
            "android" | "google" | "play" | "google-play" | "googleplay" => Ok(Self::Android),
            _ => Err(Error::Invalid("store must be ios or android".into())),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ios => "ios",
            Self::Android => "android",
        }
    }
}

impl std::fmt::Display for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ChartKind {
    #[serde(rename = "top-free")]
    TopFree,
    #[serde(rename = "top-paid")]
    TopPaid,
    #[serde(rename = "top-grossing")]
    TopGrossing,
}

impl ChartKind {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "top-free" | "free" | "topselling_free" | "top_free" => Ok(Self::TopFree),
            "top-paid" | "paid" | "topselling_paid" | "top_paid" => Ok(Self::TopPaid),
            "top-grossing" | "grossing" | "topgrossing" | "top_grossing" => Ok(Self::TopGrossing),
            _ => Err(Error::Invalid(
                "chart kind must be top-free, top-paid, or top-grossing".into(),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TopFree => "top-free",
            Self::TopPaid => "top-paid",
            Self::TopGrossing => "top-grossing",
        }
    }

    pub fn play_collection(self) -> &'static str {
        match self {
            Self::TopFree => "topselling_free",
            Self::TopPaid => "topselling_paid",
            Self::TopGrossing => "topgrossing",
        }
    }
}

impl std::fmt::Display for ChartKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenreChoice {
    pub apple: &'static str,
    pub google: &'static str,
}

struct GenreRow {
    apple: &'static str,
    google: &'static str,
    names: &'static [&'static str],
}

const GENRES: &[GenreRow] = &[
    GenreRow {
        apple: "apps",
        google: "APPLICATION",
        names: &["all", "apps", "application", "APPLICATION"],
    },
    GenreRow {
        apple: "games",
        google: "GAME",
        names: &["games", "game", "GAME"],
    },
    GenreRow {
        apple: "finance",
        google: "FINANCE",
        names: &["finance", "FINANCE"],
    },
    GenreRow {
        apple: "business",
        google: "BUSINESS",
        names: &["business", "BUSINESS"],
    },
    GenreRow {
        apple: "education",
        google: "EDUCATION",
        names: &["education", "EDUCATION"],
    },
    GenreRow {
        apple: "entertainment",
        google: "ENTERTAINMENT",
        names: &["entertainment", "ENTERTAINMENT"],
    },
    GenreRow {
        apple: "health-fitness",
        google: "HEALTH_AND_FITNESS",
        names: &["health-fitness", "health", "fitness", "HEALTH_AND_FITNESS"],
    },
    GenreRow {
        apple: "lifestyle",
        google: "LIFESTYLE",
        names: &["lifestyle", "LIFESTYLE"],
    },
    GenreRow {
        apple: "medical",
        google: "MEDICAL",
        names: &["medical", "MEDICAL"],
    },
    GenreRow {
        apple: "music",
        google: "MUSIC_AND_AUDIO",
        names: &["music", "MUSIC_AND_AUDIO"],
    },
    GenreRow {
        apple: "news",
        google: "NEWS_AND_MAGAZINES",
        names: &["news", "NEWS_AND_MAGAZINES"],
    },
    GenreRow {
        apple: "photo-video",
        google: "PHOTOGRAPHY",
        names: &["photo-video", "photo", "photography", "PHOTOGRAPHY"],
    },
    GenreRow {
        apple: "productivity",
        google: "PRODUCTIVITY",
        names: &["productivity", "PRODUCTIVITY"],
    },
    GenreRow {
        apple: "shopping",
        google: "SHOPPING",
        names: &["shopping", "SHOPPING"],
    },
    GenreRow {
        apple: "social-networking",
        google: "SOCIAL",
        names: &["social-networking", "social", "SOCIAL"],
    },
    GenreRow {
        apple: "sports",
        google: "SPORTS",
        names: &["sports", "SPORTS"],
    },
    GenreRow {
        apple: "travel",
        google: "TRAVEL_AND_LOCAL",
        names: &["travel", "TRAVEL_AND_LOCAL"],
    },
    GenreRow {
        apple: "utilities",
        google: "TOOLS",
        names: &["utilities", "tools", "TOOLS"],
    },
    GenreRow {
        apple: "weather",
        google: "WEATHER",
        names: &["weather", "WEATHER"],
    },
    GenreRow {
        apple: "food-drink",
        google: "FOOD_AND_DRINK",
        names: &["food-drink", "food", "FOOD_AND_DRINK"],
    },
    GenreRow {
        apple: "navigation",
        google: "MAPS_AND_NAVIGATION",
        names: &["navigation", "maps", "MAPS_AND_NAVIGATION"],
    },
    GenreRow {
        apple: "books",
        google: "BOOKS_AND_REFERENCE",
        names: &["books", "BOOKS_AND_REFERENCE"],
    },
];

pub fn known_genres() -> String {
    GENRES
        .iter()
        .filter(|g| g.apple != "apps")
        .map(|g| g.apple)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn resolve_genre(input: Option<&str>) -> Result<GenreChoice> {
    let Some(raw) = input.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(GenreChoice {
            apple: "apps",
            google: "APPLICATION",
        });
    };
    for row in GENRES {
        if row.names.iter().any(|n| n.eq_ignore_ascii_case(raw)) {
            return Ok(GenreChoice {
                apple: row.apple,
                google: row.google,
            });
        }
    }
    Err(Error::Invalid(format!(
        "unknown genre '{raw}'. Known: {}",
        known_genres()
    )))
}

pub fn country_code(input: &str) -> Result<String> {
    let c = input.trim().to_ascii_lowercase();
    if c.len() != 2 || !c.chars().all(|ch| ch.is_ascii_lowercase()) {
        return Err(Error::Invalid(
            "country must be a 2-letter code such as us".into(),
        ));
    }
    Ok(c)
}

pub fn validate_app_id(store: Store, id: &str) -> Result<String> {
    let id = id.trim();
    if id.is_empty() || id.len() > 200 {
        return Err(Error::Invalid("app id is empty or too long".into()));
    }
    match store {
        Store::Ios => {
            if !id.chars().all(|c| c.is_ascii_digit()) {
                return Err(Error::Invalid(
                    "ios app id must be the numeric iTunes track id".into(),
                ));
            }
        }
        Store::Android => {
            let ok = id.contains('.')
                && !id.starts_with('.')
                && !id.ends_with('.')
                && !id.contains("..")
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
            if !ok {
                return Err(Error::Invalid(
                    "android app id must be a package name".into(),
                ));
            }
        }
    }
    Ok(id.to_string())
}

pub fn validate_term(term: &str) -> Result<String> {
    let t = term.trim();
    if t.is_empty() || t.chars().count() > 80 {
        return Err(Error::Invalid("keyword must be 1-80 characters".into()));
    }
    Ok(t.to_string())
}

pub fn validate_label(label: Option<String>) -> Result<Option<String>> {
    match label {
        None => Ok(None),
        Some(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Ok(None);
            }
            if t.chars().count() > 120 {
                return Err(Error::Invalid(
                    "label must be at most 120 characters".into(),
                ));
            }
            Ok(Some(t.to_string()))
        }
    }
}

/// One app observation. Every field except identity is optional because each
/// store endpoint publishes a different subset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppRecord {
    pub store: Store,
    pub app_id: String,
    pub country: String,
    pub name: String,
    pub developer: Option<String>,
    pub bundle_id: Option<String>,
    pub genre: Option<String>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub version: Option<String>,
    pub rating: Option<f64>,
    pub rating_count: Option<i64>,
    pub install_bucket: Option<String>,
    pub install_low: Option<i64>,
    pub install_high: Option<i64>,
    pub has_iap: Option<bool>,
    pub contains_ads: Option<bool>,
    pub icon_url: Option<String>,
    pub store_url: Option<String>,
    pub summary: Option<String>,
    pub updated_on: Option<String>,
}

impl AppRecord {
    pub fn new(
        store: Store,
        country: impl Into<String>,
        app_id: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            store,
            country: country.into(),
            app_id: app_id.into(),
            name: name.into(),
            developer: None,
            bundle_id: None,
            genre: None,
            price_cents: None,
            currency: None,
            version: None,
            rating: None,
            rating_count: None,
            install_bucket: None,
            install_low: None,
            install_high: None,
            has_iap: None,
            contains_ads: None,
            icon_url: None,
            store_url: None,
            summary: None,
            updated_on: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartEntry {
    pub rank: u32,
    pub app: AppRecord,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub author: String,
    pub title: Option<String>,
    pub body: String,
    pub rating: Option<u8>,
    pub version: Option<String>,
    pub updated: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewPage {
    pub store: Store,
    pub country: String,
    pub app_id: String,
    pub source: String,
    pub caveat: String,
    pub reviews: Vec<Review>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedApp {
    pub rank: u32,
    pub app_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct WatchItem {
    pub store: Store,
    pub app_id: String,
    pub country: String,
    pub label: Option<String>,
    pub name: Option<String>,
    pub developer: Option<String>,
    pub icon_url: Option<String>,
    pub chart_kind: Option<ChartKind>,
    pub chart_rank: Option<i64>,
    pub rank_delta: Option<i64>,
    pub charts: Option<serde_json::Value>,
    pub rating: Option<f64>,
    pub rating_count: Option<i64>,
    pub rating_count_delta: Option<i64>,
    pub rating_velocity_per_day: Option<f64>,
    pub velocity_window_days: Option<f64>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub price_changed: bool,
    pub version: Option<String>,
    pub version_changed: bool,
    pub install_bucket: Option<String>,
    pub has_iap: Option<bool>,
    pub captured_at: Option<String>,
    pub previous_captured_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Keyword {
    pub id: i64,
    pub store: Store,
    pub country: String,
    pub term: String,
    pub app_id: String,
    pub created_at: String,
    pub latest_rank: Option<i64>,
    pub previous_rank: Option<i64>,
    pub rank_delta: Option<i64>,
    pub latest_at: Option<String>,
    pub rank_source: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct KeywordRank {
    pub captured_at: String,
    pub rank: Option<i64>,
    pub result_count: i64,
    pub rank_source: String,
    pub top: Vec<RankedApp>,
}

#[derive(Debug, Clone, Serialize)]
pub struct KeywordCheck {
    pub keyword_id: i64,
    pub store: Store,
    pub country: String,
    pub term: String,
    pub app_id: String,
    pub rank: Option<u32>,
    pub result_count: u32,
    pub rank_source: String,
    pub caveat: String,
    pub top: Vec<RankedApp>,
    pub previous_rank: Option<i64>,
    pub rank_delta: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotReport {
    pub captured_at: String,
    pub apps_ok: u32,
    pub apps_failed: u32,
    pub keywords_ok: u32,
    pub keywords_failed: u32,
    pub charts_fetched: u32,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RanksReport {
    pub apps: Vec<WatchItem>,
    pub keywords: Vec<Keyword>,
    pub note: String,
}
