"""Warm top-10 latency on real short documents. Uses only local data."""

import argparse
import json
import math
import os
import random
import statistics
import subprocess
import sys
from pathlib import Path
from time import perf_counter

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "examples/pdf_search"))
import search
import tpuf


def comments(root):
    # One short document per comment line. Exclude long data literals and separators.
    for source in sorted(root.glob("index.crates.io-*/*/**/*.rs")):
        for raw in source.read_bytes().splitlines():
            line = raw.lstrip()
            if line.startswith(b"//") and len(line) <= 256:
                text = line.lstrip(b"/! ").strip()
                if len(text.split()) >= 6:
                    yield text.decode(errors="replace")


def run(engine, args):
    started = perf_counter()
    for i, text in enumerate(comments(args.registry)):
        engine.index.add({"id": i, "text": text})
        if i + 1 == args.docs:
            break
    if len(engine.index.rows) != args.docs:
        raise ValueError(f"found only {len(engine.index.rows)} comments in {args.registry}")
    print(f"Loaded {args.docs:,} short documents in {perf_counter() - started:.2f}s", flush=True)
    started = perf_counter()
    tpuf.query(engine.index, {"rank_by": ["text", "BM25", ""], "top_k": 10})
    print(f"Built index in {perf_counter() - started:.2f}s", flush=True)
    queries = [
        "unicode normalization",
        "memory allocation",
        "connection timeout",
        "invalid argument",
        "out of bounds",
        "buffer length",
        "thread safe",
        "default value",
        "the",
        "rust compiler",
        "serialization error",
        "trait implementation",
    ]
    rng = random.Random(42)
    timings = {q: [] for q in queries}
    cursor = 0
    for iteration in range(args.rounds + 1):
        rng.shuffle(queries)
        for q in queries:
            request = json.dumps({"rank_by": ["text", "BM25", q], "top_k": 10})
            start = perf_counter()
            for _ in range(args.edits):
                doc = cursor % args.docs
                cursor += 1
                row = engine.index.rows[engine.index.keys[doc]]
                engine.index.remove(doc)
                engine.index.add({"id": doc, "text": row["text"] + " memory"})
            response = tpuf.query(engine.index, json.loads(request))
            json.dumps(response)
            elapsed = (perf_counter() - start) * 1000
            scores = [row["$dist"] for row in response["rows"]]
            if len(scores) != 10 or scores != sorted(scores, reverse=True):
                raise ValueError(f"unexpected result count for {q}")
            if iteration:
                timings[q].append(elapsed)
    for q, times in timings.items():
        print(f"{q:24} {statistics.median(times):7.2f} ms median")
    all_times = sorted(t for samples in timings.values() for t in samples)
    print(
        "Overall",
        " ".join(f"p{p} {all_times[math.ceil(len(all_times) * p / 100) - 1]:.2f} ms" for p in [50, 95, 99]),
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--docs", type=int, default=1000000)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument(
        "--edits", type=int, default=0, help="replace this many documents in each query epoch"
    )
    parser.add_argument("--registry", type=Path, default=Path.home() / ".cargo/registry/src")
    args = parser.parse_args()
    if args.docs < 10 or args.rounds < 1 or args.edits < 0:
        parser.error("need at least ten documents, one round and a nonnegative edit count")
    env = dict(os.environ, DDIR_BIND="", DDIR_WS_BIND="", DDIR_DIAGNOSTICS="0")
    env.setdefault("DDIR_WORKERS", "4")
    with subprocess.Popen(
        [search.SERVER], cwd=search.INTERACTIVE, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as proc:
        engine = search.Search(proc)
        run(engine, args)
        engine.command("exit")
