"""Compare three live AND searches against the same synthetic corpus."""

import argparse
import sys
import tempfile
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "ldbc"))
from client import Server, decode, encode_frame

RECIPE = HERE.parents[1] / "examples/recipes/full_text.ddp"
BINARY = HERE.parents[2] / "target/release/ddir_server"


def program(plan):
    source = RECIPE.read_text()
    if plan == "rarest":
        return source
    analyzer, _ = source.split("-- Search plan", 1)
    return analyzer + (HERE / f"{plan}.ddp").read_text()


def run(server, plan, docs, rounds, batch, words):
    def document(i):
        color = "Red" if i % 2 else "blue"
        filler = " ".join(f"w{(i * 31 + j * 197) % 10007}" for j in range(words - 3))
        return f"Data, {color} tag{i % 4093} {filler}"

    server.commands([server.load("s", program(plan))])
    epoch = 0

    def update(port, rows):
        nonlocal epoch
        keys, texts, diffs = zip(*rows)
        frame = encode_frame(("int", ("list", "int")), keys, diffs, texts)
        commands = [
            (f"feed s {port} time={epoch} frame {len(frame)}", frame),
            f"seal s 0 {epoch + 1}",
            f"seal s 1 {epoch + 1}",
            "spin",
        ]
        metrics, _ = server.commands(commands)
        server.commands([f"trim s::hits {epoch}"])
        epoch += 1
        return metrics["wire_ms"]

    def check(ids, *, many=False):
        metrics, (frames,) = server.commands(["peek s::hits as corgi"])
        got = sorted(decode(frames))
        expected = sorted([i % 4093 if many else 1, i, 1] for i in ids)
        if got != expected:
            raise ValueError(
                f"{plan} epoch {epoch - 1}: got {len(got)} hits {got[:5]}, "
                f"expected {len(expected)} {expected[:5]}"
            )
        return metrics["wire_ms"]

    build = sum(
        update(0, [(i, document(i), 1) for i in range(start, min(start + 10000, docs))])
        for start in range(0, docs, 10000)
    )
    print(f"{plan}: build {build:.1f} ms ({1000 * docs / build:,.0f} docs/s)", flush=True)
    if batch:
        # One query per tag. Repeatedly install and withdraw the batch, then
        # change the color of the first 100 docs with all queries installed.
        def queries(diff):
            return [(j, f"data red tag{j}", diff) for j in range(batch)]

        hits = {i for i in range(1, docs, 2) if i % 4093 < batch}
        samples = []
        for _ in range(rounds + 2):
            add = update(1, queries(1))
            read = check(hits, many=True)
            remove = update(1, queries(-1))
            check([])
            samples.append((add, read, remove))
        add, read, remove = map(median, zip(*samples[2:]))
        print(
            f"  {batch} queries, {len(hits)} hits, add/peek/remove p50 ms "
            f"{add:.3f} {read:.3f} {remove:.3f}",
            flush=True,
        )
        update(1, queries(1))
        times = []
        for j in range(rounds + 2):
            rows = []
            for i in range(100):
                old = document(i)
                new = old.replace("Red", "blue") if i % 2 else old.replace("blue", "Red")
                if j % 2:
                    old, new = new, old
                rows.extend([(i, old, -1), (i, new, 1)])
                if i < batch:
                    hits.symmetric_difference_update([i])
            times.append(update(0, rows))
            check(hits, many=True)
        print(f"  100 edits p50 {median(times[2:]):.3f} ms", flush=True)
        return

    for label, query, matches in [
        ("rare", lambda j: f"tag{j}", lambda j: range(j, docs, 4093)),
        ("mixed", lambda j: f"data RED tag{j}", lambda j: [i for i in range(j, docs, 4093) if i % 2]),
        ("absent", lambda j: f"data absent{j}", lambda j: []),
        ("broad", lambda j: "data red", lambda j: range(1, docs, 2)),
    ]:
        samples = []
        for j in range(rounds + 2):
            text = query(j)
            add = update(1, [(1, text, 1)])
            read = check(matches(j))
            remove = update(1, [(1, text, -1)])
            check([])
            samples.append((add, read, remove))
        print(
            f"  {label:7} add/peek/remove p50 ms",
            *(f"{median(col):.3f}" for col in zip(*samples[2:])),
            flush=True,
        )

    # Keep a selective query installed while replacing 100 documents per epoch.
    update(1, [(1, "data red tag1", 1)])
    hits = set(range(1, docs, 2 * 4093))
    times = []
    for j in range(rounds + 2):
        rows = []
        for i in range(j * 100, (j + 1) * 100):
            rows.extend([(i, document(i), -1), (i, "red Data tag1", 1)])
            hits.add(i)
        times.append(update(0, rows))
        check(hits)
    print(f"  100 edits p50 {median(times[2:]):.3f} ms", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--docs", type=int, default=100000)
    parser.add_argument("--rounds", type=int, default=9)
    parser.add_argument("--words", type=int, default=11)
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument(
        "--batch", type=int, default=0, help="measure this many concurrent mixed queries on the rarest plan"
    )
    parser.add_argument(
        "--plans",
        nargs="+",
        default=["all_terms", "rarest", "blocks"],
        choices=["all_terms", "rarest", "blocks"],
    )
    args = parser.parse_args()
    if args.words < 3:
        parser.error("need at least three words per document")
    if args.rounds < 1 or args.rounds > 4091 or args.docs < (args.rounds + 2) * 100:
        parser.error("use 1 to 4091 rounds and at least 100 * (rounds + 2) documents")
    if not 0 <= args.batch <= 4093:
        parser.error("batch must be between 0 and 4093")
    if args.batch:
        args.plans = ["rarest"]
    with tempfile.TemporaryDirectory() as temp:
        for plan in args.plans:
            log = Path(temp) / "server.log"
            try:
                with Server(BINARY, log, args.workers, timeout=120, max_rss_gib=8) as server:
                    run(server, plan, args.docs, args.rounds, args.batch, args.words)
                    if server.peak_rss:
                        print(f"  sampled peak server RSS {server.peak_rss / 2**20:.0f} MiB")
            except Exception:
                print(log.read_text()[-2000:], file=sys.stderr)
                raise
