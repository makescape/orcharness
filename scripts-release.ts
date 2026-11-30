#!/usr/bin/env bun
// Prepares a signed release of codeharness for `makescape/codeharness-releases`, one archive per
// target, without the desktop app: Codescape and inser both read the catalog this writes.
//
//   bun scripts-release.ts --key <ed25519.pem> [--out <dir>] [--min-codescape 0.1.0]
//                          [--previous <codeharness-catalog.json> | --no-previous]
//                          [--previous-public-key <hex>] [--catalog-name <file name>]
//                          [--carry <signed catalog> --carry-public-key <hex>] <package.tar.gz>...
//
// Each archive is a package built by `bun scripts-package.ts --archive` from the commit of tag
// `v<version>`; it is copied as `codeharness-<target>.tar.gz`. The catalog keeps the previous
// release's entries (their signature checked first, by default the latest published catalog)
// and adds one entry per archive. It is the exact UTF-8 JSON string signed in Ed25519, written
// with its signature as `codeharness-catalog.json`. Nothing is published: the script prints the
// `gh release` commands to run once the assets are checked.
//
// A key rotation (30/11/2026: a key generated on Windows, the former one on the MacBook): the
// new catalog goes under `--catalog-name codeharness-catalog-next.json`, and `--carry` copies the
// former `codeharness-catalog.json` unchanged (its signature checked against `--carry-public-key`),
// so that an app that trusts only the former key sees the same feed until it trusts both.
import { createHash, createPrivateKey, createPublicKey, sign, verify } from 'node:crypto'
import { copyFileSync, existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { basename, dirname, join, resolve } from 'node:path'

const REPOSITORY = 'makescape/codeharness-releases'
/** The latest release's catalogs, the one of a key rotation first: it holds every entry. */
const LATEST = ['codeharness-catalog-next.json', 'codeharness-catalog.json'].map(
  name => `https://github.com/${REPOSITORY}/releases/latest/download/${name}`,
)
const STABLE = /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/
const ARCHIVE_LIMIT = 512 * 1024 * 1024
const CATALOG_LIMIT = 64 * 1024
const KEPT = 49

const root = import.meta.dir
const args = process.argv.slice(2)
const flag = (name: string) => args.includes(name)
const option = (name: string) => {
  const at = args.indexOf(name)
  if (at < 0) return undefined
  const value = args[at + 1]
  if (!value || value.startsWith('--')) throw new Error(`${name} attend une valeur`)
  return value
}
const valued = new Set([
  '--key',
  '--out',
  '--min-codescape',
  '--previous',
  '--previous-public-key',
  '--catalog-name',
  '--carry',
  '--carry-public-key',
])
const archives = args.filter((arg, at) => !arg.startsWith('--') && !valued.has(args[at - 1] ?? ''))

function run(cmd: string[], cwd = root): string {
  const result = Bun.spawnSync(cmd, { cwd, stdout: 'pipe', stderr: 'pipe' })
  if (result.exitCode !== 0) throw new Error(`${cmd.join(' ')} : ${result.stderr.toString().trim()}`)
  return result.stdout.toString()
}

const keyFile = option('--key')
if (!keyFile) throw new Error('--key <clé Ed25519 PEM> est obligatoire')
if (archives.length === 0) throw new Error('au moins une archive de paquet est attendue')
const privateKey = createPrivateKey(readFileSync(keyFile))
if (privateKey.asymmetricKeyType !== 'ed25519') throw new Error('la clé de release doit être Ed25519')
const ownPublic = createPublicKey(privateKey)
const rawPublic = (key: ReturnType<typeof createPublicKey>) =>
  Buffer.from(key.export({ format: 'der', type: 'spki' }) as Buffer).subarray(-32).toString('hex')
const publicFromHex = (hex: string) => {
  if (!/^[0-9a-f]{64}$/.test(hex)) throw new Error('clé publique : 64 caractères hexadécimaux attendus')
  const spki = Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), Buffer.from(hex, 'hex')])
  return createPublicKey({ key: spki, format: 'der', type: 'spki' })
}

const version = /^\s*version\s*=\s*"([^"]+)"/m.exec(readFileSync(join(root, 'Cargo.toml'), 'utf8'))?.[1]
if (!version || !STABLE.test(version)) throw new Error(`version stable x.y.z attendue dans Cargo.toml, pas ${version}`)
const tag = `v${version}`
const tagged = run(['git', 'rev-parse', '--verify', '--quiet', `${tag}^{commit}`]).trim()
const build = `${version}+${tagged.slice(0, 7)}`
const minCodescape = option('--min-codescape') ?? '0.1.0'
if (!STABLE.test(minCodescape)) throw new Error('--min-codescape attend x.y.z')

type Entry = {
  version: string
  build: string
  target: string
  rpcProtocol: number
  minCodescape: string
  size: number
  sha256: string
  url: string
}

