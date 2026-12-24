"""Search PDFs recursively, with one DDIR document per page."""

import argparse
import os
import re
import shutil
import subprocess
import sys
import textwrap
import unicodedata
from heapq import nsmallest
from itertools import count
from pathlib import Path
from time import perf_counter

INTERACTIVE = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(INTERACTIVE / "bench/ldbc"))
from client import encode_frame

SERVER = INTERACTIVE.parent / "target/release/ddir_server"
WORD = re.compile(r"[^\W_]+")


def normalize(text):
    text = unicodedata.normalize("NFKC", text).replace("\u00ad", "")
    return "".join(c for c in " ".join(text.split()) if c.isprintable())


def index_text(text):
    # The recipe splits on non-ASCII bytes. Hex keeps each Unicode word intact
    # and preserves equality without maintaining a separate term dictionary.
    return " ".join(w.casefold().encode().hex() for w in WORD.findall(text))


def extract(path, ocr):
    def run(*args, data=None):
        return subprocess.run(args, input=data, capture_output=True, check=True, timeout=120).stdout

    raw = run("pdftotext", "-enc", "UTF-8", path, "-").decode()
    for number, page in enumerate(raw.removesuffix("\f").split("\f"), 1):
        text = normalize(page)
        if ocr and not WORD.search(text):
            image = run("pdftoppm", "-f", str(number), "-singlefile", "-gray", "-r", "240", path)
            text = normalize(run("tesseract", "stdin", "stdout", data=image).decode())
        yield number, text


def best_span(text, wanted):
    # Find the shortest span covering every term on this page.
    last = {}
    best = None
    for match in WORD.finditer(text):
        word = match.group().casefold()
        if word in wanted:
            last[word] = match.start()
            if len(last) == len(wanted):
                start = min(last.values())
                best = min(best or (len(text) + 1, 0), (match.end() - start, start))
    return best


