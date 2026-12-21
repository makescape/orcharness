# Provenance of the imported cases

Source: the orcharness-kernel repository (Makescape), `tools/bench/ladder/cases/*` (slug, wordfreq, ratelimit, ledger, slots,
exprcalc, orders), `tools/bench/code-mode/workload.py` and `tools/bench/pilot/` (public parts and encrypted vault),
commit `24def84` (see `SOURCE_COMMIT`), extracted read only by `bench/tc/import.sh <checkout> [REF]`
(`git archive` of commit `REF`). The ladder and code-mode cases have not changed since their import at commit `268579f`. License: Apache-2.0 (LICENSE and NOTICE of the repository).
`bench/local/tasks/t10..t12` come from `native-comparison` (inventory) and `kernel/bench/fixtures` (bug, ventes).

Not imported: `decisive` (parked there: Harbor, SWE-bench, spawn_task orchestration through `orcharness-kerneld`),
`repeat-maison` (protocol of a campaign on the native-comparison cases, no new case),
`runtime/context-lifecycle` (tests orcharness-kernel's compaction and session resumption), `code-mode` in
interactive mode (PTY); only its read-only workload is taken (t20).
The checks of each `case.json` are replayed by `bench/tc/tcverify.py` (types `cell`, `unchanged`, `onlyChanged`).

## Pilot (t24 to t28)

`bench/tc/pilot/` takes orcharness-kernel's pilot bench (`tools/bench/pilot/`): `protocol.json`, each
`cases/<case>/case.json`, the `repo/` of the `multifile`, `tool-heavy` and `long-context` cases, and `hidden.enc` copied as is.
`stop-continue` and `resume-restart` replay the repository and the oracle of `multifile` (`sharedRepo` of the protocol). The
hidden files (oracles, references, mutants of `tool-heavy`) are never copied in clear: they stay in
`hidden.enc` (AES-256-GCM).

The generated tasks (`gen_tasks.py`) are `bench/local/tasks/t24..t28`. Their `verify.sh` and `ref.sh` unseal the
useful part of the case (`pilotcase.py`, then `pilot_unseal.ts`, which calls orcharness-kernel's `pilot-vault.ts` through
`bun`) in a private folder removed after use; two variables: `LH_ORCHARNESS_DIR` (orcharness-kernel checkout) and
`LH_PILOT_KEY_FILE` (vault key, default `~/.config/orcharness-pilot/vault.key`, passed on `bun`'s standard
input only). See `bench/local/README.md`, section "orcharness-kernel pilot cases".
