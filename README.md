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

app-intel ads "acme" --country us
app-intel serve --bind 127.0.0.1:43210
```

Add `--json` for machine-readable output. `--db PATH` selects the SQLite file.

iOS keyword rank is the **iTunes Search API position**, a public proxy, not a rank measured on a device. Android rank is the order of the public Play search HTML. Both caveats are in the command output.

### What the estimate is

| Input | Role |
| --- | --- |
| Top-free / top-paid rank | Download mid = `150000 * rank^-0.85`, times a country factor and `0.07` on the paid chart. Low is 0.45×, high is 2.2×. |
| Top-grossing rank | Revenue only. Mid = `80000 * rank^-0.95` developer-net USD/day. Low 0.30×, high 3×. It is not turned into downloads. |
| Rating velocity | Change in observed rating count ÷ days. Assumes 2% of downloads leave a rating (low band 6%, high band 0.8%). |
| Install bucket | Lifetime Play range. It does not become a daily download number. |
| Price in USD | Net = downloads × price × 0.70. Non-USD prices are not labeled as dollars. |
| IAP badge | Assumption of $0.02 / $0.12 / $0.50 net per download. Not stacked on a grossing-rank curve. |

Confidence is at most 95. Ads are out of the revenue model.

## Local API and dashboard

```bash
app-intel serve --bind 127.0.0.1:43210
```

Open [http://127.0.0.1:43210](http://127.0.0.1:43210). The page is one embedded HTML file. Useful routes:

```bash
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

Tools: `search_apps`, `get_app`, `get_charts`, `get_reviews`, `estimate_app`, `list_tracked`, `track_app`, `check_keyword_ranks`, `get_ad_proxies`.

## Ads

`META_AD_LIBRARY_TOKEN` enables the public Meta Ad Library API (`ads_archive`). Without it, the command still records the public Meta Ad Library and Google Ads Transparency URLs. The count is a count of archive rows, and it is marked as a lower bound when paging stops early. Dollar spend is not estimated.

## Revenue calibration

This offline tool prepares one labeled row per reporting week for a US iPhone
app. It needs Python 3.10+ and can optionally join the existing App Intel SQLite
database. The CSV is private sales data and stays separate from the dashboard's
public observations and modeled estimates.

1. In [App Store Connect](https://appstoreconnect.apple.com/), open **Trends → Sales and Trends Reports**.
2. Under **Summary Sales**, choose the vendor that owns the app and the **Weekly**
   period. Download one report per week. Start with the latest available week
   to verify the format, then collect the last 12 completed weeks. Apple's
   weekly files have names like `S_W_<vendor>_<date>.txt.gz`. Keep the original
   files or decompress them to tab-delimited `.txt`.
3. In **Apps → your app → App Information**, copy the numeric **Apple ID** and
   the **SKU**. The app's SKU identifies its in-app purchase and subscription
   rows through Apple's `Parent Identifier` field.

Apple documents the [download steps](https://developer.apple.com/help/app-store-connect/measure-app-performance/download-and-view-reports/)
and the [Summary Sales fields](https://developer.apple.com/help/app-store-connect/reference/reporting/summary-sales-report/).
This pilot uses the aggregate Summary Sales report and needs no API key,
Subscriber report, bank information, or Payments and Financial Reports export.

```bash
python3 scripts/revenue-calibration.py \
  --app-id YOUR_NUMERIC_APPLE_ID --sku YOUR_APP_SKU \
  --db "$HOME/Library/Application Support/app-intel/app-intel.db" \
  --output "$HOME/Library/Application Support/app-intel/weekly-calibration.csv" \
  "$HOME"/Downloads/S_W_*.txt.gz
```

Use explicit input paths if your Downloads folder has reports for multiple
vendors. Supply one vendor and one file per week for each run. Omit `--db` for
sales labels alone. The output path must be new and its directory must exist.

The importer keeps US iPhone transactions with USD proceeds and reports
first-time app units, total net store proceeds, and net subscription proceeds.
It uses Apple's per-unit proceeds and signed units, so a documented refund
subtracts money. Weeks without matching sales rows are skipped. Ambiguous
adjustments, missing device attribution for selected sales, and overlapping
report ranges stop the import for review. Summary Sales proceeds are
transaction-period figures before final fiscal settlement.

When available, the join includes overall grossing chart coverage and best
rank from App Intel's saved UTC days, plus rating changes within Apple's
Pacific Time reporting weeks. Missing evidence stays blank and coverage is
reported separately. Databases without saved chart history can still supply
ratings, while the chart fields stay blank. Existing `app-intel track add`
and `app-intel snapshot` commands can collect ratings for a known app. Historic
Apple reports pair only with dates for which observations actually exist.
This command prepares training data. It does not publish estimates or train a
model.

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
