use crate::ads::AdReport;
use crate::estimate::Estimate;
use crate::types::{
    AppRecord, ChartEntry, Keyword, KeywordCheck, KeywordRank, RanksReport, ReviewPage,
    SnapshotReport, WatchItem,
};
use crate::util::truncate_chars;

pub fn charts(rows: &[ChartEntry]) -> String {
    if rows.is_empty() {
        return "No chart rows returned.".into();
    }
    let mut lines = vec![format!(
        "{:<5} {:<28} {:<28} {}",
        "rank", "app id", "name", "developer"
    )];
    for row in rows {
        lines.push(format!(
            "{:<5} {:<28} {:<28} {}",
            row.rank,
            truncate_chars(&row.app.app_id, 28),
            truncate_chars(&row.app.name, 28),
            row.app.developer.as_deref().unwrap_or("—")
        ));
    }
    lines.join("\n")
}

pub fn apps(rows: &[AppRecord]) -> String {
    if rows.is_empty() {
        return "No apps returned.".into();
    }
    let mut lines = vec![format!(
        "{:<4} {:<28} {:<28} {:>6} {:>8}",
        "#", "app id", "name", "rating", "ratings"
    )];
    for (index, app) in rows.iter().enumerate() {
        lines.push(format!(
            "{:<4} {:<28} {:<28} {:>6} {:>8}",
            index + 1,
            truncate_chars(&app.app_id, 28),
            truncate_chars(&app.name, 28),
            app.rating
                .map(|n| format!("{n:.1}"))
                .unwrap_or_else(|| "—".into()),
            app.rating_count
                .map(|n| n.to_string())
                .unwrap_or_else(|| "—".into())
        ));
    }
    lines.join("\n")
}

pub fn app(app: &AppRecord) -> String {
    format!(
        "{}\n{} {} {}\ndeveloper: {}\nrating: {} ({})\nprice: {}\nversion: {}\ninstalls: {}\niap: {}\nads: {}\n{}",
        app.name,
        app.store,
        app.country,
        app.app_id,
        dash(app.developer.as_deref()),
        app.rating.map(|n| format!("{n:.2}")).unwrap_or_else(|| "—".into()),
        app.rating_count.map(|n| n.to_string()).unwrap_or_else(|| "—".into()),
        price(app.price_cents, app.currency.as_deref()),
        dash(app.version.as_deref()),
        dash(app.install_bucket.as_deref()),
        yes_no(app.has_iap),
        yes_no(app.contains_ads),
        app.store_url.as_deref().unwrap_or("")
    )
}

pub fn reviews(page: &ReviewPage) -> String {
    let mut lines = vec![
        format!(
            "{} {} {} via {}",
            page.store, page.country, page.app_id, page.source
        ),
        page.caveat.clone(),
    ];
    if page.reviews.is_empty() {
        lines.push("No reviews in this response.".into());
    }
    for review in &page.reviews {
        lines.push(format!(
            "[{}] {} — {}",
            review
                .rating
                .map(|n| n.to_string())
                .unwrap_or_else(|| "–".into()),
            review.author,
            review.title.as_deref().unwrap_or("(no title)")
        ));
        lines.push(format!("  {}", truncate_chars(&review.body, 180)));
    }
    lines.join("\n")
}

pub fn estimate(est: &Estimate) -> String {
    let dl = est
        .modeled
        .daily_downloads
        .map(|b| format!("{} – {} – {}", b.low, b.mid, b.high))
        .unwrap_or_else(|| "withheld".into());
    let rev = est
        .modeled
        .daily_revenue_usd
        .map(|b| format!("{:.2} – {:.2} – {:.2} USD", b.low, b.mid, b.high))
        .unwrap_or_else(|| "withheld".into());
    let mut lines = vec![
        format!(
            "{}  {} {} {}",
            est.name.as_deref().unwrap_or(&est.app_id),
            est.store,
            est.country,
            est.app_id
        ),
        String::new(),
        "Observed".into(),
        format!(
            "  chart        {}",
            match (est.observed.chart_kind, est.observed.chart_rank) {
                (Some(kind), Some(rank)) => format!("{kind} #{rank}"),
                _ => "—".into(),
            }
        ),
        format!(
            "  grossing     {}",
            est.observed
                .grossing_rank
                .map(|n| format!("#{n}"))
                .unwrap_or_else(|| "—".into())
        ),
        format!(
            "  rating       {} ({})",
            est.observed
                .rating
                .map(|n| format!("{n:.2}"))
                .unwrap_or_else(|| "—".into()),
            est.observed
                .rating_count
                .map(|n| n.to_string())
                .unwrap_or_else(|| "—".into())
        ),
        format!(
            "  velocity     {}",
            est.observed
                .rating_velocity_per_day
                .map(|n| format!(
                    "{n:.2}/day over {:.2} days",
                    est.observed.velocity_window_days.unwrap_or(0.0)
                ))
                .unwrap_or_else(|| "—".into())
        ),
        format!(
            "  installs     {}",
            dash(est.observed.install_bucket.as_deref())
        ),
        format!(
            "  price        {}",
            price(est.observed.price_cents, est.observed.currency.as_deref())
        ),
        format!("  iap          {}", yes_no(est.observed.has_iap)),
        format!("  version      {}", dash(est.observed.version.as_deref())),
        String::new(),
        "Modeled".into(),
        format!("  daily downloads   {dl}"),
        format!("  daily revenue     {rev}"),
        format!("  basis             {}", est.modeled.revenue_basis),
        format!(
            "  confidence        {}/{} {}",
            est.confidence.score, est.confidence.max_score, est.confidence.label
        ),
        format!("  {}", est.confidence.explanation),
    ];
    if !est.modeled.assumptions.is_empty() {
        lines.push("  assumptions".into());
        for item in &est.modeled.assumptions {
            lines.push(format!("    - {item}"));
        }
    }
    if !est.modeled.notes.is_empty() {
        lines.push("  notes".into());
        for item in &est.modeled.notes {
            lines.push(format!("    - {item}"));
        }
    }
    lines.join("\n")
}

