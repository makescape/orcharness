# @termorcharness/harness-client

The TypeScript contract between a client (the desktop app, a future mobile app) and the termorcharness: the
request and response envelopes, the method names (`HarnessMethod`, `LegacyHarnessMethod`, `ConnectionMethod`),
`PROTOCOL_VERSION` and the plain data types that cross the boundary.

`src/contract.ts` is generated from the Rust types of `host/termorcharness-rpc` (`ts-rs`); never edit it by hand.
`index.ts` re-exports it. The package has no runtime dependency.

## Regenerate

```sh
TERMORCHARNESS_WRITE_CONTRACT=1 cargo test -p termorcharness-rpc typescript
cd apps/desktop && bun x tsc -b    # see what the window must change
```

Without `TERMORCHARNESS_WRITE_CONTRACT`, the test `typescript::the_typescript_contract_is_current` fails, naming the first
different line, whenever the versioned file no longer matches the Rust types.

## Consumers

Install this directory as `@termorcharness/harness-client` with Bun. Consumers resolve it through their package manager.
