# app-intel

Local App Store and Google Play tracker. One Rust binary, one SQLite file, no Docker, Postgres, Node, or headless browser.

It keeps **observed** store fields (chart rank, rating count, rating velocity, install bucket, price, IAP badge) separate from **modeled** download and revenue bands. Every band is low / mid / high, with the assumptions written next to it. Ad spend is never estimated.

## Install on macOS

```bash
cargo build --release
cargo install --path . --locked
```

`cargo install` puts `app-intel` on `~/.cargo/bin`. A debug tree plus a release tree is large. On a tight disk, drop the build cache before a rebuild:

```bash
cargo clean
cargo build --release
```

You can also point the build at a larger volume:

```bash
CARGO_TARGET_DIR=/Volumes/big/app-intel-target cargo build --release
```

The release profile uses thin LTO, one codegen unit, `opt-level = 3`, and a stripped binary.

## Database

Default path:

- macOS: `~/Library/Application Support/app-intel/app-intel.db`
- elsewhere: `~/.local/share/app-intel/app-intel.db`

Override with `--db` or `APP_INTEL_DB`. SQLite runs in WAL mode with a ~2 MiB page cache, mmap disabled, and temp tables on disk so the process stays small.

## CLI

```bash
app-intel charts --store ios --country us --kind top-free --limit 25
app-intel charts --store android --country us --kind top-grossing --genre finance
app-intel search "notes" --store ios --country us
app-intel app 310633997 --store ios --country us
app-intel reviews 310633997 --store ios --country us
app-intel estimate 310633997 --store ios --country us --json

app-intel track add 310633997 --store ios --country us --label "WhatsApp"
app-intel track list
app-intel watchlist
app-intel movers
app-intel ranks
app-intel track remove 310633997 --store ios --country us

app-intel keyword add "habit tracker" --store ios --country us --app 310633997
app-intel keyword check
app-intel keyword history --id 1
app-intel snapshot
app-intel chart-snapshot --stores ios,android --countries us,ca,gb,au

app-intel ads "acme" --country us
app-intel serve --bind 127.0.0.1:43210
```

Add `--json` for machine-readable output. `--db PATH` selects the SQLite file.

iOS keyword rank is the **iTunes Search API position**, a public proxy, not a rank measured on a device. Android rank is the order of the public Play search HTML. Both caveats are in the command output.

iOS charts come from the App Store RSS feed (`itunes.apple.com/{country}/rss/top{free,paid,grossing}applications`), which serves all three chart kinds and genre charts. The newer `rss.marketingtools.apple.com` v2 feed has no top-grossing or genre charts.

`snapshot` saves whatever it fetched, prints each failed fetch, and exits 1 if anything failed, so a cron job or agent can tell a partial run from a clean one.

`chart-snapshot` saves the day's top grossing chart, overall and for every genre, per store and country (the defaults above: 176 charts, about 14,000 ranks, in under half a minute). The stores publish only the top 100, so an app below it has no rank and no modeled revenue; the saved days let the Trends page show where such an app last ranked here and its best rank abroad over the last week. Reading the charts through the page or the MCP saves them too. To run it daily at 09:30 through a LaunchAgent (a sleeping Mac runs it on wake):

```sh
sh scripts/install-chart-snapshot.sh            # install or refresh
sh scripts/install-chart-snapshot.sh --remove   # uninstall
```

### What the estimate is

