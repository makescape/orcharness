#!/usr/bin/env bun
// Publishes a version's harness packages as assets of its GitHub release on `makescape/orcharness`,
// where orcli downloads them (`orcli harness update`).
//
//   bun scripts-release.ts publish [vX.Y.Z] [--add <archive>]... [--dry-run]
//   bun scripts-release.ts prepare vX.Y.Z --out <new-directory> <archive>...
//
// `publish` (by default the most recent `vX.Y.Z` tag) builds the host target's package from a clean
// worktree of the tag, runs the package smoke test on it, adds archives built on other machines
// (`--add`, their `harness.json` must carry the tag's build id), then uploads per target:
//
//   orcharness-kernel-<target>.tar.gz   the package (scripts-package.ts)
//   orcharness-kernel-<target>.json     its harness.json, so a client reads the RPC protocol first
//   orcharness-server-<target>.tar.gz   on Linux, the package of a machine reached over SSH (`--server`)
//   orcharness-server-<target>.json     its harness.json
//   SHA256SUMS                        every asset above, merged with what the release already has
//
// `prepare` checks and stages already built native archives without a build or a network call.
// Run `publish` once per machine that builds a target: a second run on the same tag completes the
// release, it never removes another target. `--dry-run` builds and checks, writes the assets under
// `dist/release/<tag>/`, and changes nothing on GitHub.
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'
import { bump, checkWorkspace, workspaceVersion } from './scripts/dev-version'
import { METADATA } from './kernel/claude-sdk/scripts/bridge-metadata'

export const REPOSITORY = 'makescape/orcharness'
export const RELEASES = `https://github.com/${REPOSITORY}/releases/download/`
/** The archive and manifest names of a target, as orcli looks them up. */
export const assetNames = (target: string) => ({
  archive: `orcharness-kernel-${target}.tar.gz`,
  manifest: `orcharness-kernel-${target}.json`,
})
/** The same for the package a client installs on a machine it reaches over SSH. */
export const serverAssetNames = (target: string) => ({
  archive: `orcharness-server-${target}.tar.gz`,
  manifest: `orcharness-server-${target}.json`,
})
/** The target the release ships a server for. */
export const SERVER_TARGET = 'x86_64-unknown-linux-gnu'
export const SUMS = 'SHA256SUMS'
export const ARCHIVE_LIMIT = 512 * 1024 * 1024
export const NOTES_KEPT = 20
export const NOTE_BYTES = 200
const STABLE = /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$/

export function numeric(version: string): [number, number, number] | null {
  const match = STABLE.exec(version)
  return match ? [Number(match[1]), Number(match[2]), Number(match[3])] : null
}

/** Newest first when used as a sort comparator on (b, a). */
export function compare(a: string, b: string): number {
  const [x, y] = [numeric(a), numeric(b)]
  if (!x || !y) throw new Error(`x.y.z version expected: ${a}, ${b}`)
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

/**
 * `SHA256SUMS` of a release after this run: the lines it already has (other targets, built on
 * another machine), with the files of this run replacing their own name. Sorted by name.
 */
export function mergeSums(existing: string, files: Record<string, string>): string {
  const lines = new Map<string, string>()
  for (const line of existing.split('\n')) {
    const match = /^([0-9a-f]{64}) [ *](.+)$/.exec(line.trim())
    if (match) lines.set(match[2]!, match[1]!)
  }
  for (const [name, digest] of Object.entries(files)) {
    if (!/^[0-9a-f]{64}$/.test(digest)) throw new Error(`${name}: not a SHA-256: ${digest}`)
    lines.set(name, digest)
  }
  return [...lines]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([name, digest]) => `${digest}  ${name}\n`)
    .join('')
}

const root = import.meta.dir
const bun = process.execPath

type Spawn = { cwd?: string; env?: Record<string, string>; stdout?: 'pipe' | 'inherit'; stderr?: 'pipe' | 'inherit' }

/** The commit a remote tag names, from `git ls-remote` output: an annotated tag's peeled
 * line (`<tag>^{}`) when there is one, else the tag's own line. */
