"""Run turbopuffer JSON queries over PDF pages or JSONL documents in DDIR."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import unicodedata
from itertools import count
from pathlib import Path
from time import perf_counter

import query_prompt
import ranked
import tpuf

INTERACTIVE = Path(__file__).resolve().parents[2]
SERVER = INTERACTIVE.parent / "target/release/ddir_server"


def normalize(text):
    text = unicodedata.normalize("NFKC", text).replace("\u00ad", "")
    return "".join(c for c in " ".join(text.split()) if c.isprintable())


def extract(path, ocr):
    def run(*args, data=None):
        return subprocess.run(args, input=data, capture_output=True, check=True, timeout=120).stdout

    raw = run("pdftotext", "-enc", "UTF-8", path, "-").decode()
    for number, page in enumerate(raw.removesuffix("\f").split("\f"), 1):
        text = normalize(page)
        if ocr and not ranked.WORD.search(text):
            image = run("pdftoppm", "-f", str(number), "-singlefile", "-gray", "-r", "240", path)
            text = normalize(run("tesseract", "stdin", "stdout", data=image).decode())
        yield number, text


def duration_text(elapsed):
    return f"{elapsed * 1000:.2f} ms" if elapsed < 1 else f"{elapsed:.2f} s"


def use_color():
    return sys.stdout.isatty() and not os.getenv("NO_COLOR") and os.getenv("TERM") != "dumb"


def print_json(result, elapsed=None):
    terminal = sys.stdout.isatty()
    text = json.dumps(result, ensure_ascii=False, allow_nan=False, indent=2 if terminal else None)
    if use_color():
        text = query_prompt.color_json(text)
    print(text, flush=True)
    if terminal and elapsed is not None:
        print(f"\nQuery time  {duration_text(elapsed)}", file=sys.stderr)


class Search:
    def __init__(self, process):
        self.process = process
        self.files = {}
        self.ids = count()
        self.index = ranked.Index(self.command)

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

    def refresh(self, directory, ocr):
        paths = sorted(
            p
            for p in directory.rglob("*")
            if p.suffix.lower() == ".pdf" and not p.is_symlink() and p.is_file()
        )

        def remove(path):
            if path in self.files:
                _, ids = self.files.pop(path)
                for key in ids:
                    self.index.remove(key)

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
                if ranked.WORD.search(text):
                    key = next(self.ids)
                    ids.append(key)
                    self.index.add(
                        {
                            "id": key,
                            "filename": str(relative),
                            "page": number,
                            "title": relative.stem,
                            "text": text,
                            "body": text,
                            "content": text,
                        }
                    )
            self.files[path] = stamp, ids
            if len(ids) < len(pages):
                hint = "" if ocr else " Try --ocr for scans."
                print(f"{relative}: {len(pages) - len(ids)} pages without text.{hint}", file=sys.stderr)
        print(f"Indexed {len(self.index.rows)} pages from {len(self.files)} PDFs.", file=sys.stderr)

    def request(self, body):
        started = perf_counter()
        result = tpuf.query(self.index, body)
        elapsed = perf_counter() - started
        result["performance"] = {"query_execution_ms": round(elapsed * 1000, 3)}
        print_json(result, elapsed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "directory", type=Path, help="PDF folder (use . for the current folder) or a JSONL document file"
    )
    parser.add_argument(
        "query", nargs="?", help="turbopuffer JSON query object. Omit for interactive search"
    )
    parser.add_argument("--ocr", action="store_true", help="use Tesseract on pages without text")
    parser.add_argument(
        "--json", action="store_true", help="read a turbopuffer query body from arguments or stdin"
    )
    args = parser.parse_args()
    request = None
    if args.query is not None or args.json:
        raw = args.query if args.query is not None else sys.stdin.read()
        try:
            request = query_prompt.parse_query(raw)
        except (ValueError, TypeError) as error:
            parser.error(f"Expected a turbopuffer JSON query object. {error}")
    directory = args.directory.expanduser()
    jsonl = directory.suffix.lower() == ".jsonl" and directory.is_file()
    if not jsonl:
        try:
            with os.scandir(directory):
                pass
        except FileNotFoundError:
            parser.error(f"directory does not exist: {directory}. Use . to search the current folder.")
        except NotADirectoryError:
            parser.error(f"expected a directory or JSONL file: {directory}")
        except OSError as error:
            parser.error(f"cannot read directory {directory}: {error.strerror}")
    directory = directory.resolve()
    if not SERVER.is_file():
        parser.error("build the server first with cargo build --release -p ddir-server")
    for tool in ([] if jsonl else ["pdftotext"]) + (["pdftoppm", "tesseract"] if args.ocr else []):
        if not shutil.which(tool):
            parser.error(f"missing {tool} on PATH")

    env = dict(os.environ, DDIR_BIND="", DDIR_WS_BIND="", DDIR_DIAGNOSTICS="0")
    with subprocess.Popen(
        [SERVER], cwd=INTERACTIVE, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as proc:
        engine = Search(proc)
        if jsonl:
            with directory.open(encoding="utf-8") as source:
                for number, line in enumerate(source, 1):
                    try:
                        engine.index.add(json.loads(line))
                    except ValueError as error:
                        parser.error(f"line {number}: {error}")
        else:
            engine.refresh(directory, args.ocr)
        if request is not None:
            try:
                engine.request(request)
            except (ValueError, TypeError, OverflowError) as error:
                parser.error(str(error))
        else:
            if sys.stdin.isatty():
                commands = ":cancel, :quit" if jsonl else ":reload, :cancel, :quit"
                print(f"Enter a turbopuffer JSON object or use {commands}.")
            read_query = query_prompt.reader(use_color())
            while True:
                try:
                    query = read_query()
                    if query == ":quit":
                        break
                    if query == ":cancel":
                        continue
                    if query == ":reload":
                        if jsonl:
                            raise ValueError(":reload requires a PDF directory")
                        engine.refresh(directory, args.ocr)
                    else:
                        engine.request(query)
                except EOFError:
                    break
                except (ValueError, TypeError, OverflowError) as error:
                    print_json({"error": str(error)})
        engine.command("exit")


if __name__ == "__main__":
    main()
