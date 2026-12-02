use serde_json::Value;

use crate::error::{Error, Result};
use crate::http::HttpClient;
use crate::types::{AppRecord, ChartEntry, ChartKind, GenreChoice, Review, Store};
use crate::util::{
    cap_limit, html_unescape, json_f64, json_i64, parse_install_bucket, percent_encode,
    truncate_chars,
};

const CHART_TEMPLATE: &str = include_str!("play_chart_req.txt");

pub async fn search(
    http: &HttpClient,
    country: &str,
    term: &str,
    limit: u32,
) -> Result<Vec<AppRecord>> {
    let limit = cap_limit(limit, 50)?;
    let url = format!(
        "https://play.google.com/store/search?q={}&c=apps&hl=en&gl={country}",
        percent_encode(term)
    );
    let body = http.get(&url).await?.body;
    let mut rows = parse_search_html(&body, country);
    rows.truncate(limit as usize);
    Ok(rows)
}

pub async fn lookup(http: &HttpClient, country: &str, app_id: &str) -> Result<AppRecord> {
    let url = format!(
        "https://play.google.com/store/apps/details?id={}&hl=en&gl={country}",
        percent_encode(app_id)
    );
    let body = http.get(&url).await?.body;
    parse_details_html(&body, country, app_id)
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
        "https://play.google.com/_/PlayStoreUi/data/batchexecute?rpcids=vyAe2&source-path=%2Fstore%2Fapps&hl=en&gl={country}&authuser=0&soc-app=121&soc-platform=1&soc-device=1&rt=c"
    );
    let payload = CHART_TEMPLATE
        .replace("${num}", &limit.to_string())
        .replace("${collection}", kind.play_collection())
        .replace("${category}", genre.google);
    let body = http
        .post(
            &url,
            "application/x-www-form-urlencoded;charset=UTF-8",
            &payload,
        )
        .await?
        .body;
    let mut rows = parse_play_batch(&body, country)?;
    if rows.len() > limit as usize {
        rows.truncate(limit as usize);
    }
    Ok(rows)
}

pub async fn reviews(
    http: &HttpClient,
    country: &str,
    app_id: &str,
    limit: u32,
) -> Result<Vec<Review>> {
    let limit = cap_limit(limit, 20)?;
    let url = format!(
        "https://play.google.com/store/apps/details?id={}&hl=en&gl={country}",
        percent_encode(app_id)
    );
    let body = http.get(&url).await?.body;
    Ok(parse_reviews_html(&body, limit as usize))
}

pub fn parse_search_html(html: &str, country: &str) -> Vec<AppRecord> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let needle = "/store/apps/details?id=";
    let mut offset = 0;
    while let Some(rel) = html[offset..].find(needle) {
        let id_start = offset + rel + needle.len();
        let rest = &html[id_start..];
        let id_len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
            .unwrap_or(rest.len());
        let id = &rest[..id_len];
        offset = id_start + id_len.max(1);
        if id.is_empty() || !seen.insert(id.to_string()) {
            continue;
        }
        let window_end = (id_start + 4_000).min(html.len());
        let mut window = &html[id_start..window_end];
        if let Some(close) = window.find("</a>") {
            window = &window[..close];
        }
        let spans: Vec<String> = span_texts(window)
            .into_iter()
            .filter(|text| text.parse::<f64>().is_err())
            .collect();
        let mut app = AppRecord::new(
            Store::Android,
            country,
            id,
            spans.first().cloned().unwrap_or_else(|| id.to_string()),
        );
        app.developer = spans.get(1).cloned();
        app.rating = rated(window);
        app.icon_url = img_src_by_alt(window, "Thumbnail image");
        app.bundle_id = Some(id.to_string());
        app.store_url = Some(format!(
            "https://play.google.com/store/apps/details?id={id}&hl=en&gl={country}"
        ));
        out.push(app);
    }
    out
}