export function remoteTagCommit(lsRemote: string, tag: string): string | undefined {
  const refs = lsRemote.split('\n').map(line => line.split('\t'))
  return (refs.find(([, ref]) => ref === `refs/tags/${tag}^{}`) ?? refs.find(([, ref]) => ref === `refs/tags/${tag}`))?.[0]
}

function capture(cmd: string[], options: Spawn = {}): Buffer {
  const result = Bun.spawnSync(cmd, {
    cwd: options.cwd ?? root,
    env: { ...process.env, ...options.env },
    stdout: options.stdout ?? 'pipe',
    stderr: options.stderr ?? 'pipe',
  })
  if (result.exitCode !== 0) {
    const said = options.stderr === 'inherit' ? '' : `: ${result.stderr?.toString().trim()}`
    throw new Error(`${cmd.join(' ')} failed (code ${result.exitCode})${said}`)
  }
  return result.stdout ?? Buffer.alloc(0)
}

function run(cmd: string[], options: Spawn = {}): string {
  return capture(cmd, options).toString()
}

function succeeds(cmd: string[], cwd = root): boolean {
  return Bun.spawnSync(cmd, { cwd, stdout: 'ignore', stderr: 'ignore' }).exitCode === 0
}

export function say(line: string) {
  console.error(`[release] ${line}`)
}

function sha256(path: string): string {
  return new Bun.CryptoHasher('sha256').update(readFileSync(path)).digest('hex')
}

type Package = { archive: string; manifest: string; server: boolean; target: string; size: number; digest: string }
const packageNames = (pkg: Pick<Package, 'server' | 'target'>) => (pkg.server ? serverAssetNames : assetNames)(pkg.target)

/** Refuses two packages that would take one asset name. */
function refuseDuplicates(packages: Pick<Package, 'server' | 'target'>[]) {
  const names = packages.map(pkg => packageNames(pkg).archive)
  if (new Set(names).size !== names.length) throw new Error(`two archives for one target: ${names.join(', ')}`)
}

/** Verify the embedded manifest and its payload before computing release checksums. */
export function readPackage(archive: string, build: string, protocol: number): Package {
  const stat = statSync(archive)
  if (!stat.isFile() || stat.size <= 0 || stat.size > ARCHIVE_LIMIT) throw new Error(`${archive}: invalid archive`)
  const digest = sha256(archive)
  // Relative names: a GNU tar reads a drive letter as a remote host.
  const tar = (flags: string, ...paths: string[]) => capture(['tar', flags, basename(archive), ...paths], { cwd: dirname(archive) })
  const manifest = tar('-xzOf', 'harness.json').toString('utf8')
  const read = JSON.parse(manifest) as {
    id?: string; format?: number; version?: string; target?: string; rpcProtocol?: number
    launch?: { protocol?: number; program?: string; args?: string[] }
    files?: Record<string, { sha256: string; executable: boolean }>
  } | null
  const server = read?.id === 'orcharness-server'
  if (!read || (read.id !== 'orcharness' && !server) || read.format !== 1 || typeof read.target !== 'string' || !/^\w+(?:-\w+)+$/.test(read.target)) {
    throw new Error(`${archive}: invalid Orcharness manifest`)
  }
  if (read.version !== build) {
    throw new Error(`${archive} announces ${read.version}, the tag is ${build}: build it again from a clean tree of the tag`)
  }
  if (read.rpcProtocol !== protocol) {
    throw new Error(`${archive}: RPC protocol ${read.rpcProtocol} does not match the tag's protocol ${protocol}`)
  }

  const target = read.target
  if (server && !target.includes('-linux-')) throw new Error(`${archive}: the server package runs on Linux, not on ${target}`)
  const windows = target.includes('windows')
  const suffix = windows ? '.exe' : ''
  const program = `bin/${server ? 'orcharness-kernel-server' : 'orcharness-kerneld'}${suffix}`
  const args = read.launch?.args ?? []
  const expectedArgs = windows ? ['--stdio'] : server ? ['attach'] : []
  if (read.launch?.protocol !== 1 || read.launch.program !== program || !Array.isArray(args) ||
      args.length !== expectedArgs.length || args.some((arg, index) => arg !== expectedArgs[index])) {
    throw new Error(`${archive}: invalid launch configuration for ${target}`)
  }

  const expectedFiles: Record<string, boolean> = {
    [program]: true,
    [`bin/orcharness-kernel-claude-sdk${suffix}`]: true,
    [`bin/${METADATA}`]: false,
    LICENSE: false,
    NOTICE: false,
    'LICENSE.models-dev': false,
  }
  const files = read.files ?? {}
  // macOS and Linux packages ship the Bash harness, but not those of older tags (Linux since 0.4.1, macOS since
  // 0.6.0). The Windows package ships the Kernel only: orcharness-bash has no Windows sandbox.
  if (server || (!windows && (/^0\.[01]\./.test(build) || Object.hasOwn(files, 'bin/orcharness-bash')))) expectedFiles['bin/orcharness-bash'] = true
  const paths = Object.keys(expectedFiles)
  const entries = tar('-tzf').toString('utf8').trimEnd().split(/\r?\n/).sort()
  if (Object.keys(files).length !== paths.length || entries.join('\n') !== ['harness.json', ...paths].sort().join('\n')) {
    throw new Error(`${archive}: files do not match the package layout for ${target}`)
  }
  for (const path of paths) {
    const entry = files[path]
    if (entry?.executable !== expectedFiles[path] || typeof entry.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(entry.sha256)) {
      throw new Error(`${archive}: invalid manifest entry for ${path}`)
    }
    if (new Bun.CryptoHasher('sha256').update(tar('-xzOf', path)).digest('hex') !== entry.sha256) {
      throw new Error(`${archive}: SHA-256 mismatch for ${path}`)
    }
  }
  return { archive, manifest, server, target, size: stat.size, digest }
}