pub fn watch(rows: &[WatchItem]) -> String {
    if rows.is_empty() {
        return "Nothing tracked yet.\nAdd one with: app-intel track add <id> --store ios --country us".into();
    }
    let mut lines = vec![
        "positive rank change means the app moved up".into(),
        format!(
            "{:<8} {:<6} {:<22} {:>6} {:>8} {:>10} {}",
            "store", "cc", "app", "rank", "change", "velocity", "version"
        ),
    ];
    for row in rows {
        lines.push(format!(
            "{:<8} {:<6} {:<22} {:>6} {:>8} {:>10} {}",
            row.store,
            row.country,
            truncate_chars(row.name.as_deref().unwrap_or(&row.app_id), 22),
            row.chart_rank
                .map(|n| n.to_string())
                .unwrap_or_else(|| "—".into()),
            row.rank_delta.map(signed).unwrap_or_else(|| "—".into()),
            row.rating_velocity_per_day
                .map(|n| format!("{n:.1}"))
                .unwrap_or_else(|| "—".into()),
            if row.version_changed {
                "changed".to_string()
            } else {
                dash(row.version.as_deref())
            }
        ));
    }
    lines.join("\n")
}

pub fn keywords(rows: &[Keyword]) -> String {
    if rows.is_empty() {
        return "No keywords yet.".into();
    }
    let mut lines = vec![format!(
        "{:>4} {:<8} {:<5} {:<20} {:<16} {:>6} {:>8}",
        "id", "store", "cc", "term", "app", "rank", "change"
    )];
    for row in rows {
        lines.push(format!(
            "{:>4} {:<8} {:<5} {:<20} {:<16} {:>6} {:>8}",
            row.id,
            row.store,
            row.country,
            truncate_chars(&row.term, 20),
            truncate_chars(&row.app_id, 16),
            row.latest_rank
                .map(|n| n.to_string())
                .unwrap_or_else(|| "—".into()),
            row.rank_delta.map(signed).unwrap_or_else(|| "—".into())
        ));
    }
    lines.join("\n")
}

pub fn checks(rows: &[KeywordCheck]) -> String {
    if rows.is_empty() {
        return "No keywords to check.".into();
    }
    let mut lines = Vec::new();
    for row in rows {
        lines.push(format!(
            "#{} {} {} {:?} -> rank {} ({}) delta {}",
            row.keyword_id,
            row.store,
            row.term,
            row.app_id,
            row.rank
                .map(|n| n.to_string())
                .unwrap_or_else(|| "not in top results".into()),
            row.rank_source,
            row.rank_delta.map(signed).unwrap_or_else(|| "—".into())
        ));
        lines.push(format!("  {}", row.caveat));
    }
    lines.join("\n")
}

pub fn history(rows: &[KeywordRank]) -> String {
    if rows.is_empty() {
        return "No rank history yet.".into();
    }
    let mut lines = vec![format!("{:<28} {:>6} {:>8}", "captured", "rank", "results")];
    for row in rows {
        lines.push(format!(
            "{:<28} {:>6} {:>8}",
            row.captured_at,
            row.rank
                .map(|n| n.to_string())
                .unwrap_or_else(|| "—".into()),
            row.result_count
        ));
    }
    lines.join("\n")
}

pub fn snapshot(report: &SnapshotReport) -> String {
    let mut lines = vec![format!(
        "snapshot {}\napps ok {} failed {}\nkeywords ok {} failed {}\ncharts fetched {}",
        report.captured_at,
        report.apps_ok,
        report.apps_failed,
        report.keywords_ok,
        report.keywords_failed,
        report.charts_fetched
    )];
    for err in &report.errors {
        lines.push(format!("error: {err}"));
    }
    lines.join("\n")
}

pub fn ads(report: &AdReport) -> String {
    let count = report
        .active_creative_count
        .map(|n| {
            if report.active_creative_count_is_lower_bound {
                format!("at least {n}")
            } else {
                n.to_string()
            }
        })
        .unwrap_or_else(|| "—".into());
    let mut lines = vec![
        format!("{} {}", report.query, report.country),
        format!("meta status: {}", report.meta_api_status),
        format!("active creatives: {count}"),
    ];
    for link in &report.lookup_urls {
        lines.push(format!("{}: {}", link.name, link.url));
    }
    for note in &report.notes {
        lines.push(note.clone());
    }
    if let Some(err) = &report.error {
        lines.push(format!("error: {err}"));
    }
    lines.join("\n")
}

pub fn ranks(report: &RanksReport) -> String {
    format!(
        "{}\n\nApps\n{}\n\nKeywords\n{}",
        report.note,
        watch(&report.apps),
        keywords(&report.keywords)
    )
}

fn dash(value: Option<&str>) -> String {
    value.filter(|s| !s.is_empty()).unwrap_or("—").to_string()
}

fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

fn price(cents: Option<i64>, currency: Option<&str>) -> String {
    match cents {
        Some(cents) => format!("{:.2} {}", cents as f64 / 100.0, currency.unwrap_or("")),
        None => "—".into(),
    }
}

fn signed(n: i64) -> String {
    if n > 0 {
        format!("+{n}")
    } else {
        n.to_string()
    }
}
