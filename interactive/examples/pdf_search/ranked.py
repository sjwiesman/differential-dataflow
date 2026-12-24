"""Maintain field postings and score BM25 clauses through the local DDIR server."""

import math
import re
import sys
import unicodedata
from itertools import count
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "bench/ldbc"))
from client import encode_frame, parse_shape

WORD = re.compile(r"[^\W_]+")
FIELD = ("prod", ["int", ("list", "int")])
PROBE = ("prod", ["int", "int", ("list", "int"), "int", "int"])


def normalized(value):
    if not isinstance(value, str):
        raise TypeError("expected a string to tokenize")
    # DDIR splits on the canonical separator. Preserve Unicode word boundaries
    # before case folding, which can introduce combining marks.
    return re.sub(r"[\W_]+", " ", unicodedata.normalize("NFKC", value)).casefold().encode()


def strings(value):
    if value is None:
        return []
    if isinstance(value, str):
        return [value]
    if isinstance(value, list) and all(isinstance(s, str) for s in value):
        return value
    raise ValueError("full-text fields must be strings or arrays of strings")


class Index:
    """Field indexes are built at first use and updated on subsequent writes."""

    def __init__(self, command):
        self.command = command
        self.rows = {}
        self.keys = {}
        self.next_key = count()
        self.fields = {}
        self.pending = []
        self.previous = set()
        self.epoch = 0
        self.columns = {}
        self.plan = None

    def add(self, row):
        if not isinstance(row, dict) or type(row.get("id")) not in (str, int):
            raise ValueError("each document needs a string or integer id")
        doc = row["id"]
        if doc in self.keys:
            raise ValueError(f"duplicate document id {doc!r}")
        for name in self.fields:
            strings(row.get(name))
        for column in self.columns.values():
            column.validate(row)
        key = next(self.next_key)
        self.keys[doc] = key
        self.rows[key] = row
        for name in self.fields:
            self._index(name, key, row, 1)
        for column in self.columns.values():
            column.change(key, row, 1)

    def remove(self, doc):
        key = self.keys.pop(doc)
        row = self.rows.pop(key)
        for name in self.fields:
            self._index(name, key, row, -1)
        for column in self.columns.values():
            column.change(key, row, -1)

    def _feed(self, port, shape, changes):
        if changes:
            keys, values, diffs = zip(*changes)
            frame = encode_frame(("int", shape), keys, diffs, values)
            self.command(f"feed rank {port} time={self.epoch} frame {len(frame)}", frame)

    def _index(self, name, key, row, diff):
        text = b" ".join(normalized(s) for s in strings(row.get(name)))
        self.pending.append((key, (self.fields[name], text), diff))
        if len(self.pending) >= 2048:
            self._flush()

    def _flush(self):
        self._feed(0, FIELD, self.pending)
        self.pending.clear()

    def prepare(self, name):
        if name not in self.fields:
            # Validate before admitting any rows for this field.
            for row in self.rows.values():
                strings(row.get(name))
            if not self.fields:
                self.command("load rank from examples/pdf_search/bm25.ddp")
            self.fields[name] = len(self.fields)
            for key, row in self.rows.items():
                self._index(name, key, row, 1)
        return self.fields[name]

    def column(self, name, kind):
        if (name, kind) not in self.columns:
            source = Column(self, name, kind)
            self.columns[name, kind] = source
        return self.columns[name, kind]

    def _probe(self, clauses, page):
        probes = {(slot, (self.prepare(name), prefix, text, *page)) for slot, name, text, prefix in clauses}
        self._flush()
        changes = [(k, v, -1) for k, v in self.previous - probes]
        changes.extend((k, v, 1) for k, v in probes - self.previous)
        self._feed(1, PROBE, changes)
        self.previous = probes
        for port in (0, 1):
            self.command(f"seal rank {port} {self.epoch + 1}")
        self.command(f"trim rank::scores {self.epoch}")

    def execute(self, program, columns, clauses, page, seed):
        """Advance imported traces together. Retain one live, reusable downstream plan."""
        if self.plan is not None and self.plan != program:
            self.command("drop request")
            self.plan = None
        if clauses:
            self._probe(clauses, page)
        for column in columns:
            column.advance()
        self.epoch += 1
        if program is None:
            return self.command("peek rank::scores")
        if self.plan is None:
            self.command(program)
            if seed:
                self.command(f"feed request seed -1 time={self.epoch - 1}")
                self.command("seal request seed []")
            self.plan = program
        self.command(f"trim request::result {self.epoch - 1}")
        return self.command("peek request::result")