function tagCommit(tag: string): string {
  if (!/^v/.test(tag) || !numeric(tag.slice(1))) throw new Error(`vX.Y.Z tag expected, not ${tag}`)
  if (!succeeds(['git', 'rev-parse', '--verify', '--quiet', `refs/tags/${tag}^{commit}`])) {
    throw new Error(`tag ${tag} not found here (git fetch --tags?)`)
  }
  return run(['git', 'rev-parse', `refs/tags/${tag}^{commit}`]).trim()
}

function tagProtocol(commit: string): number {
  const contract = run(['git', 'show', `${commit}:packages/harness-client/src/contract.ts`])
  const protocol = /^export const PROTOCOL_VERSION = (\d+);$/m.exec(contract)?.[1]
  if (!protocol) throw new Error(`${commit}: RPC protocol not found in the generated contract`)
  return Number(protocol)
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
  if (!target) throw new Error('rustc host target not found')
  return target
}

/** The host target's package, built and smoke-tested from a clean worktree of `commit`. */
function buildHost(commit: string, build: string, protocol: number, work: string, out: string): Package {
  const tree = join(work, 'tree')
  run(['git', 'worktree', 'add', '--quiet', '--detach', tree, commit])
  try {
    const shown = { cwd: tree, stdout: 'inherit', stderr: 'inherit' } as const
    run([bun, 'install', '--frozen-lockfile'], { ...shown, cwd: join(tree, 'kernel/claude-sdk') })
    run([bun, 'run', 'build'], { ...shown, cwd: join(tree, 'kernel/claude-sdk') })
    const archive = run([bun, 'scripts-package.ts', '--archive', '--out', join(out, 'packages')], { cwd: tree, stderr: 'inherit' })
      .trim()
      .split('\n')
      .pop()
    if (!archive || !existsSync(archive)) throw new Error('scripts-package.ts gave no archive')
    if (basename(archive).includes('.dirty')) throw new Error(`${archive}: a .dirty build is refused`)
    const built = readPackage(archive, build, protocol)
    say(`smoke test of ${basename(archive)}`)
    // On Linux a test binary confines through the launcher beside `target/debug/deps`, which a
    // fresh worktree has not built yet.
    if (built.target.includes('linux')) {
      run(['cargo', 'build', '-p', 'orcharness-kernel-sandbox', '--bin', 'orcharness-kernel-sandbox-launch'], shown)
    }
    run(['cargo', 'test', '-p', 'orcharness-kernel-host', '--test', 'package_smoke'], {
      ...shown,
      env: { ORCHARNESS_KERNEL_PACKAGE: archive, ORCHARNESS_KERNEL_CONTRACT_REQUIRED: '1' },
    })
    return built
  } finally {
    // Its `target/` goes with it; a failure here must not hide the build's own error.
    if (!succeeds(['git', 'worktree', 'remove', '--force', tree])) say(`worktree ${tree} not removed: git worktree prune`)
  }
}

