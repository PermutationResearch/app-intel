import csv
import gzip
import sqlite3
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "revenue-calibration.py"
HEADER = (
    "Apple Identifier", "SKU", "Parent Identifier", "Device", "Country Code",
    "Product Type Identifier", "Begin Date", "End Date", "Currency of Proceeds",
    "Units", "Developer Proceeds",
)


class RevenueCalibrationTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.output = self.root / "result.csv"

    def sales(self, name, records, start="11/23/2026", end="11/29/2026"):
        path = self.root / name
        opener = gzip.open if path.suffix == ".gz" else open
        with opener(path, "wt", encoding="utf-8", newline="") as stream:
            writer = csv.writer(stream, delimiter="\t")
            writer.writerow(HEADER)
            for apple_id, sku, parent, device, country, kind, currency, units, proceeds in records:
                writer.writerow((apple_id, sku, parent, device, country, kind, start, end, currency, units, proceeds))
        return path

    def run_import(self, *reports, db=None):
        command = [
            sys.executable, str(SCRIPT), "--app-id", "1234", "--sku", "my-app",
            "--output", str(self.output),
        ]
        if db:
            command.extend(("--db", str(db)))
        return subprocess.run([*command, *map(str, reports)], capture_output=True, text=True)

    def test_join_apple_proceeds_to_public_app_observations(self):
        newer = self.sales("week2.txt.gz", [
            ("1234", "my-app", "", "iPhone", "US", "1F", "USD", "20", "0.00"),
            ("1234", "my-app", "", "iPhone", "US", "7F", "USD", "50", "0.00"),
            ("5678", "plan", "my-app", "iPhone", "US", "IAY", "USD", "3", "7.00"),
            ("5678", "plan", "my-app", "iPhone", "US", "1AY", "USD", "-1", "7.00"),
            ("1234", "my-app", "", "iPad", "US", "1F", "USD", "99", "0.00"),
            ("5678", "plan", "my-app", "iPhone", "CA", "IAY", "CAD", "500", "9.00"),
            ("9876", "other-plan", "other-app", "iPhone", "US", "IAY", "USD", "50", "7.00"),
            ("7890", "add-on", "my-app", "iPhone", "US", "IA1", "USD", "2", "1.25"),
        ])
        older = self.sales("week1.txt", [
            ("1234", "my-app", "", "iPhone", "US", "1F", "", "6", "0"),
        ], "11/16/2026", "11/22/2026")
        db = self.root / "app-intel.db"
        with sqlite3.connect(db) as connection:
            connection.executescript("""
                CREATE TABLE chart_ranks (store, country, genre, day, rank, app_id);
                INSERT INTO chart_ranks VALUES
                  ('ios','us','apps','2026-11-24',10,'other'),
                  ('ios','us','apps','2026-11-25',72,'1234'),
                  ('ios','us','games','2026-11-26',1,'1234');
                CREATE TABLE snapshots (id, store, country, app_id, captured_at, rating_count);
                INSERT INTO snapshots VALUES
                  (1,'ios','us','1234','2026-11-23T00:30:00Z',8),
                  (2,'ios','us','1234','2026-11-23T18:00:00Z',10),
                  (3,'ios','us','1234','2026-11-24T01:00:00Z',11),
                  (4,'ios','us','1234','2026-11-25T21:00:00Z',14);
            """)
        result = self.run_import(newer, older, db=db)
        self.assertEqual(result.returncode, 0, result.stderr)
        with self.output.open(newline="") as stream:
            first, second = list(csv.DictReader(stream))
        self.assertEqual(first["week_end_pt"], "2026-11-22")
        self.assertEqual(first["overall_top_100_days_utc"], "")
        self.assertEqual(first["rating_delta"], "")
        self.assertEqual(second["first_time_app_units"], "20")
        self.assertEqual(second["net_store_proceeds_usd"], "16.50")
        self.assertEqual(second["net_subscription_proceeds_usd"], "14.00")
        self.assertEqual(second["overall_chart_days_observed_utc"], "2")
        self.assertEqual(second["overall_top_100_days_utc"], "1")
        self.assertEqual(second["best_overall_grossing_rank"], "72")
        self.assertEqual(second["rating_days_observed_pt"], "2")
        self.assertEqual(second["rating_delta"], "3")
        self.assertEqual(stat.S_IMODE(self.output.stat().st_mode), 0o600)

    def test_duplicate_report_cannot_double_proceeds(self):
        report = self.sales("week.txt", [
            ("1234", "my-app", "", "iPhone", "US", "1F", "USD", "3", "7.00"),
        ])
        result = self.run_import(report, report)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("overlapping report weeks", result.stderr)
        self.assertFalse(self.output.exists())

    def test_rating_snapshots_still_join_without_a_chart_history_table(self):
        report = self.sales("week.txt", [
            ("1234", "my-app", "", "iPhone", "US", "1F", "USD", "3", "7.00"),
        ])
        db = self.root / "app-intel.db"
        with sqlite3.connect(db) as connection:
            connection.executescript("""
                CREATE TABLE snapshots (id, store, country, app_id, captured_at, rating_count);
                INSERT INTO snapshots VALUES
                  (1,'ios','us','1234','2026-11-23T18:00:00Z',10),
                  (2,'ios','us','1234','2026-11-25T21:00:00Z',14);
            """)
        result = self.run_import(report, db=db)
        self.assertEqual(result.returncode, 0, result.stderr)
        with self.output.open(newline="") as stream:
            row = next(csv.DictReader(stream))
        self.assertEqual(row["net_store_proceeds_usd"], "21.00")
        self.assertEqual(row["rating_delta"], "4")
        self.assertEqual(row["overall_chart_days_observed_utc"], "")
        self.assertEqual(row["overall_top_100_days_utc"], "")
        self.assertEqual(row["best_overall_grossing_rank"], "")

    def test_adjustment_with_money_and_no_units_requires_review(self):
        report = self.sales("week.txt", [
            ("5678", "plan", "my-app", "iPhone", "US", "IAY", "USD", "0", "2.25"),
        ])
        result = self.run_import(report)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ambiguous proceeds adjustment", result.stderr)
        self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
