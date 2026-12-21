// Unseals a part of a orcharness-kernel pilot case with their own pilot-vault.ts: no cryptography here.
// usage: bun pilot_unseal.ts <orcharness-kernel checkout> <hidden.enc> <source case> <folder> <part...> < <key>
// part: a file of the case (`oracle.py`) or a folder (`reference`, `mutants`). The key arrives only on standard
// input (vaultKey); the files are written as 0600 (writeTree) in <folder>, which the caller creates and removes.
const [repo, vault, source, out, ...parts] = process.argv.slice(2)
if (!repo || !vault || !source || !out || parts.length === 0) throw new Error('usage: pilot_unseal.ts <orcharness-kernel> <hidden.enc> <case> <folder> <part...>')
const v = await import(`${repo}/tools/bench/scripts/pilot-vault.ts`)
const files: Map<string, Buffer> = v.caseFiles(v.unseal(v.vaultKey(), vault), source)
const kept = new Map([...files].filter(([path]) => parts.some((p) => path === p || path.startsWith(`${p}/`))))
if (kept.size === 0) throw new Error(`nothing to unseal for ${source} (${parts.join(', ')})`)
v.writeTree(out, kept)