pub fn parse_details_html(html: &str, country: &str, app_id: &str) -> Result<AppRecord> {
    let mut app = AppRecord::new(Store::Android, country, app_id, String::new());
    if let Some(ld) = json_ld(html) {
        if let Some(name) = ld.get("name").and_then(Value::as_str) {
            app.name = html_unescape(name);
        }
        if let Some(desc) = ld.get("description").and_then(Value::as_str) {
            app.summary = Some(truncate_chars(&html_unescape(desc), 320));
        }
        if let Some(cat) = ld.get("applicationCategory").and_then(Value::as_str) {
            app.genre = Some(cat.to_string());
        }
        if let Some(image) = ld.get("image").and_then(Value::as_str) {
            app.icon_url = Some(image.to_string());
        }
        if let Some(name) = ld.pointer("/author/name").and_then(Value::as_str) {
            app.developer = Some(html_unescape(name));
        }
        if let Some(agg) = ld.get("aggregateRating") {
            app.rating = agg.get("ratingValue").and_then(json_f64);
            app.rating_count = agg.get("ratingCount").and_then(json_i64);
        }
        if let Some(offer) = ld
            .get("offers")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            if let Some(price) = offer.get("price").and_then(json_f64) {
                app.price_cents = Some((price * 100.0).round() as i64);
            }
            if let Some(cur) = offer.get("priceCurrency").and_then(Value::as_str) {
                app.currency = Some(cur.to_string());
            }
        }
    }
    if app.name.is_empty() {
        if let Some(name) = itemprop_name(html) {
            app.name = name;
        }
    }
    if app.name.is_empty() {
        return Err(Error::Parse(format!(
            "play details for {app_id} did not include an app name"
        )));
    }
    if app.developer.is_none() {
        app.developer = developer_from_html(html);
    }
    if let Some(bucket) = extract_install_text(html) {
        if let Some((low, high)) = parse_install_bucket(&bucket) {
            app.install_low = Some(low);
            app.install_high = high;
        }
        app.install_bucket = Some(bucket);
    }
    let iap = html.contains(">In-app purchases<") || html.contains(">In-app purchase<");
    let ads = html.contains(">Contains ads<");
    if iap || ads {
        app.has_iap = Some(iap);
        app.contains_ads = Some(ads);
    }
    app.updated_on = text_after_label(html, "Updated on");
    app.bundle_id = Some(app_id.to_string());
    app.store_url = Some(format!(
        "https://play.google.com/store/apps/details?id={app_id}&hl=en&gl={country}"
    ));
    Ok(app)
}

