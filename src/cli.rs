use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::api;
use crate::db;
use crate::error::{Error, Result};
use crate::http::HttpClient;
use crate::intel::Intel;
use crate::mcp;
use crate::present;
use crate::types::{ChartKind, Store};

#[derive(Parser, Debug)]
#[command(
    name = "app-intel",
    version,
    about = "Local App Store and Google Play intelligence"
)]
pub struct Cli {
    /// SQLite path. Defaults to the platform data directory, or APP_INTEL_DB.
    #[arg(long, global = true)]
    pub db: Option<PathBuf>,

    /// Print JSON instead of a text table.
    #[arg(long, global = true)]
    pub json: bool,

    /// Maximum in-flight store requests. Values outside 1..=8 are clamped.
    #[arg(long, global = true, default_value_t = 4)]
    pub concurrency: usize,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Top charts for one store and country.
    Charts {
        #[arg(long)]
        store: String,
        #[arg(long, default_value = "us")]
        country: String,
        #[arg(long, default_value = "top-free")]
        kind: String,
        #[arg(long)]
        genre: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Search one store.
    Search {
        query: String,
        #[arg(long)]
        store: String,
        #[arg(long, default_value = "us")]
        country: String,
        #[arg(long, default_value_t = 25)]
        limit: u32,
    },
    /// Fetch one app.
    App {
        id: String,
        #[arg(long)]
        store: String,
        #[arg(long, default_value = "us")]
        country: String,
    },
    /// Recent public reviews.
    Reviews {
        id: String,
        #[arg(long)]
        store: String,
        #[arg(long, default_value = "us")]
        country: String,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// Observed fields plus modeled download and revenue bands.
    Estimate {
        id: String,
        #[arg(long)]
        store: String,
        #[arg(long, default_value = "us")]
        country: String,
    },
    /// Watchlist of competitor or own apps.
    Track {
        #[command(subcommand)]
        cmd: TrackCmd,
    },
    /// Keyword rank tracking.
    Keyword {
        #[command(subcommand)]
        cmd: KeywordCmd,
    },
    /// Refresh every tracked app and keyword.
    Snapshot,
    /// Save today's top grossing charts, overall and every genre, so an app
    /// that falls off a chart still shows where it last ranked. Run daily.
    ChartSnapshot {
        /// Comma-separated stores.
        #[arg(long, default_value = "ios,android")]
        stores: String,
        /// Comma-separated two-letter countries.
        #[arg(long, default_value = "us,ca,gb,au")]
        countries: String,
    },
    /// Ad-library counts and public lookup URLs. Never estimates spend.
    Ads {
        query: String,
        #[arg(long, default_value = "us")]
        country: String,
    },
    /// Tracked apps with the latest snapshot and deltas.
    Watchlist,
    /// Rank deltas for tracked apps and keywords.
    Ranks,
    /// Tracked apps sorted by rank improvement.
    Movers,
    /// Local JSON API and dashboard.
    Serve {
        #[arg(long, default_value = "127.0.0.1:43210")]
        bind: String,
    },
    /// MCP server on stdin/stdout.
    Mcp,
}

#[derive(Subcommand, Debug)]
pub enum TrackCmd {
    Add {
        id: String,
        #[arg(long)]
        store: String,
        #[arg(long, default_value = "us")]
        country: String,
        #[arg(long)]
        label: Option<String>,
    },
    List,
    Remove {
        id: String,
        #[arg(long)]
        store: String,
        #[arg(long, default_value = "us")]
        country: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum KeywordCmd {
    Add {
        term: String,
        #[arg(long)]
        store: String,
        #[arg(long, default_value = "us")]
        country: String,
        #[arg(long)]
        app: String,
    },
    List,
    Check {
        #[arg(long)]
        id: Option<i64>,
    },
    History {
        #[arg(long)]
        id: i64,
        #[arg(long, default_value_t = 100)]
        limit: u32,
    },
    Remove {
        #[arg(long)]
        id: i64,
    },
}

pub fn run_mcp(rt: &tokio::runtime::Runtime, cli: Cli) -> Result<()> {
    let intel = open(&cli)?;
    mcp::blocking_loop(rt, intel)
}

pub async fn dispatch(cli: Cli) -> Result<()> {
    let json = cli.json;
    let intel = open(&cli)?;
    match cli.command {
        Command::Charts {
            store,
            country,
            kind,
            genre,
            limit,
        } => {
            let rows = intel
                .charts(
                    Store::parse(&store)?,
                    &country,
                    ChartKind::parse(&kind)?,
                    genre.as_deref(),
                    limit,
                )
                .await?;
            emit(json, &rows, &present::charts(&rows))
        }
        Command::Search {
            query,
            store,
            country,
            limit,
        } => {
            let rows = intel
                .search(Store::parse(&store)?, &country, &query, limit)
                .await?;
            emit(json, &rows, &present::apps(&rows))
        }
        Command::App { id, store, country } => {
            let app = intel.app(Store::parse(&store)?, &country, &id).await?;
            emit(json, &app, &present::app(&app))
        }
        Command::Reviews {
            id,
            store,
            country,
            limit,
        } => {
            let page = intel
                .reviews(Store::parse(&store)?, &country, &id, limit)
                .await?;
            emit(json, &page, &present::reviews(&page))
        }
        Command::Estimate { id, store, country } => {
            let est = intel.estimate(Store::parse(&store)?, &country, &id).await?;
            emit(json, &est, &present::estimate(&est))
        }
        Command::Track {
            cmd:
                TrackCmd::Add {
                    id,
                    store,
                    country,
                    label,
                },
        } => {
            let value = intel
                .track_add(Store::parse(&store)?, &country, &id, label)
                .await?;
            if let Some(err) = value.get("fetch_error").and_then(|v| v.as_str()) {
                eprintln!("warning: {err}");
            }
            let human = format!(
                "tracked {} {} {} ({})",
                value["store"].as_str().unwrap_or(""),
                value["country"].as_str().unwrap_or(""),
                value["app_id"].as_str().unwrap_or(""),
                if value["created"].as_bool() == Some(true) {
                    "new"
                } else {
                    "already tracked"
                }
            );
            emit(json, &value, &human)
        }
        Command::Track {
            cmd: TrackCmd::List,
        }
        | Command::Watchlist => {
            let rows = intel.watchlist()?;
            emit(json, &rows, &present::watch(&rows))
        }
        Command::Track {
            cmd: TrackCmd::Remove { id, store, country },
        } => {
            let value = intel.track_remove(Store::parse(&store)?, &country, &id)?;
            let human = if value["removed"].as_bool() == Some(true) {
                "removed"
            } else {
                "not tracked"
            };
            emit(json, &value, human)
        }
        Command::Keyword {
            cmd:
                KeywordCmd::Add {
                    term,
                    store,
                    country,
                    app,
                },
        } => {
            let row = intel
                .keyword_add(Store::parse(&store)?, &country, &term, &app)
                .await?;
            let human = format!("keyword {} id {}", row.term, row.id);
            emit(json, &row, &human)
        }
        Command::Keyword {
            cmd: KeywordCmd::List,
        } => {
            let rows = intel.keyword_list()?;
            emit(json, &rows, &present::keywords(&rows))
        }
        Command::Keyword {
            cmd: KeywordCmd::Check { id },
        } => {
            let rows = intel.keyword_check(id).await?;
            emit(json, &rows, &present::checks(&rows))
        }
        Command::Keyword {
            cmd: KeywordCmd::History { id, limit },
        } => {
            let rows = intel.keyword_history(id, limit)?;
            emit(json, &rows, &present::history(&rows))
        }
        Command::Keyword {
            cmd: KeywordCmd::Remove { id },
        } => {
            let value = intel.keyword_remove(id)?;
            let human = if value["removed"].as_bool() == Some(true) {
                format!("removed keyword {id}")
            } else {
                format!("keyword {id} was not found")
            };
            emit(json, &value, &human)
        }
        Command::Snapshot => {
            let report = intel.snapshot().await?;
            emit(json, &report, &present::snapshot(&report))?;
            if report.errors.is_empty() {
                Ok(())
            } else {
                Err(Error::Invalid(format!(
                    "snapshot finished with {} errors; whatever fetched was saved",
                    report.errors.len()
                )))
            }
        }
        Command::ChartSnapshot { stores, countries } => {
            let stores = split_list(&stores)
                .iter()
                .map(|s| Store::parse(s))
                .collect::<Result<Vec<_>>>()?;
            let countries = split_list(&countries);
            let report = intel.chart_snapshot(&stores, &countries).await?;
            let mut human = format!(
                "{}: saved {} grossing charts ({} ranks)",
                report.day, report.charts_saved, report.ranks_saved
            );
            for err in &report.errors {
                human.push_str("\nfailed: ");
                human.push_str(err);
            }
            emit(json, &report, &human)?;
            if report.errors.is_empty() {
                Ok(())
            } else {
                Err(Error::Invalid(format!(
                    "chart snapshot finished with {} errors; whatever fetched was saved",
                    report.errors.len()
                )))
            }
        }
        Command::Ads { query, country } => {
            let report = intel.ads(&query, &country).await?;
            emit(json, &report, &present::ads(&report))
        }
        Command::Ranks => {
            let report = intel.ranks()?;
            emit(json, &report, &present::ranks(&report))
        }
        Command::Movers => {
            let rows = intel.movers()?;
            emit(json, &rows, &present::watch(&rows))
        }
        Command::Serve { bind } => {
            let addr: SocketAddr = bind
                .parse()
                .map_err(|_| Error::Invalid(format!("bind address `{bind}` is not host:port")))?;
            api::serve(intel, addr).await
        }
        Command::Mcp => Err(Error::Invalid("mcp is started separately".into())),
    }
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn open(cli: &Cli) -> Result<Intel> {
    let path = cli.db.clone().unwrap_or_else(db::default_path);
    let http = HttpClient::from_env(cli.concurrency)?;
    Intel::open(&path, http)
}

fn emit(json_mode: bool, value: &impl Serialize, human: &str) -> Result<()> {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        println!("{human}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn serve_defaults_to_localhost() {
        let cli = Cli::try_parse_from(["app-intel", "serve"]).unwrap();
        match cli.command {
            Command::Serve { bind } => assert_eq!(bind, "127.0.0.1:43210"),
            _ => panic!("expected serve"),
        }
    }

    #[test]
    fn help_lists_the_tracking_commands() {
        let err = Cli::try_parse_from(["app-intel", "--help"]).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("snapshot"));
        assert!(text.contains("keyword"));
        assert!(text.contains("mcp"));
    }
}