def excerpts(text, span, wanted):
    """Keep at least one occurrence of each term, even across a long span."""
    width, start = span
    remaining = wanted.copy()
    windows = []
    context = max(35, 90 // len(wanted))
    for match in WORD.finditer(text, start, start + width):
        word = match.group().casefold()
        if word not in remaining:
            continue
        remaining.remove(word)
        left = text.rfind(" ", 0, max(0, match.start() - context)) + 1
        right = text.find(" ", match.end() + context)
        if right == -1:
            right = len(text)
        if windows and left <= windows[-1][1] + 24:
            left, _ = windows.pop()
        windows.append((left, right))
    for left, right in windows:
        yield ("…" if left else "") + text[left:right] + ("…" if right < len(text) else "")


def display_results(query, wanted, total, shown, elapsed):
    columns = min(96, shutil.get_terminal_size().columns)
    color = sys.stdout.isatty() and not os.getenv("NO_COLOR") and os.getenv("TERM") != "dumb"

    def style(value, code):
        return f"\033[{code}m{value}\033[0m" if color else value

    def highlight(match):
        word = match.group()
        return style(word, "1;33") if word.casefold() in wanted else word

    if not wanted:
        summary = "Enter at least one word to search."
    elif not total:
        summary = f"No pages matched “{query}”"
    else:
        count = f"{total:,} matching page{'s' if total != 1 else ''}"
        if total > len(shown):
            count = f"Showing {len(shown)} of {count}"
        summary = f"{count} for “{query}”"
    summary = textwrap.fill(summary, width=columns)
    if wanted:
        duration = f"{elapsed * 1000:.2f} ms" if elapsed < 1 else f"{elapsed:.2f} s"
        gap = "  ·  " if len(summary) + len(duration) + 5 <= columns else "\n"
        summary += gap + duration
    print(style(summary, "1"))

    digits = len(str(len(shown)))
    indent = " " * (digits + 3)
    width = max(1, columns - len(indent))
    for rank, (span, path, page, content) in enumerate(shown, 1):
        label = f"{rank:>{digits}}.  "
        name = "".join(c if c.isprintable() else "?" for c in str(path))
        location = f"page {page}"
        title = ("\n" + indent).join(textwrap.wrap(name, width=width, break_on_hyphens=False))
        gap = "  ·  " if len(name) + len(location) + 5 <= width else "\n" + indent
        print()
        print(label + style(title, "1") + gap + style(location, "1;36"))
        for excerpt in excerpts(content, span, wanted):
            for line in textwrap.wrap(excerpt, width=width, break_on_hyphens=False):
                print(indent + WORD.sub(highlight, line))


class Search:
    def __init__(self, process):
        self.process = process
        self.epoch = 0
        self.query = ""
        self.files = {}
        self.pages = {}
        self.ids = count()
        self.command("load pdf from examples/recipes/full_text.ddp")

    def command(self, header, payload=b""):
        self.process.stdin.write(header.encode() + b"\n" + payload)
        self.process.stdin.flush()
        rows = []
        while line := self.process.stdout.readline():
            _, kind, body = line.decode().rstrip().split(" ", 2)
            if kind == "ok":
                return rows
            if kind != "data":
                raise RuntimeError(body)
            rows.append(body)
        raise RuntimeError("DDIR server stopped unexpectedly")

    def feed(self, port, changes):
        if changes:
            ids, texts, diffs = zip(*changes)
            frame = encode_frame(("int", ("list", "int")), ids, diffs, texts)
            self.command(f"feed pdf {port} time={self.epoch} frame {len(frame)}", frame)

    def advance(self):
        self.command(f"seal pdf 0 {self.epoch + 1}")
        self.command(f"seal pdf 1 {self.epoch + 1}")
        self.command(f"trim pdf::hits {self.epoch}")
        self.epoch += 1

    def refresh(self, directory, ocr):
        paths = sorted(
            p
            for p in directory.rglob("*")
            if p.suffix.lower() == ".pdf" and not p.is_symlink() and p.is_file()
        )
        changes = []

        def change(key, text, diff):
            changes.append((key, index_text(text), diff))
            if len(changes) >= 128:
                self.feed(0, changes)
                changes.clear()

        def remove(path):
            if path in self.files:
                _, ids = self.files.pop(path)
                for key in ids:
                    change(key, self.pages.pop(key)[2], -1)

        for path in self.files.keys() - set(paths):
            remove(path)
        for path in paths:
            relative = path.relative_to(directory)
            try:
                stat = path.stat()
                stamp = (stat.st_mtime_ns, stat.st_size, stat.st_ino)
                if path in self.files and self.files[path][0] == stamp:
                    continue
                remove(path)
                pages = list(extract(path, ocr))
            except (OSError, subprocess.SubprocessError) as error:
                reason = (
                    error.stderr.decode(errors="replace") if getattr(error, "stderr", None) else str(error)
                )
                print(f"Skipping {relative}: {reason.strip()}", file=sys.stderr)
                continue
            ids = []
            for number, text in pages:
                if WORD.search(text):
                    key = next(self.ids)
                    self.pages[key] = (relative, number, text)
                    ids.append(key)
                    change(key, text, 1)
            self.files[path] = stamp, ids
            if len(ids) < len(pages):
                hint = "" if ocr else " Try --ocr for scans."
                print(f"{relative}: {len(pages) - len(ids)} pages without text.{hint}", file=sys.stderr)
        self.feed(0, changes)
        self.advance()
        print(f"Indexed {len(self.pages)} pages from {len(self.files)} PDFs.", file=sys.stderr)

    def search(self, query, limit):
        started = perf_counter()
        text = normalize(query)
        changes = [(0, self.query, -1)] if self.query else []
        self.query = index_text(text)
        if self.query:
            changes.append((0, self.query, 1))
        self.feed(1, changes)
        self.advance()
        rows = self.command("peek pdf::hits")
        wanted = {w.casefold() for w in WORD.findall(text)}
        hits = (self.pages[int(row.split(" val=")[1])] for row in rows)
        if len(wanted) == 1:
            hits = nsmallest(limit, hits)
        ranked = ((best_span(content, wanted), path, page, content) for path, page, content in hits)
        shown = nsmallest(limit, ranked)
        display_results(text, wanted, len(rows), shown, perf_counter() - started)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "directory", type=Path, help="folder to search recursively (use . for the current folder)"
    )
    parser.add_argument("query", nargs="*", help="all words on the same page. Omit for interactive search")
    parser.add_argument("--limit", type=int, default=10, help="maximum pages to display")
    parser.add_argument("--ocr", action="store_true", help="use Tesseract on pages without text")
    args = parser.parse_args()
    if args.limit < 1:
        parser.error("--limit must be at least 1")
    directory = args.directory.expanduser()
    try:
        with os.scandir(directory):
            pass
    except FileNotFoundError:
        parser.error(f"directory does not exist: {directory}. Use . to search the current folder.")
    except NotADirectoryError:
        parser.error(f"expected a directory: {directory}")
    except OSError as error:
        parser.error(f"cannot read directory {directory}: {error.strerror}")
    directory = directory.resolve()
    if not SERVER.is_file():
        parser.error("build the server first with cargo build --release -p ddir-server")
    for tool in ["pdftotext"] + (["pdftoppm", "tesseract"] if args.ocr else []):
        if not shutil.which(tool):
            parser.error(f"missing {tool} on PATH")

    env = dict(os.environ, DDIR_BIND="", DDIR_WS_BIND="", DDIR_DIAGNOSTICS="0")
    with subprocess.Popen(
        [SERVER], cwd=INTERACTIVE, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as proc:
        engine = Search(proc)
        engine.refresh(directory, args.ocr)
        if args.query:
            if sys.stdout.isatty():
                print()
            engine.search(" ".join(args.query), args.limit)
        else:
            if sys.stdin.isatty():
                print("Enter search words, :reload to refresh the directory, or :quit.")
            while True:
                try:
                    query = input("\nsearch> " if sys.stdin.isatty() else "").strip()
                except EOFError:
                    break
                if query == ":quit":
                    break
                if query == ":reload":
                    engine.refresh(directory, args.ocr)
                elif query:
                    print()
                    engine.search(query, args.limit)
        engine.command("exit")


if __name__ == "__main__":
    main()
