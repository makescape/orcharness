#!/usr/bin/env bun
// Publishes termorcharness packages to `makescape/termorcharness-releases`, in two channels that
// inser reads from `main` of that repository: `termorcharness-catalog-latest.json` (latest) and
// `termorcharness-catalog.json` (stable).
//
//   bun scripts-release.ts publish [vX.Y.Z] [--add <archive>]... [--dry-run]
//   bun scripts-release.ts promote vX.Y.Z [--dry-run]
//
// `publish` (by default the most recent `vX.Y.Z` tag) builds the host target's package from a clean
// worktree of the tag, runs the package smoke test on it, adds archives built elsewhere (`--add`,
// their `harness.json` must carry the tag's build id), uploads them as `termorcharness-<target>.tar.gz`
// assets of the GitHub release `vX.Y.Z` (created, or completed), then adds their entries to the
// latest catalog. `promote` copies one version's entries from the latest catalog to the stable one,
// without rebuilding. Before promoting, run one real turn per engine through the package itself.
//
// A catalog is `{"catalog": "<JSON string>", "signature": "<hex Ed25519 of that string's bytes>"}`;
// the string is `{"schema": 1, "releases": [{version, build, target, rpcProtocol, size, sha256, url,
// notes?, publishedAt?}]}` (inser: `crates/inser-core/src/harness/package.rs`). Each catalog keeps
// the 8 most recent versions at most and stays under 64 KiB; the existing one's signature is
// checked before it is rewritten, and the new one's before it is sent.
//
// Key: `TERMORCHARNESS_RELEASE_KEY`, else `~/.config/codeharness/release-signing-key.pem` (Ed25519,
// PKCS8 PEM). It lives on the owner's Mac only: publish from there. `--dry-run` builds, checks and
// signs, writes the files under `dist/release/<tag>/`, and changes nothing on GitHub.
// `TERMORCHARNESS_RELEASES_GIT` replaces the releases repository's git address (tests only).
import { createHash, createPrivateKey, createPublicKey, sign, verify, type KeyObject } from 'node:crypto'
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'

export const REPOSITORY = 'makescape/termorcharness-releases'
/** Where inser accepts an archive from: this repository's releases, nothing else. */
export const RELEASES = `https://github.com/${REPOSITORY}/releases/download/`
export const CHANNELS = {
  stable: 'termorcharness-catalog.json',
  latest: 'termorcharness-catalog-latest.json',
} as const
export type Channel = keyof typeof CHANNELS
export const SCHEMA = 1
/** inser's limits: a catalog file, an archive. */
export const CATALOG_LIMIT = 64 * 1024
export const ARCHIVE_LIMIT = 512 * 1024 * 1024
export const KEPT_VERSIONS = 8
export const NOTES_KEPT = 20
export const NOTE_BYTES = 200
/** The RPC protocols inser speaks. */
const RPC_PROTOCOLS = [1, 2]
const STABLE = /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/
const DEFAULT_KEY = join(homedir(), '.config', 'codeharness', 'release-signing-key.pem')

export type Entry = {
  version: string
  build: string
  target: string
  rpcProtocol: number
  size: number
  sha256: string
  url: string
  /** Commit subjects since the previous tag, newest first. */
  notes?: string[]
  /** RFC 3339. */
  publishedAt?: string
}

export function numeric(version: string): [number, number, number] | null {
  const match = STABLE.exec(version)
  return match ? [Number(match[1]), Number(match[2]), Number(match[3])] : null
}

/** Newest first when used as a sort comparator on (b, a). */
export function compare(a: string, b: string): number {
  const [x, y] = [numeric(a), numeric(b)]
  if (!x || !y) throw new Error(`version x.y.z attendue : ${a}, ${b}`)
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2]
}

