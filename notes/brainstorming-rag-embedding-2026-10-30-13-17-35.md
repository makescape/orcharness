# Brainstorming · embeddings / RAG in escape (30/10/2026, 13 h 17)

Status: reflection, nothing approved. Any implementation deviates from the design, must be marked “proposed” and approved
before being coded.

## Starting point

`escape.grep` exists (flags `search.grep`, `search.index`): exact regex search, response in 12 to 40 ms on the
Linux kernel with the trigram index, fresh except for writes. The question: where would an embedding model (semantic
search, RAG) provide something grep does not?

## What we know about the market

- **Cursor** combines semantic search and grep, and says the combination gives the best results. Measured user-side
  gain: modest (+0.3% of code retained in A/B). The average +12.5% precision on their benchmarks comes from third-party
  summaries, not verified on the original page.
  <https://cursor.com/en-US/blog/semsearch>
- **Claude Code** started with RAG + a local vector database, then moved to model-driven grep/glob
  (“agentic search generally works better”, as reported by Boris Cherny). Reasons cited second-hand: simplicity,
  freshness, privacy, reliability.
  <https://newsletter.pragmaticengineer.com/p/building-claude-code-with-boris-cherny>
- Morph (competitor, with caution) claims +19.9 points with grep + semantic search compared with grep alone.
  <https://morphllm.com/blog/semantic-search>

## Where it could be useful

1. **Conceptual questions without a known identifier** (“where are retries after an error handled?”) in a large,
   unfamiliar repository. grep needs the right word; the model guesses it by iterating, one cell per attempt.
2. **Instruction in French, code in English.** The French instruction for “density” does not find the English identifier
   `density`. The model often translates by itself; semantics fill the gap without an attempt.
3. **Journal and transcripts**: “have we already fixed this bug in another task?”, finding a past decision or card,
   suggesting an approval rule. Today this is FTS5, so exact words. Best usefulness/cost ratio: small corpus, changes
   little, already ours.
4. **Docs and free text** (`DESIGN.md`, `PRODUCT.md`, tickets): where grep is weakest.

## Where it would be useless or harmful

- **Exact symbols and regex**: trigrams are exact and faster.
- **Freshness**: grep finds a written file right away; an embedding requires recalculation for each
  modification, is slower and approximate.
- **Privacy**: a remote embedding model would send the entire repository to the provider, including what the
  model would never have read. Contrary to the sandbox logic. A local model is needed (Rust: candle / ONNX;
  or Ollama on 127.0.0.1).
- **Cost**: local embeddings on the Linux kernel (1.6 GiB) = hours, versus 4.7 s for the trigram index.

## Possible path, if measurement shows a gap

Phase 3 “proposed”, behind a flag (e.g. `search.semantic`, experimental):

- start with the **journal** (point 3), the least risky case;
- for code: split by definition (functions, classes), to be done with the tree-sitter definitions index that is
  still missing; vectors stored alongside the commit index (`<data>/index/<repository>/<commit>/`), same layer as
  modified files, lazy recalculation;
- storage: SQLite (vector extension) or memory-mapped file, like postings;
- exposed through `escape.search(question)`, **in addition to** `escape.grep`, never in its place;
- journal: summary only (like `search.grep`), embedding model and version in `task.created`.

## Before deciding

First measure with a real turn: does the model fail on conceptual questions, or does it manage by chaining greps? Count
search cells, tokens and accuracy of cited files, with and without `search.grep`. Add an instruction in French on English
code to test point 2.
