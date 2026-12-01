# RLM corpus comparison

The fixture contains 240 synthetic incident reports in three partitions. The oracle contains the nine reports that jointly confirm an early webhook acknowledgement and a duplicate actual charge. Both arms use the same corpus, prompt, model and budget. The RLM prompt also asks for one measured subcall per partition and Python aggregation. Each arm opens a fresh termorcharness data directory. The elapsed time spans the whole CLI invocation. The report splits input, cache and output tokens into parent and child totals and uses the harness's API-equivalent prices.

```sh
cargo build --locked --bin termorcharness
python3 -B tools/bench/rlm/compare.py --binary target/debug/termorcharness \
  --codex-home ~/.codex --model gpt-6.1-sol --effort low \
  --output /tmp/termorcharness-rlm-report.json
```

`--codex-home` is optional and selects an already authenticated home when termorcharness cannot borrow the default login. Use `--reverse` to change arm order and a fresh report path on each run. A failed arm stays in the report. Full journals and CLI logs stay in the private temporary directory printed at startup. The CLI automatically approves actions against this generated, read-only benchmark fixture.

## Reference run on 15 November 2026

One pair on macOS arm64, Codex CLI 0.169.0, `gpt-6.1-sol` at low effort and a budget of 160,000 tokens per arm. The RLM arm made all three measured subcalls. Both matched the exact oracle. [Raw report](results/2026-11-15-macos.json)

| Configuration | Oracle | Parent tokens | Child tokens | API-equivalent USD | Elapsed |
| --- | ---: | ---: | ---: | ---: | ---: |
| Baseline | 9/9 | 67,152 | 0 | $0.0565264 | 46.779 s |
| RLM | 9/9 | 106,913 | 40,942 | $0.1354732 | 58.763 s |

An earlier 80,000-token pilot stopped the RLM arm at 84,222 tokens, after its third measured subcall and before the final answer. The baseline passed in that pilot. The reference pair measures one workload and used uncontrolled provider caches. Keep the experiment off by default.
