# Search a directory of PDFs

Run from the repository root with Python 3.9+, Poppler's `pdftotext`, and the
release DDIR server. On macOS, `brew install poppler` supplies the PDF tools.
No Python packages are required.

```sh
cargo build --release -p ddir-server
python3 -B interactive/examples/pdf_search/search.py .
```

Replace `.` with any directory to search its PDFs and subdirectories. At
`search>`, type or paste a [turbopuffer JSON query](QUERIES.md).

```json
{
  "rank_by": ["text", "BM25", "shared arrangements"],
  "filters": ["page", "Lte", 10],
  "top_k": 5,
  "include_attributes": ["filename", "page"]
}
```

On an interactive POSIX terminal, Enter adds a line while the object is open.
The query runs as soon as the outer `}` completes a valid JSON object. Use
the arrow keys and Backspace to fix syntax errors or Ctrl-C to discard the
current input. Set `NO_COLOR=1` to disable highlighting for queries and results.

Use `:reload` to pick up added, replaced and removed PDFs. Files with unchanged
size, modification time and inode are reused. Use `:quit` to discard the index
and exit. Both server network listeners are disabled. Processing stays on this
machine.

For scanned pages, add `--ocr`. This requires `pdftoppm` from Poppler and
Tesseract (`brew install tesseract` on macOS). Only pages with no extracted
letters or digits go through OCR. A scan with an existing text header can
therefore be missed. Unreadable files are reported and skipped.

Each page is a document. BM25 scores pages containing any query term. Use
`ContainsAllTokens` to require all terms or `ContainsTokenSequence` for a
phrase. The index and extracted pages must fit in memory. Text extraction
order, line breaks and OCR accuracy can affect the results.
