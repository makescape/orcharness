# Debug mode — tasks

Spec: [spec.md](spec.md) · Design: [design.md](design.md)

```mermaid
flowchart LR
    T1["T1 trace.rs: file, line format, mask"] --> T2["T2 client.rs + daemon.rs: traced lines, log_tail"]
    T2 --> T3["T3 main.rs: --debug, ORCLI_DEBUG"]
    T4["T4 doctor.rs: collect, verdict, render"] --> T5["T5 main.rs: orcli doctor"]
    T2 --> T5
    T4 --> T6["T6 tui: /doctor dialog, trace notice"]
    T3 --> T6
    T5 --> T7["T7 DESIGN.md, README.md"]
    T6 --> T7
    T7 --> T8["T8 validation, real harness"]
```

- [x] **T1** — `src/trace.rs`: append-only JSON lines, header, rotation at 5 MB, `mask`. (AC5, AC6)
- [x] **T2** — `src/client.rs` records each line in and out with the duration of an answer;
  `src/daemon.rs` gives the client the active trace and reads the end of the daemon's log. (AC5, AC4)
- [x] **T3**. `src/main.rs`: `--debug`, `ORCLI_DEBUG`, usage in both languages. (AC5, AC7, AC10)
- [x] **T4** — `src/doctor.rs`: `collect`, `verdict`, `render`. (AC1, AC2, AC3, AC10)
- [x] **T5**. `src/main.rs`: `orcli doctor [--json]`, the data folder held by another harness. (AC1 to AC4)
- [x] **T6** — `src/tui`: `/doctor` and `/diagnostic`, the report dialog, the trace notice of the
  home screen. (AC8, AC9)
- [x] **T7** — `DESIGN.md` (report dialog, trace notice), `README.md` (`doctor`, `--debug`).
- [x] **T8**. fmt, clippy on the three targets, tests, `orcli doctor` against the real harness.
