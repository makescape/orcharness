// Descelle une partie d'un cas du pilote termorcharness avec leur propre pilot-vault.ts : aucune cryptographie ici.
// usage: bun pilot_unseal.ts <checkout termorcharness> <hidden.enc> <cas source> <dossier> <partie...> < <clé>
// partie : un fichier du cas (`oracle.py`) ou un dossier (`reference`, `mutants`). La clé n'arrive que sur l'entrée
// standard (vaultKey) ; les fichiers sont écrits en 0600 (writeTree) dans <dossier>, que l'appelant crée et supprime.
const [repo, vault, source, out, ...parts] = process.argv.slice(2)
if (!repo || !vault || !source || !out || parts.length === 0) throw new Error('usage: pilot_unseal.ts <termorcharness> <hidden.enc> <cas> <dossier> <partie...>')
const v = await import(`${repo}/tools/bench/scripts/pilot-vault.ts`)
const files: Map<string, Buffer> = v.caseFiles(v.unseal(v.vaultKey(), vault), source)
const kept = new Map([...files].filter(([path]) => parts.some((p) => path === p || path.startsWith(`${p}/`))))
if (kept.size === 0) throw new Error(`rien à desceller pour ${source} (${parts.join(', ')})`)
v.writeTree(out, kept)
