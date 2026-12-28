"""Check the USGS example with a built SantaQL executable."""

import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


FOLDER = Path(__file__).resolve().parent
DATA = FOLDER / "data"
HUALIEN = "us7000m9g4"
NO_FELT_REPORT = "us7000m9gp"


class EarthquakeReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.events = json.loads((DATA / "Earthquakes.json").read_text(encoding="utf-8"))
        cls.rows = cls.run_query(DATA)
        cls.by_id = {row["id"]: row for row in cls.rows}

    @classmethod
    def run_query(cls, data):
        cmd = [cls.executable, "--data", data, FOLDER / "reports.santaql"]
        return json.loads(subprocess.check_output(cmd, encoding="utf-8"))

    def test_ranks_all_events_and_reads_depth(self):
        events = sorted(self.events, key=lambda event: (-event["properties"]["mag"], event["id"]))
        self.assertEqual(len(self.rows), 12)
        self.assertEqual([row["id"] for row in self.rows], [event["id"] for event in events])
        for row, event in zip(self.rows, events):
            with self.subTest(event=row["id"]):
                self.assertEqual(row["magnitude"], event["properties"]["mag"])
                self.assertEqual(row["depthKm"], event["geometry"]["coordinates"][2])

    def test_keeps_multiple_report_products_in_source_order(self):
        reports = self.by_id[HUALIEN]["reports"]
        self.assertEqual(reports["shakemap"], [{"source": "us", "maxIntensity": 7.99}])
        self.assertEqual([item["responses"] for item in reports["dyfi"]], [635, 6, 22])

    def test_absent_and_empty_report_categories_remain_distinct(self):
        self.assertIsNone(self.by_id[NO_FELT_REPORT]["reports"]["dyfi"])
        self.assertEqual(len(self.by_id[NO_FELT_REPORT]["reports"]["shakemap"]), 1)

        events = json.loads((DATA / "Earthquakes.json").read_text(encoding="utf-8"))
        event = next(event for event in events if event["id"] == NO_FELT_REPORT)
        event["properties"]["products"]["dyfi"] = []
        with TemporaryDirectory() as folder:
            temporary_data = Path(folder)
            (temporary_data / "Earthquakes.json").write_text(json.dumps(events), encoding="utf-8")
            rows = {row["id"]: row for row in self.run_query(temporary_data)}
        self.assertEqual(rows[NO_FELT_REPORT]["reports"]["dyfi"], [])
        self.assertEqual(rows[HUALIEN], self.by_id[HUALIEN])


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("Usage: python3 examples/earthquakes/check.py PATH_TO_SANTAQL")
    EarthquakeReportTests.executable = Path(sys.argv[1]).resolve()
    unittest.main(argv=sys.argv[:1], verbosity=2)
