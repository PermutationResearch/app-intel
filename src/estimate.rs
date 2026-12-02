use serde::Serialize;

use crate::types::{ChartKind, Store};

/// US top-free daily downloads, mid band: `150_000 * rank^-0.85`.
/// The constant is an order-of-magnitude anchor published as an assumption,
/// not a measurement from Apple or Google.
const US_TOP_FREE_A: f64 = 150_000.0;
const US_TOP_FREE_B: f64 = -0.85;
const PAID_CHART_FACTOR: f64 = 0.07;
const CHART_LOW: f64 = 0.45;
const CHART_HIGH: f64 = 2.2;
/// Developer-net USD/day for a US top-grossing rank: `1_500_000 * rank^-0.95`.
///
/// Anchor from one public data point, not a fit. Appfigures put ChatGPT, #1 on
/// the US iOS grossing chart, at about $224M net in January 2026 worldwide
/// across both stores (This Week in Apps, 2026-02-13), with the US at 38% of its
/// lifetime revenue (TechCrunch, 2025-08-15): about $2.75M/day for the US across
/// both stores. iOS is part of that, so rank 1 on US iOS sits below it; 1.5M
/// assumes iOS is a little over half. The exponent is not calibrated.
const GROSS_A: f64 = 1_500_000.0;
const GROSS_B: f64 = -0.95;
const STORE_NET: f64 = 0.70;
const IAP_LOW: f64 = 0.02;
const IAP_MID: f64 = 0.12;
const IAP_HIGH: f64 = 0.50;
const CONFIDENCE_CAP: u32 = 95;