pub fn parse_reviews_html(html: &str, limit: usize) -> Vec<Review> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let key = "data-review-id=\"";
    let mut pos = 0;
    while let Some(rel) = html[pos..].find(key) {
        let abs = pos + rel + key.len();
        let Some(end_q) = html[abs..].find('"') else {
            break;
        };
        let id = &html[abs..abs + end_q];
        pos = abs + end_q + 1;
        if id.is_empty() || !seen.insert(id.to_string()) {
            continue;
        }
        let window_end = (abs + 15_000).min(html.len());
        let window = &html[abs..window_end];
        let Some(body) = review_body(window) else {
            continue;
        };
        out.push(Review {
            author: review_author(window).unwrap_or_else(|| "Unknown".into()),
            title: None,
            body,
            rating: review_stars(window),
            version: None,
            updated: review_date(window),
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Play's answer for a chart that has no apps, e.g. US top paid in Finance:
/// `[[null,null,null,[],false,[token]]]`. No cluster at `[0][1]` and an empty
/// list at `[0][3]`. Any other shape without an app list is still an error.
fn is_empty_play_chart(inner: &Value) -> bool {
    let Some(head) = inner.get(0) else {
        return false;
    };
    head.get(1).is_some_and(Value::is_null)
        && head
            .get(3)
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
}

pub fn parse_play_batch(body: &str, country: &str) -> Result<Vec<ChartEntry>> {
    let line = body
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with('['))
        .ok_or_else(|| Error::Parse("play chart response had no JSON payload".into()))?;
    let outer: Value = serde_json::from_str(line)
        .map_err(|err| Error::Parse(format!("play chart envelope: {err}")))?;
    let inner_s = outer
        .get(0)
        .and_then(|row| row.get(2))
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Parse("play chart envelope is missing its payload".into()))?;
    let inner: Value = serde_json::from_str(inner_s)
        .map_err(|err| Error::Parse(format!("play chart payload: {err}")))?;
    if is_empty_play_chart(&inner) {
        return Ok(Vec::new());
    }
    let apps = at(&inner, &[0, 1, 0, 28, 0])
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Parse("play chart response did not contain an app list".into()))?;
    let mut out = Vec::new();
    for (index, app) in apps.iter().enumerate() {
        let Some(id) = at(app, &[0, 0, 0]).and_then(Value::as_str) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let name = at(app, &[0, 3])
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_string();
        let mut record = AppRecord::new(Store::Android, country, id, name);
        record.developer = at(app, &[0, 14])
            .and_then(Value::as_str)
            .map(str::to_string);
        record.rating = at(app, &[0, 4, 1]).and_then(json_f64);
        record.icon_url = at(app, &[0, 1, 3, 2])
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(micros) = at(app, &[0, 8, 1, 0, 0]).and_then(json_i64) {
            record.price_cents = Some(micros / 10_000);
        }
        record.currency = at(app, &[0, 8, 1, 0, 1])
            .and_then(Value::as_str)
            .map(str::to_string);
        record.screenshots = at(app, &[0, 2])
            .and_then(Value::as_array)
            .map(|shots| {
                shots
                    .iter()
                    .filter_map(|shot| at(shot, &[3, 2]).and_then(Value::as_str))
                    .take(10)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        record.bundle_id = Some(id.to_string());
        record.store_url = Some(format!(
            "https://play.google.com/store/apps/details?id={id}&hl=en&gl={country}"
        ));
        out.push(ChartEntry {
            rank: index as u32 + 1,
            app: record,
        });
    }
    Ok(out)
}

fn at<'a>(value: &'a Value, path: &[usize]) -> Option<&'a Value> {
    let mut cur = value;
    for index in path {
        cur = cur.as_array()?.get(*index)?;
    }
    Some(cur)
}

fn json_ld(html: &str) -> Option<Value> {
    let key = "application/ld+json";
    let start = html.find(key)?;
    let after = &html[start + key.len()..];
    let gt = after.find('>')?;
    let rest = &after[gt + 1..];
    let end = rest.find("</script>")?;
    serde_json::from_str(rest[..end].trim()).ok()
}

