# Local turbopuffer query bodies

Pass a [turbopuffer v2 query](https://turbopuffer.com/docs/query) directly to the PDF CLI.
The local adapter reads the JSON body. It does not start an HTTP service, need credentials,
call turbopuffer or emulate its storage, billing or consistency options.

From the repository root, build `cargo build --release -p ddir-server`, then try this query.

```sh
python3 -B interactive/examples/pdf_search/search.py . --json <<'JSON'
{
  "rank_by": ["text", "BM25", "shared arrangements"],
  "filters": ["And", [
    ["page", "Lte", 10],
    ["text", "ContainsAllTokens", "shared arrangements"]
  ]],
  "top_k": 3,
  "include_attributes": ["filename", "page"]
}
JSON
```

Pass a single quoted JSON object as an argument for a one-shot search, or omit
the query and `--json` to keep the index in memory. The CLI accepts only turbopuffer
JSON objects. Set `top_k` or `limit` inside each query.

At `search>` on a POSIX terminal with cursor controls, the prompt highlights JSON
as you type. Press Enter to continue an open object. The outer `}` runs the query
immediately once the JSON is valid. A bracketed paste is checked as a whole.
Syntax errors stay editable. Use Ctrl-C or type `:cancel` on its own line to start
over. Pipes and basic terminals read complete lines. The prompt rejoins quoted
keys and values split by a pasted line break. Use `\n` for an intentional newline
inside a string. The `--json` option expects strict JSON.

The first BM25 query for each field builds its index, and later requests reuse
it. PDF `:reload` updates indexed fields. Query timing includes field index
construction on first use and excludes PDF extraction, JSON parsing and display.

Each PDF page has an integer `id` local to the session, relative `filename`, one-based
`page`, and the filename stem as `title`. The aliases `text`, `content`, and `body` hold
the same page text. Pick one to avoid indexing it multiple times. For structured input,
pass a `.jsonl` file instead of a directory. Each line must be an object with a unique
string or integer `id`. Attribute types should be consistent across rows. For example,
save the following two lines as `papers.jsonl`.

```jsonl
{"id":1,"title":"Shared arrangements","body":"Index reuse","year":2019,"tags":["dataflow"],"vector":[0.2,0.9]}
{"id":2,"title":"Search","body":"Shared indexes","year":2024,"tags":["search"],"vector":[0.8,0.1]}
```

```sh
python3 -B interactive/examples/pdf_search/search.py papers.jsonl --json <<'JSON'
{
  "queries": [
    {"rank_by": ["Sum", [
      ["Product", 3, ["title", "BM25", "shared"]],
      ["body", "BM25", "shared"]
    ]], "top_k": 10, "include_attributes": ["title"]},
    {"rank_by": ["vector", "ANN", [0.7, 0.3]], "top_k": 10, "include_attributes": ["title"]}
  ],
  "rerank_by": ["RRF", {"weights": [2, 1]}],
  "limit": 2
}
JSON
```

## Supported subset

| Area | Accepted syntax |
|---|---|
| [Ranking](https://turbopuffer.com/docs/fts) | Field `BM25`, nested `Sum`, `Max`, scalar `Product`, numeric `Attribute`, constants and filter boosts |
| Ordering | `rank_by` or `order_by` with a single `[field, "asc"]` or `[field, "desc"]` pair or a list of pairs |
| [Filters](https://turbopuffer.com/docs/filtering) | `And`, `Or`, `Not`, `Eq`, `NotEq`, `In`, `NotIn`, `Lt`, `Lte`, `Gt`, `Gte` and their `Any` variants, `Contains`, `ContainsAny`, `Glob`, `IGlob` and their negations |
| Text matching | `ContainsAllTokens`, `ContainsAnyToken`, `ContainsTokenSequence`. Optional fourth argument `{"last_as_prefix": true}` on the first two or BM25 |
| Projection and pagination | `include_attributes`, `exclude_attributes`, `compute_attributes` for individual scores or `VectorDist`, `offset`, `top_k`, numeric `limit` or `limit.total` and `limit.per` |
| [Aggregations](https://turbopuffer.com/docs/aggregations) | `aggregate_by` with `Count`, `Sum`, `Min`, `Max`, `Avg`, optional `group_by` list of scalar attributes |
| [Hybrid search](https://turbopuffer.com/docs/hybrid) | Up to 16 `queries` over the same local data, optional `rerank_by` with `RRF`, `rank_constant` and `weights` |
| Dense vectors | `ANN` and `kNN` both run **exact cosine scans** of supplied numeric vectors in DDIR. No approximate index or automatic embedding |

The response contains `rows`, `aggregations`, `aggregation_groups` or `results`, with local
timing in `performance.query_execution_ms`. Rank scores and distances use `$dist`.
The terminal shows indented, syntax-highlighted JSON with query time beneath it.
Set `NO_COLOR=1` to keep indentation without highlighting. Redirected output
keeps one plain JSON object per line, including the timing field.
A multi-query with reciprocal rank fusion returns a single list of rows.

## Execution and differences

[DDIR](bm25.ddp) maintains term frequencies, document lengths and corpus statistics.
BM25 scores any matching term. To require every word or a phrase, add a token filter.
The local analyzer folds case and uses Unicode alphanumeric runs. String arrays contribute
to one field, and missing fields count as empty documents. Local tokenization, tie-breaking
(by insertion order), null handling and scores can differ from the hosted service.
The scoring constants are k1 = 1.2, b = 0.75, k3 = 8. Glob patterns support
`*`, `?`, character classes, ranges and negated classes.

### Execution boundary

[The Python compiler](tpuf.py) validates the request and generates DDIR expressions.
[The client](ranked.py) encodes input changes, applies Unicode normalization and
case folding, and converts word separators to spaces. DDIR splits text into tokens,
counts query terms and maintains postings keyed by field and token. The Python
client uses the final document IDs to format requested attributes. It never reads
candidate scores for filtering or ranking.

* Simple BM25 requests with offset plus limit at most ten run entirely in
  [bm25.ddp](bm25.ddp). For one term, only the shortest ten documents at each
  term frequency can win. For several terms, each block sums contributions per
  document before taking its best ten. A final reduction merges the winners and
  applies the requested offset and limit.
* Other queries use a downstream DDIR program. It imports live clause scores and
  lazily materialized columns by document ID. DDIR evaluates Boolean expressions,
  token and phrase tests, globs, vector distances and score combinations. Filters
  run before per-group limits, block top-k, global top-k and pagination.
  Aggregates and reciprocal rank fusion run in DDIR too. An unfused batch runs
  its subqueries sequentially. A fused batch runs as one program.
* Each read returns only the requested page of rows or groups, or a global
  aggregate. The ordinal on each row comes from DDIR. The client uses it to
  place responses from different workers in the correct JSON array slots.
* The session keeps the field indexes and one downstream program. Changing
  BM25 terms updates probes. Changing a compiled expression or a limit can
  replace the downstream program. Cold column builds, plan installation,
  wide filters and full vector scans can all add latency. Text predicates
  can scan token lists and broad filtered queries can still score every
  matching document inside DDIR.

Scalar metadata supports null, Boolean, numeric and string values. Integer
parts and integer sums must fit signed 64 bits. Use scalar attributes for
ordering and grouping, flat arrays for membership, and consistent dimensions
for nonzero vectors.

This is a syntax subset. Unsupported operators and request keys return errors.
Examples include sparse vectors, model reranking, `Embed`, fuzzy and regex filters,
highlight expressions and service-specific options. The adapter has no schema or
access-control enforcement. See [benchmarks](../../bench/search/README.md) for the measured workload.

Run the integration tests with `python3 -B -m unittest discover -s interactive/examples/pdf_search`.
