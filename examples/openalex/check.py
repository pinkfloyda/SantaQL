"""Check the OpenAlex example with a built SantaQL executable."""

import csv
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


FOLDER = Path(__file__).resolve().parent
DATA = FOLDER / "data"
ATTENTION = "https://openalex.org/W2626778328"
BERT = "https://openalex.org/W2963341956"
GIT_INTRO = "https://openalex.org/W2270443308"
GOOGLE = "https://ror.org/00njsd438"


class AffiliationsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.works = json.loads((DATA / "Works.json").read_text(encoding="utf-8"))
        with (DATA / "Institutions.csv").open(encoding="utf-8", newline="") as file:
            cls.institutions = list(csv.DictReader(file))
        cls.rows = cls.run_query(DATA)
        cls.by_id = {row["id"]: row for row in cls.rows}

    @classmethod
    def run_query(cls, data):
        cmd = [cls.executable, "--data", data, FOLDER / "affiliations.santaql"]
        return json.loads(subprocess.check_output(cmd, encoding="utf-8"))

    def test_one_row_per_work_with_authors_in_source_order(self):
        works = sorted(self.works, key=lambda work: work["title"])
        self.assertEqual([row["id"] for row in self.rows], [work["id"] for work in works])
        for work, row in zip(works, self.rows):
            with self.subTest(work=work["id"]):
                authors = [item["author"]["display_name"] for item in work["authorships"]]
                self.assertEqual([author["name"] for author in row["authorships"]], authors)

    def test_all_affiliations_enriched_in_source_order(self):
        by_ror = {
            row["ror"]: {key: row[key] for key in ("name", "city", "country")}
            for row in self.institutions
        }
        self.assertEqual(len(by_ror), len(self.institutions))
        for work in self.works:
            authors = self.by_id[work["id"]]["authorships"]
            for source, result in zip(work["authorships"], authors):
                with self.subTest(work=work["id"], author=result["name"]):
                    expected = [
                        {
                            "openAlexName": item["display_name"],
                            "ror": item["ror"],
                            "registry": by_ror[item["ror"]],
                        }
                        for item in source["institutions"]
                    ]
                    self.assertEqual(result["institutions"], expected)
        authors = self.by_id[ATTENTION]["authorships"]
        multiple = [author["name"] for author in authors if len(author["institutions"]) > 1]
        self.assertEqual(multiple, ["Niki Jitendra Parmar", "Aidan N. Gomez"])

    def test_empty_affiliation_lists_keep_the_authors(self):
        authors = self.by_id[BERT]["authorships"]
        self.assertEqual([author["institutions"] for author in authors], [[], [], [], []])
        git_authors = self.by_id[GIT_INTRO]["authorships"]
        self.assertEqual([len(author["institutions"]) for author in git_authors], [1, 1, 0])

    def test_missing_registry_row_keeps_affiliation_and_returns_null(self):
        expected = self.run_query(DATA)
        institutions = [
            institution
            for work in expected
            for author in work["authorships"]
            for institution in author["institutions"]
            if institution["ror"] == GOOGLE
        ]
        self.assertGreater(len(institutions), 1)
        for institution in institutions:
            institution["registry"] = None

        with TemporaryDirectory() as folder:
            temporary_data = Path(folder)
            (temporary_data / "Works.json").write_bytes((DATA / "Works.json").read_bytes())
            with (temporary_data / "Institutions.csv").open("w", encoding="utf-8", newline="") as file:
                writer = csv.DictWriter(file, fieldnames=list(self.institutions[0]))
                writer.writeheader()
                writer.writerows(row for row in self.institutions if row["ror"] != GOOGLE)
            self.assertEqual(self.run_query(temporary_data), expected)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("Usage: python3 examples/openalex/check.py PATH_TO_SANTAQL")
    AffiliationsTests.executable = Path(sys.argv[1]).resolve()
    unittest.main(argv=sys.argv[:1], verbosity=2)
