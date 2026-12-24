# Search a directory of PDFs

Run from the repository root with Python 3.9+, Poppler's `pdftotext`, and the
release DDIR server. On macOS, `brew install poppler` supplies the PDF tools.
No Python packages are required.

```sh
cargo build --release -p ddir-server
python3 -B interactive/examples/pdf_search/search.py . "shared arrangements" --limit 3
```

This searches the papers in the repository. Substitute a directory for `.` to
search its PDFs and subdirectories. A hit includes the relative path, the PDF
page number starting at 1, and a text excerpt. The default limit is 10 pages.
The summary times query preparation, DDIR updates, result retrieval and ranking.
It excludes PDF indexing, excerpt formatting and terminal output.
If the search words are far apart, the result shows separate excerpts from
the same page. Matching words are highlighted in color on supported terminals.
Set `NO_COLOR=1` for plain text. Redirected output is always plain text.

For repeated searches, omit the query to keep the index in memory. This
example uses the current directory, which includes the repository's four PDFs.

```sh
python3 -B interactive/examples/pdf_search/search.py .
```

Enter words at the prompt. Use `:reload` to pick up additions, replacements
and removals, then run another query. Files with unchanged size, modification
time and inode are reused. Use `:quit` to exit and discard the index. Both
server network listeners are disabled. Processing stays on this machine.

For scanned pages, add `--ocr`. This requires `pdftoppm` from Poppler and
Tesseract (`brew install tesseract` on macOS). Only pages with no extracted
letters or digits go through OCR. A scan with an existing text header can
therefore be missed. Unreadable files are reported and skipped.

## What matches

Every distinct query word must occur on the same page, in any order. Shell
quotes group command arguments. They do not require an exact phrase. The
client normalizes Unicode, splits on non-alphanumeric characters and folds
case. It encodes each word as hex so the [DDIR search recipe](../recipes/full_text.ddp)
can index it as a single ASCII token. The recipe maintains matches for the
current query as pages change.

For multiword searches, Python ranks the matching pages by the shortest span
containing all query words, breaking ties by earlier occurrence. This scans
the matching text, so broad queries can cost more even with a small display
limit. The index and extracted pages must fit in memory. Text extraction order,
line breaks and OCR accuracy can affect the results.