/** The longest prefix of `text` within `bytes` UTF-8 bytes, never splitting a character. */
export function cutUtf8(text: string, bytes: number): string {
  let used = 0
  let out = ''
  for (const char of text) {
    const size = Buffer.byteLength(char)
    if (used + size > bytes) break
    used += size
    out += char
  }
  return out
}

/** Release notes from commit subjects, newest first: 20 at most, each 200 bytes at most. */
export function notesOf(subjects: string[]): string[] {
  return subjects
    .map(subject => subject.trim())
    .filter(subject => subject !== '')
    .slice(0, NOTES_KEPT)
    .map(subject => cutUtf8(subject, NOTE_BYTES))
}

export function rawPublicHex(key: KeyObject): string {
  return Buffer.from(key.export({ format: 'der', type: 'spki' }) as Buffer)
    .subarray(-32)
    .toString('hex')
}

/** What inser keeps of an entry: one it would drop silently is refused here. */
export function checkEntry(entry: Entry): void {
  const say = (why: string) => new Error(`entrée ${entry.version} ${entry.target} : ${why}`)
  if (!numeric(entry.version)) throw say('version x.y.z attendue')
  const [number, revision] = entry.build.split('+')
  if (number !== entry.version || !/^[0-9a-f]{7}$/.test(revision ?? '')) {
    throw say(`build ${entry.build} : <version>+<7 caractères hexadécimaux> attendu`)
  }
  if (!entry.target) throw say('cible vide')
  if (!RPC_PROTOCOLS.includes(entry.rpcProtocol)) throw say(`protocole RPC ${entry.rpcProtocol} inconnu d'inser`)
  if (!(entry.size > 0 && entry.size <= ARCHIVE_LIMIT)) throw say(`taille ${entry.size} hors limites`)
  if (!/^[0-9a-f]{64}$/.test(entry.sha256)) throw say('sha256 invalide')
  if (entry.url !== `${RELEASES}v${entry.version}/termorcharness-${entry.target}.tar.gz`) throw say(`adresse inattendue ${entry.url}`)
  if (entry.notes !== undefined) {
    if (!Array.isArray(entry.notes) || entry.notes.length > NOTES_KEPT) throw say('notes : 20 chaînes au plus')
    for (const note of entry.notes) {
      if (typeof note !== 'string' || Buffer.byteLength(note) > NOTE_BYTES) throw say('note de plus de 200 octets')
    }
  }
  if (entry.publishedAt !== undefined && Number.isNaN(Date.parse(entry.publishedAt))) throw say('publishedAt illisible')
}

/** A signed catalog file's entries, once its signature by `key` is checked. */
export function readCatalog(text: string, key: KeyObject, name: string): Entry[] {
  if (Buffer.byteLength(text) > CATALOG_LIMIT) throw new Error(`${name} : plus de ${CATALOG_LIMIT} octets`)
  let envelope: { catalog?: unknown; signature?: unknown }
  try {
    envelope = JSON.parse(text)
  } catch (error) {
    throw new Error(`${name} illisible : ${(error as Error).message}`)
  }
  if (typeof envelope.catalog !== 'string' || typeof envelope.signature !== 'string' || !/^[0-9a-f]{128}$/.test(envelope.signature)) {
    throw new Error(`${name} : enveloppe {catalog, signature} attendue`)
  }
  if (!verify(null, Buffer.from(envelope.catalog), key, Buffer.from(envelope.signature, 'hex'))) {
    throw new Error(`${name} : signature invalide pour la clé ${rawPublicHex(key)} ; rien n'est réécrit`)
  }
  const catalog = JSON.parse(envelope.catalog) as { schema?: unknown; releases?: unknown }
  if (catalog.schema !== SCHEMA || !Array.isArray(catalog.releases)) throw new Error(`${name} : format de catalogue inconnu`)
  return catalog.releases as Entry[]
}

