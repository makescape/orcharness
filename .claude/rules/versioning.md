# Versioning shared with Inser

- **One number for both repositories.** Orcharness (Kernel, Bash, orcli, the Claude bridge and the shared RPC crate) and Inser always carry the same version, the same signed tag `v0.1.X` and one release each. A release covers both, even when only one changed. Never give either host its own tag.
- The series runs from `0.1.5` through `0.1.999`. Inser had already published `0.1.0` to `0.1.4`. No leading zeros. Increment by one per release, including `0.1.9` → `0.1.10` and `0.1.99` → `0.1.100`. Stop at `0.1.999` pending an explicit decision about the next series.
- The root `[workspace.package].version` in `Cargo.toml` is authoritative. All Rust members inherit it.
- Keep the RPC wire protocol independent. Build metadata such as `+<commit>` and local dirty markers belong in diagnostics, never in the tag. A published binary must come from the clean tagged revision.
- From this root, run `bun scripts-release.ts bump dev --inser ../inser-native --dry-run`, then the same command without `--dry-run`, once. The command refuses to bump one repository alone. When the two trees differ, give the wanted number in place of `dev`. Verify with `bun scripts-release.ts check v0.1.X`, substituting the actual tag. Review and test both repositories.
- Keep commits focused and squash each merged change on `main`. Validate the candidate before tagging. For GitHub releases, use only the verified tag run and its combined `SHA256SUMS`. Linux and macOS ship Kernel and Bash. Windows ships Kernel. Test the exact tag in an isolated `ORCLI_HOME`.
- Publish Orcharness first, then record its pin in Inser, then publish Inser: Inser refuses to publish with a pin of another number. Never move a published tag or replace its assets. Correct a released build in the next patch.

See [the release procedure](../../docs/agents/release.md) for validation and recovery.