/** Stage the exact archive, its embedded manifest and the checksums clients consume. */
function writeAssets(packages: Package[], out: string, existingSums: string): string[] {
  const assets: string[] = []
  const digests: Record<string, string> = {}
  for (const pkg of packages) {
    const names = packageNames(pkg)
    const archive = join(out, names.archive)
    const manifest = join(out, names.manifest)
    copyFileSync(pkg.archive, archive)
    if (sha256(archive) !== pkg.digest) throw new Error(`${pkg.archive}: archive changed while preparing the release`)
    writeFileSync(manifest, pkg.manifest)
    assets.push(archive, manifest)
    digests[names.archive] = pkg.digest
    digests[names.manifest] = sha256(manifest)
    say(`${names.archive}: ${pkg.size} bytes, sha256 ${pkg.digest}`)
  }
  const sums = join(out, SUMS)
  writeFileSync(sums, mergeSums(existingSums, digests))
  return [...assets, sums]
}

function prepare([tag, flag, directory, ...archives]: string[]) {
  if (!tag || flag !== '--out' || !directory || archives.length === 0) {
    throw new Error('usage: bun scripts-release.ts prepare vX.Y.Z --out <new-directory> <archive>...')
  }
  const commit = tagCommit(tag)
  const build = `${tag.slice(1)}+${commit.slice(0, 7)}`
  const protocol = tagProtocol(commit)
  const packages = archives.map(archive => readPackage(resolve(archive), build, protocol))
  refuseDuplicates(packages)

  const out = resolve(directory)
  mkdirSync(dirname(out), { recursive: true })
  mkdirSync(out)
  try {
    writeAssets(packages, out, '')
  } catch (error) {
    rmSync(out, { recursive: true, force: true })
    throw error
  }
  say(`release assets prepared in ${out}`)
}

function gh(args: string[], options: Spawn = {}): string {
  return run(['gh', ...args, '--repo', REPOSITORY], options)
}

/** The release's current SHA256SUMS, empty when the release or the file does not exist yet. */
function publishedSums(tag: string, work: string): string {
  if (!succeeds(['gh', 'release', 'view', tag, '--repo', REPOSITORY])) return ''
  const dir = join(work, 'published')
  mkdirSync(dir, { recursive: true })
  if (!succeeds(['gh', 'release', 'download', tag, '--repo', REPOSITORY, '--pattern', SUMS, '--dir', dir])) return ''
  return readFileSync(join(dir, SUMS), 'utf8')
}

/** Creates or completes the GitHub release, checks every asset it now serves, publishes it. */
function uploadRelease(tag: string, assets: string[], notes: string[], newest: boolean, work: string) {
  const notesFile = join(work, 'notes.md')
  writeFileSync(notesFile, notes.length ? `${notes.map(note => `- ${note}`).join('\n')}\n` : `orcharness ${tag}\n`)
  if (!succeeds(['gh', 'release', 'view', tag, '--repo', REPOSITORY])) {
    gh(['release', 'create', tag, '--draft', '--verify-tag', '--title', `orcharness ${tag}`, '--notes-file', notesFile])
  }
  gh(['release', 'upload', tag, ...assets, '--clobber'], { stderr: 'inherit' })
  const check = join(work, 'check')
  mkdirSync(check)
  for (const asset of assets) {
    gh(['release', 'download', tag, '--pattern', basename(asset), '--dir', check])
    if (sha256(join(check, basename(asset))) !== sha256(asset)) throw new Error(`${basename(asset)}: the uploaded asset differs`)
  }
  // An older tag published late never becomes the release GitHub calls latest.
  gh(['release', 'edit', tag, '--draft=false', `--latest=${newest}`])
}

