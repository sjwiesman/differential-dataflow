# Live full-text search in DDIR

The [recipe](../../examples/recipes/full_text.ddp) maintains `hits(query_id, document_id)` as
both documents and queries change. Each input holds one text per live ID. A nonempty query
matches when all its distinct words occur in a document, in any order. The analyzer folds
ASCII case and splits on every byte outside ASCII letters and digits. This measures exact
word search. It omits ranking, positions, stemming and Unicode word boundaries.

For a live watch, insert the query once, tail changes to `hits`, then retract the query to
release its matches. For a one-off search, account for admission, reading the results and
withdrawing the query. See the [example session](../../examples/recipes/full_text.txt).

## Three plans

The benchmark takes the analyzer from the recipe and runs each plan on a fresh server.

* [All terms](all_terms.ddp) indexes each word to its document IDs. Join every query
  word with its postings and count matches per query and document. A query containing a
  ubiquitous word creates a count for every document, even if another word is absent.
* [Rarest first](../../examples/recipes/full_text.ddp) counts documents per term hash.
  For each query, look up these counts, reject missing hashes, and join just the least
  frequent hash with its postings. Check all the original query words against each
  candidate's sorted word list. Deduplicating hashes and verifying words keeps results
  exact even on collisions. This plan stores both an inverted index and words by document.
  A change in frequency can switch the chosen term for a live query.
* [Blocks](blocks.ddp) groups a word's document IDs by integer division by 1,024.
  Intersect the sorted ID lists within each block that contains every word, starting
  with the shortest list. This works well for dense postings. Sparse IDs yield many
  short lists, and an edit can rewrite a whole list for each changed word.

## Results

Local arm64 Mac, four workers, release build at `717586b1` with these examples, diagnostics
off. One million synthetic documents, 11 distinct words each. Every document has `data`,
half have `red`, and each has one of 4,093 tags plus eight filler words. The mixed query
reads about 245 candidates with rarest first. All terms joins about 1,500,245 postings.

Median **milliseconds to add one query and maintain all hits** over seven trials after
two warmups, with the index already built. Each query is withdrawn before the next trial.

| Query | Hits | All terms | Rarest first | Blocks |
|---|---:|---:|---:|---:|
| `tagN` | 245 | 0.29 | 0.47 | 0.40 |
| `data RED tagN` | 122–123 | 164.94 | 0.46 | 4.26 |
| `data absentN` | 0 | 293.79 | 0.21 | 2.58 |
| `data red` | 500,000 | 194.40 | 114.59 | 33.66 |

Reading the mixed result took another 0.18 ms with rarest first and withdrawing it took
0.35 ms. For the broad query, reading all 500,000 IDs took 71 ms with blocks. If a client
needs only the first page, a useful next experiment is to keep a bounded result per
query and measure the cost of ranking before expanding all hits.

| Other costs | All terms | Rarest first | Blocks |
|---|---:|---:|---:|
| Index build, seconds | 1.62 | 1.76 | 5.33 |
| Sampled peak server RSS over the run, MiB | 2,717 | 2,767 | 6,337 |
| Replace 100 documents under one mixed query, median ms | 0.53 | 0.93 | 3.63 |

With **256 concurrent mixed queries** on the rarest-first plan, adding the batch took
12.63 ms, reading 31,360 hits took 4.28 ms and withdrawing the batch took 8.52 ms.
With those queries installed, flipping the colors of 100 documents took 0.67 ms.
These edits preserve term frequencies. Changes that move many queries to a new
rarest term can cost more.

Document length matters. On **100,000 documents of 100 words each**, rarest first built
the index in 1.06 s, added a mixed query in 0.34 ms and replaced 100 documents in 3.18 ms.
These synthetic cases exercise selectivity and update costs. Real text, query skew,
long-running compaction and tail latency still need measurement.

## Reproduce from the repository root

```sh
cargo build --release -p ddir-server
python3 -B interactive/bench/search/bench.py --docs 1000000 --rounds 7
python3 -B interactive/bench/search/bench.py --docs 1000000 --rounds 7 --batch 256
python3 -B interactive/bench/search/bench.py --docs 100000 --words 100 --plans rarest --rounds 7
```

The [driver](bench.py) uses the [LDBC client](../ldbc/client.py) over loopback TCP.
Update times include binary feed, both input seals and a separate `spin` round trip.
Build time sums those intervals for batches of 10,000 documents. The client trims
after each update. Read times include a binary `peek` of the entire result. Python
generation, encoding, trimming, decoding and checking are outside the timed intervals.
Each read checks every ID and diff against the expected set. The single-query edit
test replaces successive groups of 100 documents with `red Data tag1`. RSS is sampled
once per second and includes temporary work. The client stops the server above 8 GiB.

## Ranked JSON queries

[bench_ranked.py](bench_ranked.py) exercises the [turbopuffer query adapter](../../examples/pdf_search/QUERIES.md)
and [BM25 program](../../examples/pdf_search/bm25.ddp). It uses the first million eligible
comment lines from locally cached crates.io Rust sources, in sorted file order. Each
document is a comment of at least six whitespace-separated words from a source line of
at most 256 bytes. Duplicates are retained. The corpus depends on the local Cargo cache.
This is a short technical text workload. Full PDF pages have different lengths and term
distributions.

```sh
python3 -B interactive/bench/search/bench_ranked.py --rounds 20
python3 -B interactive/bench/search/bench_ranked.py --rounds 10 --edits 10
```

The driver builds the index once and shuffles 12 fixed queries each round using seed
42. They include common and selective terms such as `the`, `out of bounds` and
`connection timeout`. A full warmup round precedes measurement. Each timed request
parses JSON, replaces the previous query, reads the top ten IDs and scores from DDIR
and serializes the response. It checks the count and ordering outside the timed
interval. The edit run also replaces ten successive input rows per query by appending
the word `memory`, including retractions and reindexing in the same epoch. This is
a single client, without independent writers or network traffic.

Local arm64 Mac, four workers, release server, one million documents. Loading took
8.68 seconds and building the index took 4.83 seconds on the read-only run.
The table reports nearest-rank percentiles in milliseconds.

| Warm BM25 top 10 | Requests | p50 | p95 | p99 |
|---|---:|---:|---:|---:|
| Queries only | 240 | 3.63 | 9.24 | 12.12 |
| Ten replacements per query | 120 | 15.72 | 25.86 | 29.56 |

These results cover the resident DDIR top-ten path, including DDIR tokenization
and final ranking. Filters, composite rankings, vector scans and aggregations use
separate downstream DDIR plans and were outside this measurement. The sub-10 ms goal remains open for updates and
the read-only tail. In an earlier version, shrinking blocks from 8,192 to 1,024 documents improved the mixed
workload's median to 11.37 ms but increased read-only p95 to 13.10 ms. The example
keeps 8,192. It selects the ten shortest documents per term frequency within each
block before merging across blocks, so updates can revise the local shortlist.
