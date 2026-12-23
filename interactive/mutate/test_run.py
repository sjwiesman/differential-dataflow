"""Exercise the runner's process and reporting contracts with the real CLI."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
EXAMPLE = HERE / "example" / "keep.ddp"


class Campaign(unittest.TestCase):
    def run_cases(self, tests, *options):
        with tempfile.TemporaryDirectory() as directory:
            manifest = Path(directory) / "tests.json"
            manifest.write_text(json.dumps({
                name: [sys.executable, "-c", code] for name, code in tests.items()
            }))
            result = subprocess.run(
                [sys.executable, str(HERE / "run.py"), str(EXAMPLE), str(manifest),
                 "--operators", "comparison", *options],
                text=True, capture_output=True, timeout=15,
            )
        return result.returncode, [json.loads(s) for s in result.stdout.splitlines()]

    def test_failed_baseline_aborts(self):
        self.assertEqual(self.run_cases({"broken": "exit(1)"}), (2, []))

    def test_no_hits_still_runs_tests_and_reports_survivor(self):
        code, rows = self.run_cases({"weak": "pass"}, "--coverage")
        self.assertEqual(code, 1)
        self.assertEqual(rows[0]["status"], "survived")
        self.assertEqual(rows[0]["tried"], ["weak"])

    def test_prior_killer_first_without_skipping_reexecution(self):
        check = 'import os; exit(int(" ge)" in open(os.environ["DDIR_PROGRAM"]).read()))'
        with tempfile.TemporaryDirectory() as directory:
            history = Path(directory) / "history"
            code, rows = self.run_cases({"detect": check}, "--history", history)
            self.assertEqual((code, rows[0]["status"]), (0, "killed"))
            code, rows = self.run_cases({"other": "pass", "detect": check}, "--history", history)
            self.assertEqual(rows[0]["tried"], ["detect"])
            code, rows = self.run_cases({"detect": "pass"}, "--history", history)
            self.assertEqual((code, rows[0]["status"]), (1, "survived"))

    def test_timeout_and_harness_error_are_inconclusive(self):
        for action, expected in [("import time; time.sleep(30)", "timeout"), ("exit(2)", "error")]:
            test = 'import os\nif " ge)" in open(os.environ["DDIR_PROGRAM"]).read(): ' + action
            code, rows = self.run_cases({"test": test}, "--timeout", "1")
            self.assertEqual((code, rows[0]["status"]), (2, expected))


if __name__ == "__main__":
    unittest.main()