# A nullable scalar ordered by tag, integer part, fractional part and Unicode
# code points. Keep signed integer ids exact, even above 2**53.
ATOM = "(int, int, float, List(int))"
SHAPES = {
    "keys": "()",
    "value": ATOM,
    "array": f"List({ATOM})",
    "tokens": "List(List(List(int)))",
    "strings": "List(List(int))",
    "folded": "List(List(int))",
    "vector": "List(float)",
}


def atom(value):
    if value is None:
        return 0, 0, 0.0, []
    if isinstance(value, (float, int)):
        if not -(2**63) <= value < 2**63:
            raise ValueError("metadata must be finite and fit an int64 integer part")
        whole = int(value)
        return 1, whole, float(value - whole), []
    if isinstance(value, str):
        return 2, 0, 0.0, list(map(ord, value))
    if isinstance(value, list):
        return 3, 0, 0.0, []
    raise ValueError("expected scalar metadata or an array")


class Column:
    """A lazy DDIR input indexed by internal document id, maintained across edits."""

    def __init__(self, index, name, kind):
        self.index, self.name, self.kind = index, name, kind
        self.shape = SHAPES[kind]
        self.wire_shape = "List(List(int))" if kind == "tokens" else self.shape
        self.program = f"col{len(index.columns)}"
        self.pending = []
        self.types = {}
        for row in index.rows.values():
            self.validate(row)
        transform = (
            ' | map((d,ss) -> (d,ss map (s -> s split " " map (w -> (w len,w)) filter)))'
            if kind == "tokens"
            else ""
        )
        index.command(
            f'load {self.program} begin\noutput "data" = input 0 : (int, {self.wire_shape}){transform};\n'
            f"{self.program} end-load"
        )
        for key, row in index.rows.items():
            self.change(key, row, 1)

    def validate(self, row):
        value = row.get(self.name)
        if self.kind == "vector" and value is not None:
            if (
                not isinstance(value, list)
                or not value
                or not all(type(v) in (float, int) and math.isfinite(v) for v in value)
                or not any(value)
            ):
                raise ValueError("expected a nonzero finite vector")
        elif self.kind in ("strings", "folded", "tokens"):
            strings(value)
        elif self.kind == "value":
            atom(value)
        elif self.kind == "array" and isinstance(value, list):
            for item in value:
                if isinstance(item, list):
                    raise TypeError("nested arrays are unsupported")
                atom(item)

    def encode(self, value):
        if self.kind == "keys":
            return ()
        if self.kind == "value":
            return atom(value)
        if self.kind == "array":
            return [atom(item) for item in value] if isinstance(value, list) else []
        if self.kind == "vector":
            return value or []
        if self.kind == "tokens":
            return [normalized(s) for s in strings(value)]
        return [list(map(ord, s.casefold() if self.kind == "folded" else s)) for s in strings(value)]

    def change(self, key, row, diff):
        value = row.get(self.name)
        if value is not None:
            tag = len(value) if self.kind == "vector" else type(value)
            self.types[tag] = self.types.get(tag, 0) + diff
            if not self.types[tag]:
                del self.types[tag]
        self.pending.append((key, self.encode(value), diff))
        if len(self.pending) >= 2048:
            self.flush()

    def flush(self):
        if self.pending:
            keys, values, diffs = zip(*self.pending)
            frame = encode_frame(("int", parse_shape(self.wire_shape)), keys, diffs, values)
            self.index.command(f"feed {self.program} 0 time={self.index.epoch} frame {len(frame)}", frame)
            self.pending.clear()

    def advance(self):
        self.flush()
        self.index.command(f"seal {self.program} 0 {self.index.epoch + 1}")
        self.index.command(f"trim {self.program}::data {self.index.epoch}")
