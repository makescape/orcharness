# Versioning on main

- Use `0.0.X` from `0.0.1` through `0.0.999`. Use a positive integer with one to three digits and no leading zeros. Increment by one per release, including `0.0.9` → `0.0.10` and `0.0.99` → `0.0.100`. Stop at `0.0.999` pending an explicit decision about the next series.
- The root `[workspace.package].version` in `Cargo.toml` is authoritative. All Rust members inherit it. Kernel, Bash, orcli, the Claude bridge and the shared RPC crate ship from the same commit under **one signed tag** `v0.0.X` in `makescape/orcharness`. The standalone orcli repository has no release track. Never give either host its own tag.
- Keep the RPC wire protocol independent. Build metadata such as `+<commit>` and local dirty markers belong in diagnostics, never in the tag. A published binary must come from the clean tagged revision.
- From the root, run `bun scripts-release.ts bump dev --dry-run` before `bun scripts-release.ts bump dev`. Include `--inser ../inser-native` on both commands only for a coordinated bump from the same version. Run the bump once. Verify the resulting version and lockfile with `bun scripts-release.ts check v0.0.X`, substituting the actual tag. Review and test both repositories when applicable.
- Keep commits focused and squash each merged change on `main`. Validate the candidate before tagging. For GitHub prereleases, use only the verified tag run and its combined `SHA256SUMS`. Linux and macOS ship Kernel and Bash. Windows ships Kernel. Test the exact tag in an isolated `ORCLI_HOME`.
- Inser has its own release in `makescape/inser-native`. Publish Orcharness first when changing its pin. Keep previews out of stable channels. Never move a published tag, replace its assets, or repeat the historical cleanup as part of a bump. Correct a released build in the next patch.

See [the release procedure](../../docs/agents/release.md) for validation and recovery.
