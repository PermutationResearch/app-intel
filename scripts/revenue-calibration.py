#!/usr/bin/env python3
"""Prepare private US iPhone calibration rows from Apple Weekly Summary Sales."""

import argparse
import csv
import gzip
import os
import sqlite3
import sys
from dataclasses import dataclass
from datetime import date, datetime
from decimal import Decimal, InvalidOperation
from pathlib import Path
from zoneinfo import ZoneInfo


APP_TYPES = {"1", "1F"}
PARENT_APP_TYPES = APP_TYPES | {"3", "3F", "7", "7F"}
IAP_TYPES = {"IA1", "IA9", "IAY", "1AY"}
SUBSCRIPTION_TYPES = {"IA9", "IAY", "1AY"}
COLUMNS = {
    "Apple Identifier", "SKU", "Parent Identifier", "Device", "Country Code",
    "Product Type Identifier", "Begin Date", "End Date", "Currency of Proceeds",
    "Units", "Developer Proceeds",
}
OUTPUT_COLUMNS = (
    "app_id", "store", "country", "device", "week_start_pt", "week_end_pt",
    "first_time_app_units", "net_store_proceeds_usd", "net_subscription_proceeds_usd",
    "overall_chart_days_observed_utc", "overall_top_100_days_utc",
    "best_overall_grossing_rank", "rating_days_observed_pt", "rating_delta",
)
PACIFIC = ZoneInfo("America/Los_Angeles")


@dataclass
class Week:
    start: date
    end: date
    first_units: Decimal = Decimal(0)
    net: Decimal = Decimal(0)
    net_subscriptions: Decimal = Decimal(0)
    matched: bool = False


def report_date(value):
    return datetime.strptime(value, "%m/%d/%Y").date()


def number(value):
    parsed = Decimal(value)
    if not parsed.is_finite():
        raise ValueError("non-finite number in Summary Sales")
    return parsed


def read_week(path, app_id, sku):
    opener = gzip.open if path.suffix.lower() == ".gz" else open
    week = None
    with opener(path, "rt", encoding="utf-8-sig", newline="") as stream:
        rows = csv.DictReader(stream, delimiter="\t")
        if not COLUMNS.issubset(rows.fieldnames or ()):
            raise ValueError(f"{path.name}: expected Apple's original Summary Sales columns")
        for row in rows:
            try:
                if None in row or any(row[column] is None for column in COLUMNS):
                    raise ValueError("incomplete or misaligned report row")
                start, end = (report_date(row[k]) for k in ("Begin Date", "End Date"))
                if (end - start).days != 6:
                    raise ValueError("choose Weekly Summary Sales, one seven-day report per file")
                if week is None:
                    week = Week(start, end)
                if (start, end) != (week.start, week.end):
                    raise ValueError("multiple date ranges in one report")
                kind = row["Product Type Identifier"].strip()
                id_matches = row["Apple Identifier"].strip() == app_id
                sku_matches = row["SKU"].strip() == sku
                if kind in PARENT_APP_TYPES and id_matches != sku_matches:
                    raise ValueError("Apple ID and app SKU do not match")
                app_purchase = kind in APP_TYPES and id_matches
                in_app = kind in IAP_TYPES and row["Parent Identifier"].strip() == sku
                if row["Country Code"].strip().upper() != "US" or not (app_purchase or in_app):
                    continue
                units, per_unit = (number(row[k]) for k in ("Units", "Developer Proceeds"))
                device = row["Device"].strip().casefold()
                if not device and (per_unit or (app_purchase and units > 0)):
                    raise ValueError("selected sale has no device; iPhone proceeds cannot be isolated")
                if device != "iphone":
                    continue
                if per_unit and row["Currency of Proceeds"].strip().upper() != "USD":
                    raise ValueError("US proceeds are not in USD")
                if per_unit < 0 or (units == 0 and per_unit):
                    raise ValueError("ambiguous proceeds adjustment; reconcile this row before importing")
                if app_purchase and units > 0:
                    week.first_units += units
                proceeds = units * per_unit  # Apple reports refunds as negative units.
                week.net += proceeds
                if kind in SUBSCRIPTION_TYPES:
                    week.net_subscriptions += proceeds
                week.matched = True
            except (InvalidOperation, ValueError) as error:
                raise ValueError(f"{path.name}, line {rows.line_num}: {error}") from error
    if week is None:
        raise ValueError(f"{path.name}: report contains no rows")
    return week