#[derive(Debug, Clone)]
pub struct EstimateInput {
    pub store: Store,
    pub country: String,
    pub app_id: String,
    pub name: Option<String>,
    pub chart_rank: Option<u32>,
    pub chart_kind: Option<ChartKind>,
    pub grossing_rank: Option<u32>,
    pub rating: Option<f64>,
    pub rating_count: Option<i64>,
    pub rating_velocity_per_day: Option<f64>,
    pub velocity_window_days: Option<f64>,
    pub install_bucket: Option<String>,
    pub install_low: Option<i64>,
    pub install_high: Option<i64>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub has_iap: Option<bool>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CountBand {
    pub low: i64,
    pub mid: i64,
    pub high: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct MoneyBand {
    pub low: f64,
    pub mid: f64,
    pub high: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Observed {
    pub chart_rank: Option<u32>,
    pub chart_kind: Option<ChartKind>,
    pub grossing_rank: Option<u32>,
    pub rating: Option<f64>,
    pub rating_count: Option<i64>,
    pub rating_velocity_per_day: Option<f64>,
    pub velocity_window_days: Option<f64>,
    pub install_bucket: Option<String>,
    pub install_low: Option<i64>,
    pub install_high: Option<i64>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub has_iap: Option<bool>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Modeled {
    pub daily_downloads: Option<CountBand>,
    pub daily_revenue_usd: Option<MoneyBand>,
    pub revenue_basis: String,
    pub assumptions: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Confidence {
    pub score: u32,
    pub max_score: u32,
    pub label: String,
    pub inputs_used: Vec<String>,
    pub inputs_missing: Vec<String>,
    pub explanation: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Estimate {
    pub store: Store,
    pub country: String,
    pub app_id: String,
    pub name: Option<String>,
    pub observed: Observed,
    pub modeled: Modeled,
    pub confidence: Confidence,
}

impl EstimateInput {
    pub fn bare(store: Store, country: &str, app_id: &str) -> Self {
        Self {
            store,
            country: country.to_string(),
            app_id: app_id.to_string(),
            name: None,
            chart_rank: None,
            chart_kind: None,
            grossing_rank: None,
            rating: None,
            rating_count: None,
            rating_velocity_per_day: None,
            velocity_window_days: None,
            install_bucket: None,
            install_low: None,
            install_high: None,
            price_cents: None,
            currency: None,
            has_iap: None,
            version: None,
        }
    }
}

pub fn estimate(input: &EstimateInput) -> Estimate {
    let mut assumptions = Vec::new();
    let mut notes = Vec::new();
    let factor = country_factor(&input.country);
    let mut used_chart = false;
    let mut used_velocity = false;
    let mut used_grossing = false;

    let mut parts = Vec::new();
    if let (Some(rank), Some(kind)) = (input.chart_rank.filter(|r| *r >= 1), input.chart_kind) {
        if kind != ChartKind::TopGrossing {
            let chart_factor = if kind == ChartKind::TopPaid {
                PAID_CHART_FACTOR
            } else {
                1.0
            };
            parts.push(chart_downloads(rank, chart_factor, factor));
            used_chart = true;
            assumptions.push(format!(
                "daily download mid = 150000 * rank^-0.85 * country factor * {chart_factor:.2} ({kind} chart; top-paid uses 0.07; top-grossing is not converted into downloads)"
            ));
        }
    }
    if let Some(velocity) = input.rating_velocity_per_day {
        if velocity >= 0.0 {
            parts.push(velocity_downloads(velocity));
            used_velocity = true;
            assumptions.push(
                "rating velocity assumes 2% of downloads leave a rating (low band uses 6%, high band uses 0.8%); that rate is not observed".into(),
            );
            notes.push(
                "rating velocity is the change between observed rating counts divided by elapsed days; stores do not publish it".into(),
            );
        } else {
            notes.push(
                "the observed rating count fell over the window, so velocity was not used".into(),
            );
        }
    }

    let downloads = match parts.as_slice() {
        [] => None,
        [one] => Some(*one),
        [chart, velocity, ..] => Some(blend(chart, velocity)),
    };
    if downloads.is_some() {
        assumptions.push(format!(
            "country factor for {} is {factor:.2}, where 1.00 is the US baseline; other countries are rough store-size assumptions",
            input.country
        ));
    }
    if parts.len() >= 2 {
        notes.push(
            "when chart rank and rating velocity both exist, the mid is a 65/35 blend and the low/high ends are the wider of the two bands".into(),
        );
    }

    let grossing_rank = input.grossing_rank.filter(|r| *r >= 1).or_else(|| {
        if input.chart_kind == Some(ChartKind::TopGrossing) {
            input.chart_rank.filter(|r| *r >= 1)
        } else {
            None
        }
    });

    let price = input.price_cents.map(|cents| cents as f64 / 100.0);
    let currency_usd = input
        .currency
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("USD"));
    let (revenue, basis) = revenue_band(
        input,
        downloads.as_ref(),
        grossing_rank,
        price,
        currency_usd,
        factor,
        &mut RevenueCtx {
            assumptions: &mut assumptions,
            notes: &mut notes,
            used_grossing: &mut used_grossing,
        },
    );

    if downloads.is_none() && input.install_bucket.is_some() {
        notes.push(
            "a Play install bucket is a lifetime range, so no daily download number is inferred from it".into(),
        );
    }
    let mut disagree = false;
    if let (Some(dl), Some(high)) = (downloads.as_ref(), input.install_high) {
        if high > 0 && (dl.mid as f64) * 365.0 > (high as f64) * 2.0 {
            notes.push(format!(
                "modeled daily downloads annualized at the mid band ({}/year) exceed twice the next install-bucket threshold ({high}); the bucket lags and the daily band was not capped",
                dl.mid.saturating_mul(365)
            ));
            disagree = true;
        }
    }
    if downloads.is_none() && revenue.is_none() && input.install_bucket.is_none() {
        notes.push(
            "no chart rank or rating velocity was available, so daily downloads and revenue are withheld".into(),
        );
    }

    let mut score: u32 = 0;
    if used_chart {
        score += 35;
    }
    if used_grossing {
        score += 20;
    }
    if used_velocity {
        score += 25;
    }
    if input.rating_count.is_some() {
        score += 8;
    }
    if input.install_bucket.is_some() {
        score += 8;
    }
    if input.price_cents.is_some() {
        score += 5;
    }
    if input.has_iap.is_some() {
        score += 5;
    }
    if disagree {
        score = score.saturating_sub(10);
    }
    score = score.min(CONFIDENCE_CAP);

    let mut inputs_used = Vec::new();
    let mut inputs_missing = Vec::new();
    push_flag(
        &mut inputs_used,
        &mut inputs_missing,
        "chart_rank",
        used_chart,
    );
    push_flag(
        &mut inputs_used,
        &mut inputs_missing,
        "grossing_rank",
        used_grossing,
    );
    let velocity_known = input.rating_velocity_per_day.is_some();
    if used_velocity {
        inputs_used.push("rating_velocity".into());
    } else if !velocity_known {
        inputs_missing.push("rating_velocity".into());
    }
    push_flag(
        &mut inputs_used,
        &mut inputs_missing,
        "rating_count",
        input.rating_count.is_some(),
    );
    push_flag(
        &mut inputs_used,
        &mut inputs_missing,
        "install_bucket",
        input.install_bucket.is_some(),
    );
    push_flag(
        &mut inputs_used,
        &mut inputs_missing,
        "price",
        input.price_cents.is_some(),
    );
    push_flag(
        &mut inputs_used,
        &mut inputs_missing,
        "iap_flag",
        input.has_iap.is_some(),
    );

    let label = confidence_label(score);
    let used_text = if inputs_used.is_empty() {
        "none".to_string()
    } else {
        inputs_used.join(", ")
    };
    let missing_text = if inputs_missing.is_empty() {
        "none".to_string()
    } else {
        inputs_missing.join(", ")
    };
    let mut explanation = format!(
        "Confidence {score}/{CONFIDENCE_CAP} ({label}). Used: {used_text}. Missing: {missing_text}."
    );
    if !notes.is_empty() {
        explanation.push(' ');
        explanation.push_str(&notes.join(" "));
    }
    explanation.push_str(" Bands are a model, not a measurement.");

    Estimate {
        store: input.store,
        country: input.country.clone(),
        app_id: input.app_id.clone(),
        name: input.name.clone(),
        observed: Observed {
            chart_rank: input.chart_rank,
            chart_kind: input.chart_kind,
            grossing_rank: input.grossing_rank.or(grossing_rank),
            rating: input.rating,
            rating_count: input.rating_count,
            rating_velocity_per_day: input.rating_velocity_per_day.map(round3),
            velocity_window_days: input.velocity_window_days.map(round3),
            install_bucket: input.install_bucket.clone(),
            install_low: input.install_low,
            install_high: input.install_high,
            price_cents: input.price_cents,
            currency: input.currency.clone(),
            has_iap: input.has_iap,
            version: input.version.clone(),
        },
        modeled: Modeled {
            daily_downloads: downloads,
            daily_revenue_usd: revenue,
            revenue_basis: basis,
            assumptions,
            notes,
        },
        confidence: Confidence {
            score,
            max_score: CONFIDENCE_CAP,
            label: label.to_string(),
            inputs_used,
            inputs_missing,
            explanation,
        },
    }
}

struct RevenueCtx<'a> {
    assumptions: &'a mut Vec<String>,
    notes: &'a mut Vec<String>,
    used_grossing: &'a mut bool,
}

fn revenue_band(
    input: &EstimateInput,
    downloads: Option<&CountBand>,
    grossing_rank: Option<u32>,
    price: Option<f64>,
    currency_usd: bool,
    factor: f64,
    ctx: &mut RevenueCtx<'_>,
) -> (Option<MoneyBand>, String) {
    if let Some(rank) = grossing_rank {
        *ctx.used_grossing = true;
        ctx.assumptions.push(format!(
            "grossing-rank developer-net mid = {GROSS_A:.0} * rank^-0.95 * country factor {factor:.2}; low is 0.30x and high is 3.00x because the curve is only an order of magnitude. The anchor is one public data point (ChatGPT, Appfigures, Jan 2026), not a fit"
        ));
        ctx.notes.push(
            "a grossing rank is not also multiplied by the IAP-per-download assumption; that would double count".into(),
        );
        return (
            Some(grossing_revenue(rank, factor)),
            "grossing_rank_curve".into(),
        );
    }
    let Some(dl) = downloads else {
        return (None, "none".into());
    };
    let Some(price) = price else {
        ctx.notes
            .push("price was not observed, so paid revenue was withheld".into());
        return (None, "none".into());
    };
    if price > 0.0 && !currency_usd {
        let cur = input.currency.as_deref().unwrap_or("unknown");
        ctx.notes.push(format!(
            "price is in {cur} and was not FX-converted, so it is not reported as USD revenue"
        ));
        return (None, "none".into());
    }
    if price > 0.0 {
        let paid = scale_money(dl, price * STORE_NET, price * STORE_NET, price * STORE_NET);
        ctx.assumptions.push(
            "paid net = downloads * price * 0.70, using the standard 30% store fee rather than the small-business program".into(),
        );
        if input.has_iap == Some(true) {
            ctx.assumptions.push(iap_assumption());
            return (
                Some(add_money(paid, iap_money(dl))),
                "paid_net_plus_iap_assumption".into(),
            );
        }
        return (Some(paid), "paid_net".into());
    }
    if input.has_iap == Some(true) {
        ctx.assumptions.push(iap_assumption());
        return (Some(iap_money(dl)), "iap_assumption".into());
    }
    ctx.notes
        .push("no positive price, IAP flag, or grossing rank. Ad revenue is not estimated.".into());
    (None, "none".into())
}

fn iap_assumption() -> String {
    "IAP net per download is an assumption of $0.02 / $0.12 / $0.50 (low/mid/high), not observed revenue".into()
}

fn chart_downloads(rank: u32, chart_factor: f64, country: f64) -> CountBand {
    let mid = US_TOP_FREE_A * (rank as f64).powf(US_TOP_FREE_B) * chart_factor * country;
    finish_counts(mid * CHART_LOW, mid, mid * CHART_HIGH)
}

fn velocity_downloads(per_day: f64) -> CountBand {
    finish_counts(per_day * (100.0 / 6.0), per_day * 50.0, per_day * 125.0)
}

fn grossing_revenue(rank: u32, country: f64) -> MoneyBand {
    let mid = GROSS_A * (rank as f64).powf(GROSS_B) * country;
    MoneyBand {
        low: round2(mid * 0.30),
        mid: round2(mid),
        high: round2(mid * 3.0),
    }
}

fn blend(chart: &CountBand, velocity: &CountBand) -> CountBand {
    let mid = (65 * chart.mid + 35 * velocity.mid) / 100;
    let low = chart.low.min(velocity.low).max(0);
    let high = chart.high.max(velocity.high).max(mid);
    CountBand {
        low,
        mid: mid.max(low),
        high,
    }
}

fn scale_money(dl: &CountBand, low: f64, mid: f64, high: f64) -> MoneyBand {
    MoneyBand {
        low: round2(dl.low as f64 * low),
        mid: round2(dl.mid as f64 * mid),
        high: round2(dl.high as f64 * high),
    }
}

fn iap_money(dl: &CountBand) -> MoneyBand {
    scale_money(dl, IAP_LOW, IAP_MID, IAP_HIGH)
}

fn add_money(a: MoneyBand, b: MoneyBand) -> MoneyBand {
    MoneyBand {
        low: round2(a.low + b.low),
        mid: round2(a.mid + b.mid),
        high: round2(a.high + b.high),
    }
}

fn finish_counts(low: f64, mid: f64, high: f64) -> CountBand {
    let low = low.max(0.0).round() as i64;
    let mid = mid.max(0.0).round() as i64;
    let high = high.max(0.0).round() as i64;
    CountBand {
        low,
        mid: mid.max(low),
        high: high.max(mid.max(low)),
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1_000.0).round() / 1_000.0
}

pub fn country_factor(country: &str) -> f64 {
    match country.to_ascii_lowercase().as_str() {
        "us" => 1.0,
        "jp" => 0.30,
        "gb" | "uk" => 0.22,
        "de" => 0.18,
        "in" => 0.16,
        "br" | "fr" => 0.14,
        "ca" | "kr" => 0.12,
        "au" => 0.10,
        "mx" => 0.08,
        _ => 0.10,
    }
}

fn confidence_label(score: u32) -> &'static str {
    match score {
        0..=30 => "low",
        31..=60 => "medium",
        61..=80 => "medium-high",
        _ => "high",
    }
}

fn push_flag(used: &mut Vec<String>, missing: &mut Vec<String>, name: &str, present: bool) {
    if present {
        used.push(name.to_string());
    } else {
        missing.push(name.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us_free_rank(rank: u32) -> EstimateInput {
        let mut input = EstimateInput::bare(Store::Ios, "us", "1");
        input.chart_rank = Some(rank);
        input.chart_kind = Some(ChartKind::TopFree);
        input.price_cents = Some(0);
        input.currency = Some("USD".into());
        input.has_iap = Some(false);
        input
    }

    #[test]
    fn us_top_free_rank_one_is_the_anchor() {
        let est = estimate(&us_free_rank(1));
        let dl = est.modeled.daily_downloads.unwrap();
        assert_eq!(
            dl,
            CountBand {
                low: 67_500,
                mid: 150_000,
                high: 330_000
            }
        );
        assert!(est.modeled.daily_revenue_usd.is_none());
        assert_eq!(est.modeled.revenue_basis, "none");
        assert!(est
            .modeled
            .notes
            .iter()
            .any(|n| n.contains("not estimated")));
        assert!(est.confidence.score <= 95);
    }

    #[test]
    fn lower_ranks_and_smaller_countries_download_less() {
        let us = estimate(&us_free_rank(10)).modeled.daily_downloads.unwrap();
        assert!(us.low < us.mid && us.mid < us.high);
        assert!((20_000..23_000).contains(&us.mid));
        let ca = {
            let mut input = us_free_rank(1);
            input.country = "ca".into();
            estimate(&input).modeled.daily_downloads.unwrap().mid
        };
        assert_eq!(ca, 18_000);
        let paid = {
            let mut input = us_free_rank(1);
            input.chart_kind = Some(ChartKind::TopPaid);
            estimate(&input).modeled.daily_downloads.unwrap()
        };
        assert_eq!(paid.mid, 10_500);
    }

    #[test]
    fn paid_usd_revenue_uses_the_store_fee() {
        let mut input = us_free_rank(1);
        input.price_cents = Some(100);
        input.has_iap = Some(false);
        let est = estimate(&input);
        assert_eq!(
            est.modeled.daily_revenue_usd.unwrap(),
            MoneyBand {
                low: 47_250.0,
                mid: 105_000.0,
                high: 231_000.0
            }
        );
        assert_eq!(est.modeled.revenue_basis, "paid_net");
    }

    #[test]
    fn non_usd_price_is_not_labeled_as_dollars() {
        let mut input = us_free_rank(1);
        input.price_cents = Some(100);
        input.currency = Some("EUR".into());
        let est = estimate(&input);
        assert!(est.modeled.daily_revenue_usd.is_none());
        assert!(est.modeled.notes.iter().any(|n| n.contains("EUR")));
    }

    #[test]
    fn iap_assumption_is_labeled_and_not_stacked_on_grossing() {
        let mut input = us_free_rank(1);
        input.has_iap = Some(true);
        let est = estimate(&input);
        assert_eq!(est.modeled.revenue_basis, "iap_assumption");
        assert_eq!(est.modeled.daily_revenue_usd.unwrap().mid, 18_000.0);
        assert!(est.modeled.assumptions.iter().any(|a| a.contains("0.12")));

        input.grossing_rank = Some(1);
        let est = estimate(&input);
        assert_eq!(est.modeled.revenue_basis, "grossing_rank_curve");
        assert_eq!(est.modeled.daily_revenue_usd.unwrap().mid, 1_500_000.0);
        assert_eq!(est.modeled.daily_revenue_usd.unwrap().low, 450_000.0);
        assert!(est.modeled.assumptions.iter().all(|a| !a.contains("$0.12")));
        assert!(est.modeled.daily_downloads.is_some());
    }

    #[test]
    fn grossing_rank_alone_does_not_invent_downloads() {
        let mut input = EstimateInput::bare(Store::Ios, "us", "1");
        input.chart_kind = Some(ChartKind::TopGrossing);
        input.chart_rank = Some(1);
        let est = estimate(&input);
        assert!(est.modeled.daily_downloads.is_none());
        assert_eq!(est.modeled.daily_revenue_usd.unwrap().high, 4_500_000.0);
        assert!(!est.confidence.inputs_used.iter().any(|s| s == "chart_rank"));
        assert!(est
            .confidence
            .inputs_used
            .iter()
            .any(|s| s == "grossing_rank"));
    }

    #[test]
    fn velocity_and_chart_blend_keeps_the_wider_band() {
        let mut input = EstimateInput::bare(Store::Android, "us", "com.example");
        input.rating_velocity_per_day = Some(100.0);
        let only = estimate(&input).modeled.daily_downloads.unwrap();
        assert_eq!(
            only,
            CountBand {
                low: 1_667,
                mid: 5_000,
                high: 12_500
            }
        );

        input.chart_rank = Some(1);
        input.chart_kind = Some(ChartKind::TopFree);
        let both = estimate(&input).modeled.daily_downloads.unwrap();
        assert_eq!(
            both,
            CountBand {
                low: 1_667,
                mid: 99_250,
                high: 330_000
            }
        );
    }

    #[test]
    fn negative_velocity_and_bucket_only_withhold_daily_numbers() {
        let mut input = EstimateInput::bare(Store::Android, "us", "com.example");
        input.rating_velocity_per_day = Some(-5.0);
        let est = estimate(&input);
        assert!(est.modeled.daily_downloads.is_none());
        assert!(est.modeled.notes.iter().any(|n| n.contains("fell")));

        let mut bucket = EstimateInput::bare(Store::Android, "us", "com.example");
        bucket.install_bucket = Some("1,000,000+".into());
        bucket.install_low = Some(1_000_000);
        bucket.install_high = Some(5_000_000);
        let est = estimate(&bucket);
        assert!(est.modeled.daily_downloads.is_none());
        assert_eq!(est.confidence.score, 8);
        assert!(est.modeled.notes.iter().any(|n| n.contains("lifetime")));
    }

    #[test]
    fn confidence_caps_at_95_and_bucket_disagreement_lowers_a_thin_score() {
        let mut full = us_free_rank(1);
        full.grossing_rank = Some(4);
        full.rating_velocity_per_day = Some(10.0);
        full.rating_count = Some(100);
        full.install_bucket = Some("10B+".into());
        full.install_high = None;
        full.has_iap = Some(true);
        let est = estimate(&full);
        assert_eq!(est.confidence.score, 95);
        assert_eq!(est.confidence.max_score, 95);
        assert_eq!(est.confidence.label, "high");

        let mut thin = us_free_rank(1);
        thin.install_bucket = Some("1,000,000+".into());
        thin.install_high = Some(5_000_000);
        thin.price_cents = None;
        thin.has_iap = None;
        let est = estimate(&thin);
        assert_eq!(est.confidence.score, 33);
        assert!(est.confidence.explanation.contains("not capped"));
    }
}