/** Refuses an entry whose version is not above the channel's most recent one for its target. */
export function refuseNotNewer(channel: Entry[], entries: Entry[], name: string): void {
  for (const entry of entries) {
    const newest = channel
      .filter(existing => existing.target === entry.target)
      .map(existing => existing.version)
      .sort((a, b) => compare(b, a))[0]
    if (newest && compare(entry.version, newest) <= 0) {
      throw new Error(`${name} a déjà ${newest} pour ${entry.target} : ${entry.version} n'est pas plus récente`)
    }
  }
}

function sorted(entries: Entry[]): Entry[] {
  return [...entries].sort((a, b) => compare(b.version, a.version) || a.target.localeCompare(b.target))
}

/** The signed file for `releases`: its signature is checked before it is returned. */
export function signCatalog(releases: Entry[], privateKey: KeyObject): string {
  const catalog = JSON.stringify({ schema: SCHEMA, releases })
  const signature = sign(null, Buffer.from(catalog), privateKey)
  if (!verify(null, Buffer.from(catalog), createPublicKey(privateKey), signature)) throw new Error('signature non vérifiable')
  return `${JSON.stringify({ catalog, signature: signature.toString('hex') })}\n`
}

/**
 * `added` before the channel's entries, the 8 most recent versions kept, then the oldest versions
 * dropped while the signed file is over 64 KiB (never `added`'s).
 */
export function merge(channel: Entry[], added: Entry[], privateKey: KeyObject): { releases: Entry[]; file: string; dropped: string[] } {
  const all = sorted([...added, ...channel])
  const versions = [...new Set(all.map(entry => entry.version))]
  const kept = versions.slice(0, KEPT_VERSIONS)
  const dropped = versions.slice(KEPT_VERSIONS)
  const protectedVersions = new Set(added.map(entry => entry.version))
  for (;;) {
    const releases = all.filter(entry => kept.includes(entry.version))
    const file = signCatalog(releases, privateKey)
    if (Buffer.byteLength(file) <= CATALOG_LIMIT) return { releases, file, dropped }
    const oldest = kept[kept.length - 1]
    if (kept.length <= 1 || oldest === undefined || protectedVersions.has(oldest)) {
      throw new Error(`catalogue de plus de ${CATALOG_LIMIT} octets même réduit à ${kept.join(', ')}`)
    }
    kept.pop()
    dropped.unshift(oldest)
  }
}

// ---------------------------------------------------------------------------------------------

const root = import.meta.dir
const bun = process.execPath

type Spawn = { cwd?: string; env?: Record<string, string>; stdout?: 'pipe' | 'inherit'; stderr?: 'pipe' | 'inherit' }

/** The commit a remote tag names, from `git ls-remote` output: an annotated tag's peeled
 * `refs/tags/<tag>^{}` line, else a lightweight tag's own line. */
export function remoteTagCommit(lsRemote: string, tag: string): string | undefined {
  const refs = lsRemote.split('\n').map(line => line.split('\t'))
  return (refs.find(([, ref]) => ref === `refs/tags/${tag}^{}`) ?? refs.find(([, ref]) => ref === `refs/tags/${tag}`))?.[0]
}

function run(cmd: string[], options: Spawn = {}): string {
  const result = Bun.spawnSync(cmd, {
    cwd: options.cwd ?? root,
    env: { ...process.env, ...options.env },
    stdout: options.stdout ?? 'pipe',
    stderr: options.stderr ?? 'pipe',
  })
  if (result.exitCode !== 0) {
    const said = options.stderr === 'inherit' ? '' : ` : ${result.stderr?.toString().trim()}`
    throw new Error(`${cmd.join(' ')} a échoué (code ${result.exitCode})${said}`)
  }
  return result.stdout ? result.stdout.toString() : ''
}

function succeeds(cmd: string[], cwd = root): boolean {
  return Bun.spawnSync(cmd, { cwd, stdout: 'ignore', stderr: 'ignore' }).exitCode === 0
}