fn itemprop_name(html: &str) -> Option<String> {
    let key = "itemprop=\"name\"";
    let start = html.find(key)?;
    let after = &html[start + key.len()..];
    let gt = after.find('>')?;
    let text = &after[gt + 1..];
    let end = text.find('<')?;
    let name = html_unescape(text[..end].trim());
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn developer_from_html(html: &str) -> Option<String> {
    let key = "/store/apps/developer?id=";
    let start = html.find(key)?;
    let rest = &html[start..start.saturating_add(600).min(html.len())];
    let span = rest.find("<span")?;
    let after = &rest[span..];
    let gt = after.find('>')?;
    let text = &after[gt + 1..];
    let end = text.find('<')?;
    let name = html_unescape(text[..end].trim());
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn extract_install_text(html: &str) -> Option<String> {
    let mut search = 0;
    while let Some(rel) = html[search..].find(">Downloads<") {
        let at = search + rel;
        let back = &html[at.saturating_sub(220)..at];
        if let Some(text) = last_text_node(back) {
            if looks_like_bucket(&text) {
                return Some(text);
            }
        }
        search = at + ">Downloads<".len();
    }
    None
}

fn looks_like_bucket(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty()
        && t.len() <= 20
        && t.chars().any(|c| c.is_ascii_digit())
        && t.chars().all(|c| {
            c.is_ascii_digit() || matches!(c, ',' | '.' | '+' | 'K' | 'M' | 'B' | 'k' | 'm' | 'b')
        })
}

fn last_text_node(html: &str) -> Option<String> {
    let mut last = None;
    let mut rest = html;
    while let Some(rel) = rest.find('>') {
        let after = &rest[rel + 1..];
        let Some(end) = after.find('<') else {
            break;
        };
        let text = html_unescape(after[..end].trim());
        if !text.is_empty() {
            last = Some(text);
        }
        rest = &after[end..];
    }
    last
}

fn text_after_label(html: &str, label: &str) -> Option<String> {
    let start = html.find(label)?;
    let rest = &html[start + label.len()..];
    let div = rest.find("</div>")?;
    let after = &rest[div + "</div>".len()..];
    let gt = after.find('>')?;
    let text = &after[gt + 1..];
    let end = text.find('<')?;
    let value = html_unescape(text[..end].trim());
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn span_texts(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(rel) = rest.find("<span") {
        let after = &rest[rel..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let text = &after[gt + 1..];
        let Some(end) = text.find('<') else {
            break;
        };
        let value = html_unescape(text[..end].trim());
        if !value.is_empty() && !value.eq_ignore_ascii_case("star") {
            out.push(value);
        }
        rest = &text[end..];
    }
    out
}

fn rated(html: &str) -> Option<f64> {
    let key = "Rated ";
    let start = html.find(key)?;
    let rest = &html[start + key.len()..];
    let end = rest.find(" star").unwrap_or(rest.len().min(8));
    rest[..end].trim().parse().ok()
}

fn img_src_by_alt(html: &str, alt: &str) -> Option<String> {
    let marker = format!("alt=\"{alt}\"");
    let at = html.find(&marker)?;
    let back_from = at.saturating_sub(500);
    let back = &html[back_from..at];
    if let Some(src) = attr_before(back, "src=\"") {
        return Some(src);
    }
    let forward = &html[at..at.saturating_add(400).min(html.len())];
    attr_before(forward, "src=\"")
}

fn attr_before(html: &str, attr: &str) -> Option<String> {
    let rel = html.rfind(attr)?;
    let value = &html[rel + attr.len()..];
    let end = value.find('"')?;
    Some(html_unescape(&value[..end]))
}

fn review_body(window: &str) -> Option<String> {
    let header = window.find("</header>")?;
    let after = &window[header + "</header>".len()..];
    let stop = after
        .find("people found this review")
        .unwrap_or(after.len().min(4_000));
    let chunk = &after[..stop];
    let gt = chunk.find('>')?;
    let text = &chunk[gt + 1..];
    let end = text.find("</div>").unwrap_or(text.len());
    let plain = html_unescape(strip_tags(&text[..end]).trim());
    if plain.chars().count() < 2 {
        None
    } else {
        Some(plain)
    }
}

fn review_author(window: &str) -> Option<String> {
    let img = window.find("<img")?;
    let after = &window[img..];
    let gt = after.find('>')?;
    let mut rest = &after[gt + 1..];
    while let Some(rel) = rest.find('>') {
        let text = &rest[rel + 1..];
        let Some(end) = text.find('<') else {
            break;
        };
        let value = html_unescape(text[..end].trim());
        if !value.is_empty()
            && value.len() < 80
            && !value.eq_ignore_ascii_case("star")
            && value.parse::<f64>().is_err()
        {
            return Some(value);
        }
        rest = &text[end..];
    }
    None
}

fn review_stars(window: &str) -> Option<u8> {
    let rating = rated(window)?.round() as u8;
    (1..=5).contains(&rating).then_some(rating)
}

fn review_date(window: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    for month in MONTHS {
        if let Some(at) = window.find(month) {
            let rest = &window[at..];
            let end = rest.find('<').unwrap_or(rest.len().min(32));
            let text = rest[..end].trim();
            if text.len() > month.len() + 3 && text.len() < 40 {
                return Some(text.to_string());
            }
        }
    }
    None
}

fn strip_tags(value: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in value.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn search_html_keeps_first_seen_order() {
        let html = r#"
        <a href="/store/apps/details?id=com.example.notes">
          <img alt="Thumbnail image" src="https://example/icon.png">
          <span>Example Notes</span><span>Example Dev</span>
          <span>4.5</span><div aria-label="Rated 4.5 stars out of five stars"></div>
        </a>
        <a href="/store/apps/details?id=com.example.notes">dup</a>
        <a href="/store/apps/details?id=com.other.app"><span>Other</span><span>Other Dev</span></a>
        "#;
        let rows = parse_search_html(html, "us");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].app_id, "com.example.notes");
        assert_eq!(rows[0].name, "Example Notes");
        assert_eq!(rows[0].developer.as_deref(), Some("Example Dev"));
        assert_eq!(rows[0].rating, Some(4.5));
        assert_eq!(
            rows[0].icon_url.as_deref(),
            Some("https://example/icon.png")
        );
        assert_eq!(rows[1].name, "Other");
    }

    #[test]
    fn details_html_reads_json_ld_installs_and_iap() {
        let html = r#"
        <script type="application/ld+json" nonce="x">{"@type":"SoftwareApplication","name":"Spotify","description":"Listen","applicationCategory":"MUSIC_AND_AUDIO","image":"https://example/icon","author":{"name":"Spotify AB"},"aggregateRating":{"ratingValue":"4.3","ratingCount":"1000"},"offers":[{"price":"0","priceCurrency":"USD"}]}</script>
        <a href="/store/apps/developer?id=Spotify+AB"><span>Spotify AB</span></a>
        <span class="UIuSk">Contains ads</span><span class="UIuSk">In-app purchases</span>
        <div class="ClM7O">1B+</div><div class="g1rdde">Downloads</div>
        <div class="lXlx5">Updated on</div><div class="xg1aie">Nov 30, 2026</div>
        "#;
        let app = parse_details_html(html, "us", "com.spotify.music").unwrap();
        assert_eq!(app.name, "Spotify");
        assert_eq!(app.developer.as_deref(), Some("Spotify AB"));
        assert_eq!(app.rating_count, Some(1000));
        assert_eq!(app.price_cents, Some(0));
        assert_eq!(app.currency.as_deref(), Some("USD"));
        assert_eq!(app.install_bucket.as_deref(), Some("1B+"));
        assert_eq!(app.install_low, Some(1_000_000_000));
        assert_eq!(app.has_iap, Some(true));
        assert_eq!(app.contains_ads, Some(true));
        assert_eq!(app.updated_on.as_deref(), Some("Nov 30, 2026"));
    }

    #[test]
    fn details_without_a_name_is_an_error() {
        let err = parse_details_html("<html></html>", "us", "com.missing").unwrap_err();
        assert!(matches!(err, Error::Parse(_)));
    }

    #[test]
    fn reviews_html_reads_author_stars_and_body() {
        let html = r#"
        <header data-review-id="abc"><img src="https://example/a"><div>A Google user</div>
        <div aria-label="Rated 2 stars out of five stars"></div><span>January 22, 2025</span></header>
        <div>I&#39;ve been loyal to Spotify.</div>
        <div data-review-id="abc">2 people found this review helpful</div>
        "#;
        let reviews = parse_reviews_html(html, 5);
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].author, "A Google user");
        assert_eq!(reviews[0].rating, Some(2));
        assert_eq!(reviews[0].body, "I've been loyal to Spotify.");
        assert_eq!(reviews[0].updated.as_deref(), Some("January 22, 2025"));
    }

    #[test]
    fn batch_chart_payload_reads_rank_price_and_skips_blank_ids() {
        let good = play_app("com.example.one", "One", "Dev", 4.8, 0, "USD");
        let blank = json!(null);
        let paid = play_app("com.example.paid", "Paid", "Dev", 4.2, 6_990_000, "USD");
        let body = batch_body(&json!([good, blank, paid]));
        let rows = parse_play_batch(&body, "ca").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].rank, 1);
        assert_eq!(rows[0].app.name, "One");
        assert_eq!(rows[0].app.price_cents, Some(0));
        assert_eq!(rows[0].app.country, "ca");
        assert_eq!(rows[1].rank, 3);
        assert_eq!(rows[1].app.price_cents, Some(699));
    }

    #[test]
    fn chart_with_no_apps_is_empty_not_an_error() {
        // Captured from play.google.com: US top paid, Finance, 2026-12-02.
        let body = ")]}'\n\n156\n[[\"wrb.fr\",\"vyAe2\",\"[[null,null,null,[],false,[\\\"qgIMCgoKBlNUUkVBTRoA\\\"]]]\",null,null,null,\"generic\"],[\"di\",74],[\"af.httprm\",73,\"-540096502929447573\",22]]\n25\n[[\"e\",4,null,null,192]]\n";
        let rows = parse_play_batch(body, "us").expect("an empty chart parses");
        assert!(rows.is_empty(), "expected no rows, got {}", rows.len());
    }

    #[test]
    fn unknown_chart_shape_is_still_an_error() {
        let encoded = serde_json::to_string(&json!([[null, ["changed"], null, []]])).unwrap();
        let outer = json!([["wrb.fr", "vyAe2", encoded]]);
        let body = format!(")]}}'\n\n10\n{}\n", serde_json::to_string(&outer).unwrap());
        let err = parse_play_batch(&body, "us").unwrap_err();
        assert!(
            err.to_string().contains("did not contain an app list"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn chart_template_keeps_its_placeholders() {
        assert!(CHART_TEMPLATE.starts_with("f.req="));
        assert!(CHART_TEMPLATE.contains("${num}"));
        assert!(CHART_TEMPLATE.contains("${collection}"));
        assert!(CHART_TEMPLATE.contains("${category}"));
    }

    fn play_app(
        id: &str,
        title: &str,
        dev: &str,
        score: f64,
        micros: i64,
        currency: &str,
    ) -> Value {
        let mut app = Value::Null;
        set_path(&mut app, &[0, 0, 0], json!(id));
        set_path(&mut app, &[0, 3], json!(title));
        set_path(&mut app, &[0, 14], json!(dev));
        set_path(&mut app, &[0, 4, 1], json!(score));
        set_path(&mut app, &[0, 8, 1, 0, 0], json!(micros));
        set_path(&mut app, &[0, 8, 1, 0, 1], json!(currency));
        set_path(&mut app, &[0, 1, 3, 2], json!("https://example/icon"));
        app
    }

    fn batch_body(apps: &Value) -> String {
        let mut inner = Value::Null;
        set_path(&mut inner, &[0, 1, 0, 28, 0], apps.clone());
        let encoded = serde_json::to_string(&inner).unwrap();
        let outer = json!([["wrb.fr", "vyAe2", encoded]]);
        format!(")]}}'\n\n10\n{}\n", serde_json::to_string(&outer).unwrap())
    }

    fn set_path(root: &mut Value, path: &[usize], value: Value) {
        let mut cur = root;
        for (pos, index) in path.iter().enumerate() {
            if !cur.is_array() {
                *cur = Value::Array(Vec::new());
            }
            let arr = cur.as_array_mut().unwrap();
            while arr.len() <= *index {
                arr.push(Value::Null);
            }
            if pos + 1 == path.len() {
                arr[*index] = value;
                return;
            }
            cur = &mut arr[*index];
        }
    }
}