const out = resolve(option('--out') ?? join(root, 'dist', 'release', tag))
mkdirSync(out, { recursive: true })
const entries: Entry[] = []
for (const archive of archives.map(path => resolve(path))) {
  const size = statSync(archive).size
  if (size <= 0 || size > ARCHIVE_LIMIT) throw new Error(`${archive} : taille invalide`)
  // Relative names: a GNU tar reads a drive letter as a remote host.
  const manifest = JSON.parse(run(['tar', '-xzOf', basename(archive), 'harness.json'], dirname(archive)))
  if (manifest.id !== 'codeharness' || manifest.format !== 1 || manifest.rpcProtocol !== 1) {
    throw new Error(`${archive} : paquet codeharness inattendu`)
  }
  if (manifest.version !== build) {
    throw new Error(`${archive} annonce ${manifest.version}, le tag ${tag} est ${build} : reconstruire depuis le tag`)
  }
  if (entries.some(entry => entry.target === manifest.target)) throw new Error(`deux archives pour ${manifest.target}`)
  const name = `codeharness-${manifest.target}.tar.gz`
  copyFileSync(archive, join(out, name))
  entries.push({
    version,
    build,
    target: manifest.target,
    rpcProtocol: 1,
    minCodescape,
    size,
    sha256: createHash('sha256').update(readFileSync(archive)).digest('hex'),
    url: `https://github.com/${REPOSITORY}/releases/download/${tag}/${name}`,
  })
}

let previous: Entry[] = []
if (!flag('--no-previous')) {
  const text = option('--previous')
    ? readFileSync(option('--previous')!, 'utf8')
    : await (async () => {
        // During a rotation `codeharness-catalog.json` stays the former key's, without the newer
        // entries: the `-next` catalog is the predecessor whenever the latest release has one.
        for (const url of LATEST) {
          const response = await fetch(url)
          if (response.ok) return response.text()
          if (response.status !== 404) throw new Error(`catalogue publié illisible : HTTP ${response.status} (${url})`)
        }
        throw new Error('aucun catalogue publié dans la dernière release')
      })()
  const envelope = JSON.parse(text) as { catalog: string; signature: string }
  const key = option('--previous-public-key') ? publicFromHex(option('--previous-public-key')!) : ownPublic
  if (!verify(null, Buffer.from(envelope.catalog), key, Buffer.from(envelope.signature, 'hex'))) {
    throw new Error('la signature du catalogue précédent est invalide pour cette clé (--previous-public-key ?)')
  }
  const old = JSON.parse(envelope.catalog) as { schema: number; releases: Entry[] }
  if (old.schema !== 1) throw new Error('catalogue précédent : format inconnu')
  if (old.releases.some(entry => entry.version === version && entries.some(own => own.target === entry.target))) {
    throw new Error(`${version} est déjà publiée pour une de ces cibles : une version publiée ne change plus`)
  }
  previous = old.releases.slice(0, KEPT)
}

const catalogName = option('--catalog-name') ?? 'codeharness-catalog.json'
if (!/^codeharness-catalog[a-z0-9-]*\.json$/.test(catalogName)) throw new Error(`nom de catalogue refusé : ${catalogName}`)
const catalog = JSON.stringify({ schema: 1, releases: [...entries, ...previous] })
if (Buffer.byteLength(catalog) > CATALOG_LIMIT) throw new Error('catalogue trop grand')
const signature = sign(null, Buffer.from(catalog), privateKey)
if (!verify(null, Buffer.from(catalog), ownPublic, signature)) throw new Error('signature non vérifiable')
writeFileSync(join(out, catalogName), `${JSON.stringify({ catalog, signature: signature.toString('hex') })}\n`)

const extra: string[] = []
if (option('--carry')) {
  if (catalogName === 'codeharness-catalog.json') throw new Error('--carry demande un autre --catalog-name')
  const carried = readFileSync(option('--carry')!, 'utf8')
  const envelope = JSON.parse(carried) as { catalog: string; signature: string }
  const key = publicFromHex(option('--carry-public-key') ?? '')
  if (!verify(null, Buffer.from(envelope.catalog), key, Buffer.from(envelope.signature, 'hex'))) {
    throw new Error('--carry : signature invalide pour --carry-public-key')
  }
  // The bytes as published: an app that trusts only the former key reads the same feed.
  writeFileSync(join(out, 'codeharness-catalog.json'), carried)
  extra.push('codeharness-catalog.json')
}

const assets = [...entries.map(entry => basename(entry.url)), catalogName, ...extra]
console.error(`[release] ${tag} (${build}), clé publique ${rawPublic(ownPublic)}`)
for (const entry of entries) console.error(`[release] ${entry.target} : ${entry.size} octets, sha256 ${entry.sha256}`)
console.error(`[release] ${previous.length} entrée(s) précédente(s) gardée(s) ; fichiers dans ${out}`)
console.log([
  `gh release create ${tag} --repo ${REPOSITORY} --draft --title "Codeharness ${tag}" --notes-file <notes> ${assets.map(a => `"${join(out, a)}"`).join(' ')}`,
  `gh release download ${tag} --repo ${REPOSITORY} --dir <vérif> && comparer les sha256`,
  `gh release edit ${tag} --repo ${REPOSITORY} --draft=false --latest`,
].join('\n'))
if (!existsSync(join(out, catalogName))) process.exit(1)