function say(line: string) {
  console.error(`[release] ${line}`)
}

function loadKey(): { privateKey: KeyObject; publicHex: string } {
  const path = process.env.TERMORCHARNESS_RELEASE_KEY || DEFAULT_KEY
  if (!existsSync(path)) {
    throw new Error(`clé de release introuvable (${path}) : publier depuis la machine qui la détient, ou TERMORCHARNESS_RELEASE_KEY`)
  }
  const privateKey = createPrivateKey(readFileSync(path))
  if (privateKey.asymmetricKeyType !== 'ed25519') throw new Error('la clé de release doit être Ed25519')
  return { privateKey, publicHex: rawPublicHex(createPublicKey(privateKey)) }
}

function sha256(path: string): string {
  return createHash('sha256').update(readFileSync(path)).digest('hex')
}

type Package = { archive: string; target: string; build: string; rpcProtocol: number; size: number; sha256: string }

/** A package archive built from the tag's commit: its manifest says so. */
function readPackage(archive: string, build: string): Package {
  const size = statSync(archive).size
  if (size <= 0 || size > ARCHIVE_LIMIT) throw new Error(`${archive} : taille invalide`)
  // Relative names: a GNU tar reads a drive letter as a remote host.
  const manifest = JSON.parse(run(['tar', '-xzOf', basename(archive), 'harness.json'], { cwd: dirname(archive) })) as {
    id?: string
    format?: number
    version?: string
    target?: string
    rpcProtocol?: number
  }
  if (manifest.id !== 'termorcharness' || manifest.format !== 1 || typeof manifest.target !== 'string') {
    throw new Error(`${archive} : paquet termorcharness inattendu`)
  }
  if (manifest.version !== build) {
    throw new Error(`${archive} annonce ${manifest.version}, le tag est ${build} : reconstruire depuis un arbre propre du tag`)
  }
  return { archive, target: manifest.target, build, rpcProtocol: manifest.rpcProtocol ?? 0, size, sha256: sha256(archive) }
}

/** A shallow clone of the releases repository, where the catalogs are read and committed. */
function cloneReleases(work: string): string {
  const dir = join(work, 'releases')
  const address = process.env.TERMORCHARNESS_RELEASES_GIT || `https://github.com/${REPOSITORY}.git`
  run(['git', 'clone', '--quiet', '--depth', '1', '--branch', 'main', address, dir])
  return dir
}

function readChannel(clone: string, channel: Channel, key: KeyObject): Entry[] {
  const path = join(clone, CHANNELS[channel])
  if (!existsSync(path)) return []
  return readCatalog(readFileSync(path, 'utf8'), key, CHANNELS[channel])
}

function commitChannel(clone: string, channel: Channel, file: string, message: string) {
  writeFileSync(join(clone, CHANNELS[channel]), file)
  run(['git', 'add', CHANNELS[channel]], { cwd: clone })
  run(['git', 'commit', '--quiet', '-m', message], { cwd: clone })
  // A fast-forward only: a catalog changed meanwhile fails the push, and a new run rereads it.
  run(['git', 'push', '--quiet', 'origin', 'HEAD:main'], { cwd: clone })
}

function tagCommit(tag: string): string {
  if (!/^v/.test(tag) || !numeric(tag.slice(1))) throw new Error(`tag vX.Y.Z attendu, pas ${tag}`)
  if (!succeeds(['git', 'rev-parse', '--verify', '--quiet', `${tag}^{commit}`])) {
    throw new Error(`tag ${tag} introuvable ici (git fetch --tags ?)`)
  }
  return run(['git', 'rev-parse', `${tag}^{commit}`]).trim()
}

function stableTags(): string[] {
  return run(['git', 'tag', '--list', 'v*'])
    .split('\n')
    .map(tag => tag.trim())
    .filter(tag => numeric(tag.slice(1)))
    .sort((a, b) => compare(b.slice(1), a.slice(1)))
}