| Input | Role |
| --- | --- |
| Top-free / top-paid rank | Download mid = `150000 * rank^-0.85`, times a country factor and `0.07` on the paid chart. Low is 0.45×, high is 2.2×. |
| Top-grossing rank | Revenue only. Mid = `1500000 * rank^-0.95` developer-net USD/day. Low 0.30×, high 3×. It is not turned into downloads. The anchor comes from one public figure (Appfigures: ChatGPT, US #1 grossing, about $224M/month net worldwide in Jan 2026, 38% from the US); the exponent is not calibrated. |
| Rating velocity | Change in observed rating count ÷ days. Assumes 2% of downloads leave a rating (low band 6%, high band 0.8%). |
| Install bucket | Lifetime Play range. It does not become a daily download number. |
| Price in USD | Net = downloads × price × 0.70. Non-USD prices are not labeled as dollars. |
| IAP badge | Assumption of $0.02 / $0.12 / $0.50 net per download. Not stacked on a grossing-rank curve. |

Confidence is at most 95. Ads are out of the revenue model.

## Local API and dashboard

```bash
app-intel serve --bind 127.0.0.1:43210
```

Open [http://127.0.0.1:43210](http://127.0.0.1:43210). The page is one embedded HTML file with four views: **Explore** (live grossing, free and paid charts by genre, with modeled revenue per app and a download-rank ÷ revenue-rank ratio), **Tracked** (your apps grouped by genre, with snapshot deltas), **Keywords** (search rank per term and app, with history) and **Ads** (Meta Ad Library creatives where Meta exposes them, plus lookup links). Useful routes:

```bash
curl 'http://127.0.0.1:43210/api/explore?store=ios&country=us&genre=finance&limit=100'
curl 'http://127.0.0.1:43210/api/charts?store=ios&country=us&kind=top-free&limit=10'
curl 'http://127.0.0.1:43210/api/search?q=notes&store=ios&country=us'
curl -X POST 'http://127.0.0.1:43210/api/track' \
  -H 'content-type: application/json' \
  -d '{"store":"ios","country":"us","app_id":"310633997","label":"WhatsApp"}'
curl 'http://127.0.0.1:43210/api/watchlist'
curl 'http://127.0.0.1:43210/api/estimate/ios/us/310633997'
curl -X POST 'http://127.0.0.1:43210/api/snapshot'
```

The server has no authentication. Keep the bind address on localhost.

## MCP

Newline-delimited JSON-RPC 2.0 on stdin/stdout. Content-Length framing is accepted too.

```json
{
  "mcpServers": {
    "app-intel": {
      "command": "app-intel",
      "args": ["mcp"],
      "env": {
        "META_AD_LIBRARY_TOKEN": ""
      }
    }
  }
}
```

Tools: `search_apps`, `get_app`, `get_charts`, `get_reviews`, `estimate_app`, `list_tracked`, `track_app`, `check_keyword_ranks`, `get_ad_proxies`, `find_niches`, `trend_apps`, `whop_trends`, `whop_trend_apps`.

Codex (`~/.codex/config.toml`) and Grok (`~/.grok/config.toml`) take the same server as TOML:

```toml
[mcp_servers.app-intel]
command = "app-intel"
args = ["mcp"]
```

Claude Code: `claude mcp add app-intel -- app-intel mcp`.

### Niche ideas

- `find_niches` ranks genres for one store and country. Per genre it counts apps that earn far above their download rank (genre download rank ÷ genre grossing rank ≥ 3), top-25 earners rated under 4.0, and paid-upfront earners. It also sums modeled revenue for the genre's apps on the overall top grossing chart and gives the top three's share of it. Sort by `small_audience`, `revenue`, `weak_incumbents` or `fragmented`.
- Dollars come only from overall grossing ranks, because the revenue curve is fitted to overall ranks. Apps below the overall top 100 get `revenue_under_usd_per_day`, the modeled figure for overall rank 100. On Google Play the games chart counts as overall, because Play's all-apps chart leaves games out.
- The first call per store and country reads the overall charts and every genre's charts at depth 100. That takes from a few seconds to about a minute on iOS, and the result is reused for 30 minutes.
- `trend_apps` searches the store for up to 10 terms and places each result on those charts. It shows how many results earn, their earn ratio, and their modeled revenue.

### Whop trends

- `whop_trends` reads Whop's public platform trends report (`/api/v1/stats/reports/platform_trends?mode=public`). It reports revenue, businesses, new businesses, customers and Whop index, summed over all Whop businesses. It breaks them down by industry, product category or business type, with growth against the previous 7, 30 or 90 days.
- No Whop API key is used or read. Whop answers a company key on this report with 403, and a company key only sees that company's own payments.
- `business_type` keeps one Whop business model; `software` and `education` give the most app-shaped trends. Whop leaves out rows too small to publish.
- `whop_trend_apps` takes the top Whop trends and runs `trend_apps` on each trend's name. It shows which kinds of trend already have earning apps and which have none.

## Ads

`META_AD_LIBRARY_TOKEN` enables the public Meta Ad Library API (`ads_archive`). Without it, the command still records the public Meta Ad Library and Google Ads Transparency URLs. The count is a count of archive rows, and it is marked as a lower bound when paging stops early. Dollar spend is not estimated.

Meta's API returns commercial ads only when they reached the EU or the UK; anywhere else it returns political and issue ads alone. So with a token, an EU or UK country lists creatives (page, text, platforms, start date, public ad link), and any other country records the lookup links without calling the API. The link for each ad is the public Ad Library page, never the API snapshot URL, so the token stays out of stored data and the page.

## Offline fixtures

Set `APP_INTEL_HTTP_FIXTURES` to a JSON file to avoid the network. The first matching `contains` substring of the URL or POST body wins.

```json
{
  "routes": [
    {"contains": "itunes.apple.com/lookup", "status": 200, "body": "{\"resultCount\":0,\"results\":[]}"}
  ]
}
```

`cargo test` uses in-process mocks and does not call Apple, Google, or Meta.

## Tests

Needs a current stable Rust. This tree was built with rustc 1.100; several dependencies need 1.88 or newer.

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Measured on Linux x86_64 with that release profile (macOS will differ a little because of the allocator and dynamic linker):

| Check | Result |
| --- | --- |
| Stripped binary | 6,716,392 bytes (6.4 MiB) |
| `app-intel --help` | median 1.0 ms, p90 1.1 ms over 25 runs |
| `app-intel track list` on an empty db | median 1.8 ms over 25 runs |
| `serve` RSS, idle | 6.8 MiB (3 threads) |
| RSS after one local health request | 7.1 MiB |
| RSS after fetching the US iOS top-free chart | 8.5 MiB |

SQLite is opened with `journal_mode=WAL`, `cache_size=-2000` (~2 MiB), `mmap_size=0`, and `temp_store=FILE`.
