"""Run with python3 -B -m unittest discover -s interactive/examples/pdf_search."""

import os
import subprocess
import tempfile
import unittest
from io import StringIO
from pathlib import Path
from unittest.mock import patch

import query_prompt
import search
import tpuf


class PromptTests(unittest.TestCase):
    def edit(self, *chunks, color=True):
        with (
            patch("sys.stdout", new_callable=StringIO) as output,
            patch("sys.stdin.fileno", return_value=0),
            patch("os.read", side_effect=[*chunks, b""]),
        ):
            prompt = query_prompt.QueryPrompt(color)
            body = prompt.edit()
            return body, output.getvalue()

    def test_live_highlighting_and_automatic_submission(self):
        body, output = self.edit(b"{\n", b'  "aggr', b'egate_by": {"count":["Count"]}', b"\n}")
        self.assertIn('\033[1;36m"aggr\033[0m', output)
        self.assertIn('\033[32m"Count"\033[0m', output)
        self.assertEqual(body, {"aggregate_by": {"count": ["Count"]}})

    def test_partial_string_and_paste(self):
        body, output = self.edit(
            b'{"rank_by": ["text", "BM25", "a }',
            b' \\"quoted\\" caf\xc3',
            b'\xa9"]',
            b"}",
        )
        self.assertIn('\033[32m"a }\033[0m', output)
        self.assertEqual(body["rank_by"][-1], 'a } "quoted" café')
        body, _ = self.edit(b'\033[200~{\n "filte\nrs":["page","Lte",10]\n}', b"\033[201~")
        self.assertEqual(body, {"filters": ["page", "Lte", 10]})

    def test_invalid_stays_editable(self):
        body, output = self.edit(b'{"top_k":2,}', b"\033[D\x7f", color=False)
        self.assertEqual(body, {"top_k": 2})
        self.assertIn("line 1", output)
        self.assertNotIn("\033[1;36m", output)
        self.assertEqual(self.edit(b"words\n", b"\x03")[0], ":cancel")
        self.assertEqual(self.edit(b"{\n:cancel\n")[0], ":cancel")
        self.assertEqual(self.edit(b"{\n:quit\n")[0], ":quit")


class QueryTests(unittest.TestCase):
    def setUp(self):
        self.proc = subprocess.Popen(
            [search.SERVER],
            cwd=search.INTERACTIVE,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            env=dict(os.environ, DDIR_BIND="", DDIR_WS_BIND="", DDIR_WORKERS="3"),
        )
        self.addCleanup(self.proc.__exit__, None, None, None)
        self.engine = search.Search(self.proc)
        self.index = self.engine.index

    def tearDown(self):
        self.engine.command("exit")
        self.assertEqual(self.proc.wait(timeout=5), 0)

    def run_query(self, **body):
        return tpuf.query(self.index, body)

    def test_pdf_reload(self):
        with (
            tempfile.TemporaryDirectory() as temp,
            patch("search.extract", side_effect=[[(1, "arrangements")], [(1, "progress")]]) as extract,
            patch("sys.stderr", new_callable=StringIO),
        ):
            directory = Path(temp)
            pdf = directory / "paper.pdf"
            pdf.touch()
            self.engine.refresh(directory, False)
            query = {"rank_by": ["text", "BM25", "arrangements"], "include_attributes": ["filename"]}
            self.assertEqual(self.run_query(**query)["rows"][0]["filename"], "paper.pdf")
            self.engine.refresh(directory, False)
            self.assertEqual(extract.call_count, 1)
            pdf.write_bytes(b"changed")
            self.engine.refresh(directory, False)
            self.assertEqual(self.run_query(**query)["rows"], [])
            pdf.unlink()
            self.engine.refresh(directory, False)
            self.assertEqual(self.run_query(rank_by=["text", "BM25", "progress"])["rows"], [])

    def test_only_final_rows_cross_the_wire(self):
        for i in range(64):
            self.index.add({"id": i, "text": "index reuse", "page": i + 1, "vector": [i, 1]})
        peeks = []
        command = self.index.command

        def track(header, payload=b""):
            rows = command(header, payload)
            if header.startswith("peek "):
                peeks.append((header, len(rows)))
            return rows

        self.index.command = track
        rank = ["text", "BM25", "index reuse"]
        request = {"rank_by": rank, "offset": 2, "top_k": 3}
        self.assertEqual([r["id"] for r in self.run_query(**request)["rows"]], [2, 3, 4])
        self.assertEqual(peeks.pop(), ("peek rank::scores", 3))
        request["filters"] = ["page", "Gt", 50]
        self.assertEqual([r["id"] for r in self.run_query(**request)["rows"]], [52, 53, 54])
        self.assertEqual(peeks.pop(), ("peek request::result", 3))
        self.index.remove(52)
        self.index.add({"id": 52, "page": 1, "text": "index reuse", "vector": [1, 1]})
        self.assertEqual([r["id"] for r in self.run_query(**request)["rows"]], [53, 54, 55])
        self.assertEqual(peeks.pop(), ("peek request::result", 3))
        fused = self.run_query(
            queries=[
                request | {"compute_attributes": {"bm": rank}},
                {"rank_by": ["vector", "kNN", [1, 1]], "top_k": 12},
            ],
            rerank_by=["RRF", {"weights": [20, 1]}],
            top_k=1,
        )
        self.assertEqual(fused["rows"][0]["id"], 53)
        self.assertGreater(fused["rows"][0]["bm"], 0)
        self.assertEqual(peeks, [("peek request::result", 1)])

    def test_text_arrays_globs_and_aggregates(self):
        self.index.add({"id": "e", "tags": ["blue", "whale"], "year": 2023, "title": "CAFÉ"})
        result = self.run_query(
            order_by=["id", "asc"], filters=["tags", "ContainsTokenSequence", "blue whale"]
        )
        self.assertEqual(result["rows"], [])
        result = self.run_query(
            filters=["And", [["title", "IGlob", "c[a-z]?é"], ["tags", "ContainsAllTokens", "blue whale"]]],
            aggregate_by={"n": ["Count"], "min": ["Min", "title"], "max": ["Max", "year"]},
        )
        self.assertEqual(result["aggregations"], {"n": 1, "min": "CAFÉ", "max": 2023})
        result = self.run_query(
            filters=["year", "Gt", 3000],
            aggregate_by={"n": ["Count"], "sum": ["Sum", "year"], "avg": ["Avg", "year"]},
        )
        self.assertEqual(result["aggregations"], {"n": 0, "sum": 0})