/** Commit subjects since the previous stable tag, newest first. */
function releaseNotes(tag: string): string[] {
  const previous = stableTags().find(other => compare(other.slice(1), tag.slice(1)) < 0)
  const range = previous ? [`${previous}..${tag}`] : [tag]
  return notesOf(run(['git', 'log', '--format=%s', `-n${NOTES_KEPT}`, ...range]).split('\n'))
}

function hostTarget(): string {
  const target = /^host: (.+)$/m.exec(run(['rustc', '-vV']))?.[1]
  if (!target) throw new Error('cible de rustc introuvable')
  return target
}

/** The host target's package, built and smoke-tested from a clean worktree of `commit`. */
function buildHost(commit: string, build: string, work: string, out: string): Package {
  const tree = join(work, 'tree')
  run(['git', 'worktree', 'add', '--quiet', '--detach', tree, commit])
  try {
    const shown = { cwd: tree, stdout: 'inherit', stderr: 'inherit' } as const
    run([bun, 'install', '--frozen-lockfile'], { ...shown, cwd: join(tree, 'claude-sdk') })
    run([bun, 'run', 'build'], { ...shown, cwd: join(tree, 'claude-sdk') })
    const archive = run([bun, 'scripts-package.ts', '--archive', '--out', join(out, 'packages')], { cwd: tree, stderr: 'inherit' })
      .trim()
      .split('\n')
      .pop()
    if (!archive || !existsSync(archive)) throw new Error('scripts-package.ts n’a pas donné d’archive')
    if (basename(archive).includes('.dirty')) throw new Error(`${archive} : build .dirty refusée`)
    const built = readPackage(archive, build)
    say(`test de fumée du paquet ${basename(archive)}`)
    // On Linux a test binary confines through the launcher beside `target/debug/deps`, which a
    // fresh worktree has not built yet.
    if (built.target.includes('linux')) {
      run(['cargo', 'build', '-p', 'termorcharness-sandbox', '--bin', 'termorcharness-sandbox-launch'], shown)
    }
    run(['cargo', 'test', '-p', 'termorcharness-host', '--test', 'package_smoke'], {
      ...shown,
      env: { TERMORCHARNESS_PACKAGE: archive, TERMORCHARNESS_CONTRACT_REQUIRED: '1' },
    })
    return built
  } finally {
    // Its `target/` goes with it; a failure here must not hide the build's own error.
    if (!succeeds(['git', 'worktree', 'remove', '--force', tree])) say(`worktree ${tree} non retiré : git worktree prune`)
  }
}

function gh(args: string[], options: Spawn = {}): string {
  return run(['gh', ...args, '--repo', REPOSITORY], options)
}

/** Creates or completes the GitHub release, checks every asset it now serves, publishes it. */
function uploadRelease(tag: string, assets: string[], notes: string[], work: string) {
  const notesFile = join(work, 'notes.md')
  writeFileSync(notesFile, notes.length ? `${notes.map(note => `- ${note}`).join('\n')}\n` : `termorcharness ${tag}\n`)
  if (!succeeds(['gh', 'release', 'view', tag, '--repo', REPOSITORY])) {
    gh(['release', 'create', tag, '--draft', '--target', 'main', '--title', `termorcharness ${tag}`, '--notes-file', notesFile])
  }
  // An asset of this tag that no catalog lists yet (an interrupted run) is replaced.
  gh(['release', 'upload', tag, ...assets, '--clobber'], { stderr: 'inherit' })
  const check = join(work, 'check')
  mkdirSync(check)
  for (const asset of assets) {
    gh(['release', 'download', tag, '--pattern', basename(asset), '--dir', check])
    if (sha256(join(check, basename(asset))) !== sha256(asset)) throw new Error(`${basename(asset)} : l'asset envoyé diffère`)
  }
  gh(['release', 'edit', tag, '--draft=false'])
}