def observations(connection, app_id, week, has_chart_history):
    if connection is None:
        return (None,) * 5
    chart = (None, None, None)
    if has_chart_history:
        chart = connection.execute(
            """
            SELECT COUNT(DISTINCT day),
                   COUNT(DISTINCT CASE WHEN app_id = ? AND rank <= 100 THEN day END),
                   MIN(CASE WHEN app_id = ? AND rank <= 100 THEN rank END)
            FROM chart_ranks
            WHERE store = 'ios' AND country = 'us' AND genre = 'apps' AND day BETWEEN ? AND ?
            """,
            (app_id, app_id, week.start.isoformat(), week.end.isoformat()),
        ).fetchone()
    rating_days = {}
    for stamp, count in connection.execute(
        """
        SELECT captured_at, rating_count FROM snapshots
        WHERE store = 'ios' AND country = 'us' AND app_id = ? AND rating_count IS NOT NULL
        ORDER BY captured_at, id
        """,
        (app_id,),
    ):
        day = datetime.fromisoformat(stamp.replace("Z", "+00:00")).astimezone(PACIFIC).date()
        if week.start <= day <= week.end:
            rating_days[day] = count
    counts = [rating_days[day] for day in sorted(rating_days)]
    delta = None
    if len(counts) > 1 and all(next_ >= prev for prev, next_ in zip(counts, counts[1:])):
        delta = counts[-1] - counts[0]
    return chart[0], chart[1] if chart[0] else None, chart[2], len(counts), delta


def prepare(args):
    weeks = sorted(
        (read_week(path, args.app_id, args.sku) for path in args.reports),
        key=lambda week: week.start,
    )
    for previous, current in zip(weeks, weeks[1:]):
        if current.start <= previous.end:
            raise ValueError(f"overlapping report weeks around {current.start}")
    matched = [week for week in weeks if week.matched]
    if not matched:
        raise ValueError("no matching US iPhone transactions; check the Apple ID, SKU, and weeks")
    connection = sqlite3.connect(args.db.resolve().as_uri() + "?mode=ro", uri=True) if args.db else None
    try:
        has_chart_history = connection is not None and connection.execute(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chart_ranks'"
        ).fetchone() is not None
        data = [
            (args.app_id, "ios", "us", "iPhone", week.start, week.end, week.first_units,
             format(week.net, ".2f"), format(week.net_subscriptions, ".2f"),
             *observations(connection, args.app_id, week, has_chart_history))
            for week in matched
        ]
    finally:
        if connection is not None:
            connection.close()
    output = os.open(args.output, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    with os.fdopen(output, "w", encoding="utf-8", newline="") as stream:
        writer = csv.writer(stream)
        writer.writerow(OUTPUT_COLUMNS)
        writer.writerows(data)
    chart_weeks = sum(bool(row[-5]) for row in data)
    rating_weeks = sum(row[-1] is not None for row in data)
    print(f"Wrote {len(data)} of {len(weeks)} report weeks to {args.output}.")
    if args.db:
        print(f"Weeks with matching charts: {chart_weeks}. Weeks with a rating delta: {rating_weeks}.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app-id", required=True, help="numeric Apple ID from App Information")
    parser.add_argument("--sku", required=True, help="app SKU from App Information")
    parser.add_argument("--db", type=Path, help="optionally join an existing App Intel SQLite database")
    parser.add_argument("--output", type=Path, required=True, help="new private CSV path")
    parser.add_argument("reports", type=Path, nargs="+", help="Weekly Summary Sales .txt.gz or .txt files")
    args = parser.parse_args()
    if not args.app_id.isascii() or not args.app_id.isdecimal() or not args.sku.strip():
        parser.error("use the app's numeric Apple ID and nonempty SKU")
    try:
        prepare(args)
    except (OSError, EOFError, ValueError, csv.Error, sqlite3.Error) as error:
        print(f"Revenue calibration: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