/** The public address answers, as orcli will download it. */
async function reachable(url: string) {
  const response = await fetch(url, { headers: { Range: 'bytes=0-0' }, redirect: 'follow' })
  await response.body?.cancel()
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`)
}

async function publish(args: string[], dryRun: boolean) {
  const adds: string[] = []
  const positional: string[] = []
  for (let at = 0; at < args.length; at++) {
    if (args[at] === '--add') {
      const value = args[++at]
      if (!value) throw new Error('--add expects an archive')
      adds.push(resolve(value))
    } else if (args[at]?.startsWith('--')) {
      throw new Error(`unknown option ${args[at]}`)
    } else positional.push(args[at]!)
  }
  if (positional.length > 1) throw new Error('one tag expected')
  // This command uploads neither orcli nor the installers: the series shared with Inser ships from
  // the verified tag run only.
  if (/^0\.[01]\./.test(positional[0]?.replace(/^v/, '') ?? workspaceVersion(root))) {
    throw new Error('0.1.X ships from the verified tag run, see docs/agents/release.md')
  }
  const tags = stableTags()
  const tag = positional[0] ?? tags[0]
  if (!tag) throw new Error('no vX.Y.Z tag')
  const commit = tagCommit(tag)
  const build = `${tag.slice(1)}+${commit.slice(0, 7)}`
  say(`${tag} (${build})${dryRun ? ', dry run' : ''}`)
  if (!dryRun) {
    // `<tag>^{}` too: `git ls-remote origin <tag>` alone does not list an annotated tag's peeled line.
    const remote = remoteTagCommit(run(['git', 'ls-remote', '--tags', 'origin', tag, `${tag}^{}`]), tag)
    if (remote !== commit) throw new Error(`tag ${tag} is not pushed to origin at ${commit.slice(0, 7)}`)
  }

  // Before any build: an archive of another build stops here.
  const protocol = tagProtocol(commit)
  const added = adds.map(archive => readPackage(archive, build, protocol))
  refuseDuplicates([{ server: false, target: hostTarget() }, ...added])

  const out = join(root, 'dist', 'release', tag)
  const work = mkdtempSync(join(tmpdir(), `orcharness-release-${tag}-`))
  try {
    mkdirSync(out, { recursive: true })
    const packages = [buildHost(commit, build, protocol, work, out), ...added]
    const assets = writeAssets(packages, out, dryRun ? '' : publishedSums(tag, work))
    if (dryRun) {
      say(`dry run: release ${tag} of ${REPOSITORY} not sent; assets in ${out}`)
      return
    }
    uploadRelease(tag, assets, releaseNotes(tag), tag === tags[0], work)
    for (const asset of assets) await reachable(`${RELEASES}${tag}/${basename(asset)}`)
    say(`${tag} published: ${assets.map(asset => basename(asset)).join(', ')}`)
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

export async function main(argv: string[]) {
  if (argv[0] === 'prepare') return prepare(argv.slice(1))
  const dryRun = argv.includes('--dry-run')
  const [command, ...rest] = argv.filter(arg => arg !== '--dry-run')
  if (command === 'check') {
    if (rest.length > 1) throw new Error('usage: bun scripts-release.ts check [v0.1.X]')
    const version = checkWorkspace(root, rest[0])
    console.log('v' + version + ' · Kernel, Bash, orcli and RPC crate · locked workspace')
    return
  }
  if (command === 'bump') return bump(root, rest, dryRun)
  if (command === 'publish') return publish(rest, dryRun)
  throw new Error('usage: bun scripts-release.ts <check|publish|prepare|bump> [options]')
}

if (import.meta.main) {
  try {
    await main(process.argv.slice(2))
  } catch (error) {
    say((error as Error).message)
    process.exit(1)
  }
}