/** The public address answers, as inser will download it. */
async function reachable(url: string) {
  const response = await fetch(url, { headers: { Range: 'bytes=0-0' }, redirect: 'follow' })
  await response.body?.cancel()
  if (!response.ok) throw new Error(`${url} : HTTP ${response.status}`)
}

async function publish(args: string[], dryRun: boolean) {
  const adds: string[] = []
  const positional: string[] = []
  for (let at = 0; at < args.length; at++) {
    if (args[at] === '--add') {
      const value = args[++at]
      if (!value) throw new Error('--add attend une archive')
      adds.push(resolve(value))
    } else if (args[at]?.startsWith('--')) {
      throw new Error(`option inconnue ${args[at]}`)
    } else positional.push(args[at]!)
  }
  if (positional.length > 1) throw new Error('un seul tag attendu')
  const tag = positional[0] ?? stableTags()[0]
  if (!tag) throw new Error('aucun tag vX.Y.Z')
  const commit = tagCommit(tag)
  const version = tag.slice(1)
  const build = `${version}+${commit.slice(0, 7)}`
  const { privateKey, publicHex } = loadKey()
  say(`${tag} (${build}), clé publique ${publicHex}${dryRun ? ', à blanc' : ''}`)
  if (!dryRun) {
    // `<tag>^{}` too: `git ls-remote origin <tag>` alone does not list an annotated tag's peeled line.
    const remote = remoteTagCommit(run(['git', 'ls-remote', '--tags', 'origin', tag, `${tag}^{}`]), tag)
    if (remote !== commit) throw new Error(`le tag ${tag} n'est pas poussé sur origin à ${commit.slice(0, 7)}`)
  }

  const added = adds.map(archive => readPackage(archive, build))
  const host = hostTarget()
  const targets = [host, ...added.map(pkg => pkg.target)]
  if (new Set(targets).size !== targets.length) throw new Error(`deux archives pour une même cible : ${targets.join(', ')}`)

  const out = join(root, 'dist', 'release', tag)
  const work = mkdtempSync(join(tmpdir(), `termorcharness-release-${tag}-`))
  try {
    const clone = cloneReleases(work)
    const latest = readChannel(clone, 'latest', createPublicKey(privateKey))
    const planned = (target: string) => ({ version, target }) as Entry
    // Before any build: a version the channel already has, or an older one, stops here.
    refuseNotNewer(latest, targets.map(planned), CHANNELS.latest)
    mkdirSync(out, { recursive: true })

    const packages = [buildHost(commit, build, work, out), ...added]
    const notes = releaseNotes(tag)
    const publishedAt = new Date().toISOString().replace(/\.\d{3}Z$/, 'Z')
    const assets: string[] = []
    const entries: Entry[] = packages.map(pkg => {
      const name = `termorcharness-${pkg.target}.tar.gz`
      const asset = join(out, name)
      copyFileSync(pkg.archive, asset)
      if (sha256(asset) !== pkg.sha256) throw new Error(`${name} : copie altérée`)
      assets.push(asset)
      const entry: Entry = {
        version,
        build,
        target: pkg.target,
        rpcProtocol: pkg.rpcProtocol,
        size: pkg.size,
        sha256: pkg.sha256,
        url: `${RELEASES}${tag}/${name}`,
        notes,
        publishedAt,
      }
      checkEntry(entry)
      return entry
    })
    const { file, dropped } = merge(latest, entries, privateKey)
    readCatalog(file, createPublicKey(privateKey), CHANNELS.latest)
    writeFileSync(join(out, CHANNELS.latest), file)
    for (const entry of entries) say(`${entry.target} : ${entry.size} octets, sha256 ${entry.sha256}`)
    say(`${CHANNELS.latest} : ${Buffer.byteLength(file)} octets${dropped.length ? `, retirées : ${dropped.join(', ')}` : ''}`)
    say(`${notes.length} note(s) ; fichiers dans ${out}`)
    if (dryRun) {
      say(`à blanc : release ${tag} de ${REPOSITORY} (${assets.map(a => basename(a)).join(', ')}) et ${CHANNELS.latest} sur main non envoyés`)
      return
    }
    uploadRelease(tag, assets, notes, work)
    for (const entry of entries) await reachable(entry.url)
    commitChannel(clone, 'latest', file, `Publish termorcharness ${tag} to the latest channel`)
    say(`${tag} publiée dans le canal dernière ; la promouvoir après un vrai tour par moteur : bun scripts-release.ts promote ${tag}`)
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

async function promote(args: string[], dryRun: boolean) {
  const unknown = args.find(arg => arg.startsWith('--'))
  if (unknown) throw new Error(`option inconnue ${unknown}`)
  if (args.length !== 1) throw new Error('promote vX.Y.Z')
  const tag = args[0]!
  if (!/^v/.test(tag) || !numeric(tag.slice(1))) throw new Error(`tag vX.Y.Z attendu, pas ${tag}`)
  const version = tag.slice(1)
  const { privateKey, publicHex } = loadKey()
  say(`promotion de ${tag}, clé publique ${publicHex}${dryRun ? ', à blanc' : ''}`)
  say('règle : un vrai tour par moteur à travers ce paquet avant de le promouvoir')
  const work = mkdtempSync(join(tmpdir(), `termorcharness-promote-${tag}-`))
  try {
    const clone = cloneReleases(work)
    const key = createPublicKey(privateKey)
    const latest = readChannel(clone, 'latest', key)
    const stable = readChannel(clone, 'stable', key)
    const candidates = latest.filter(entry => entry.version === version)
    if (candidates.length === 0) throw new Error(`${tag} absente de ${CHANNELS.latest} : la publier d'abord`)
    candidates.forEach(checkEntry)
    // Already there, the same bytes: nothing to do for that target.
    const missing = candidates.filter(entry => {
      const same = stable.find(other => other.version === entry.version && other.target === entry.target)
      if (same && (same.build !== entry.build || same.sha256 !== entry.sha256)) {
        throw new Error(`${CHANNELS.stable} a une autre ${version} pour ${entry.target}`)
      }
      return !same
    })
    if (missing.length === 0) {
      say(`${tag} est déjà dans ${CHANNELS.stable}`)
      return
    }
    refuseNotNewer(stable, missing, CHANNELS.stable)
    const { file, dropped } = merge(stable, missing, privateKey)
    readCatalog(file, key, CHANNELS.stable)
    const out = join(root, 'dist', 'release', tag)
    mkdirSync(out, { recursive: true })
    writeFileSync(join(out, CHANNELS.stable), file)
    say(`${missing.map(entry => entry.target).join(', ')} → ${CHANNELS.stable} : ${Buffer.byteLength(file)} octets${dropped.length ? `, retirées : ${dropped.join(', ')}` : ''}`)
    if (dryRun) {
      say(`à blanc : ${join(out, CHANNELS.stable)} écrit, rien d'envoyé`)
      return
    }
    commitChannel(clone, 'stable', file, `Promote termorcharness ${tag} to the stable channel`)
    say(`${tag} promue dans le canal stable`)
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

async function main(argv: string[]) {
  const dryRun = argv.includes('--dry-run')
  const [command, ...rest] = argv.filter(arg => arg !== '--dry-run')
  if (command === 'publish') return publish(rest, dryRun)
  if (command === 'promote') return promote(rest, dryRun)
  throw new Error('usage : bun scripts-release.ts publish [vX.Y.Z] [--add <archive>]... [--dry-run] | promote vX.Y.Z [--dry-run]')
}

if (import.meta.main) {
  try {
    await main(process.argv.slice(2))
  } catch (error) {
    say((error as Error).message)
    process.exit(1)
  }
}
