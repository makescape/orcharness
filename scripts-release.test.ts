// `bun test ./scripts-release.test.ts`: the catalog rules of the release publisher, and `promote`
// end to end against a local bare repository standing for `makescape/termorcharness-releases`.
import { afterAll, describe, expect, test } from 'bun:test'
import { createPublicKey, generateKeyPairSync, type KeyObject } from 'node:crypto'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  CATALOG_LIMIT,
  CHANNELS,
  KEPT_VERSIONS,
  RELEASES,
  checkEntry,
  compare,
  cutUtf8,
  merge,
  notesOf,
  readCatalog,
  refuseNotNewer,
  remoteTagCommit,
  signCatalog,
  type Entry,
} from './scripts-release'

const scratch = mkdtempSync(join(tmpdir(), 'termorcharness-release-test-'))
afterAll(() => rmSync(scratch, { recursive: true, force: true }))

function keyPair(): { privateKey: KeyObject; publicKey: KeyObject; pem: string } {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519')
  return { privateKey, publicKey, pem: privateKey.export({ format: 'pem', type: 'pkcs8' }).toString() }
}

function entry(version: string, target = 'x86_64-unknown-linux-gnu', extra: Partial<Entry> = {}): Entry {
  return {
    version,
    build: `${version}+abcdef0`,
    target,
    rpcProtocol: 2,
    size: 1000,
    sha256: 'a'.repeat(64),
    url: `${RELEASES}v${version}/termorcharness-${target}.tar.gz`,
    ...extra,
  }
}

describe('catalog rules', () => {
  test('versions compare as numbers', () => {
    expect(compare('0.2.10', '0.2.9')).toBeGreaterThan(0)
    expect(compare('1.0.0', '1.0.0')).toBe(0)
    expect(() => compare('1.0', '1.0.0')).toThrow()
  })

  test('notes keep 20 subjects, each cut to 200 bytes on a character boundary', () => {
    const subjects = Array.from({ length: 25 }, (_, at) => `fix(scope): change ${at}`)
    expect(notesOf(['', ...subjects])).toEqual(subjects.slice(0, 20))
    const long = `${'a'.repeat(199)}é and more`
    const [cut] = notesOf([long])
    expect(cut).toBe('a'.repeat(199))
    expect(Buffer.byteLength(cutUtf8('ééé', 5))).toBe(4)
  })

  test('an entry inser would drop is refused', () => {
    expect(() => checkEntry(entry('0.2.13', 'aarch64-apple-darwin', { notes: ['a'], publishedAt: '2026-12-06T10:00:00Z' }))).not.toThrow()
    expect(() => checkEntry(entry('0.2.13', 'x', { build: '0.2.13+abcdef0.dirty.20261206T100000' }))).toThrow('build')
    expect(() => checkEntry(entry('0.2.13', 'x', { build: '0.2.12+abcdef0' }))).toThrow('build')
    expect(() => checkEntry(entry('0.2.13', 'x', { url: 'https://example.com/a.tar.gz' }))).toThrow('adresse')
    expect(() => checkEntry(entry('0.2.13', 'x', { rpcProtocol: 3 }))).toThrow('protocole')
    expect(() => checkEntry(entry('0.2.13', 'x', { notes: ['é'.repeat(101)] }))).toThrow('200 octets')
    expect(() => checkEntry(entry('0.2.13-beta'))).toThrow('x.y.z')
  })

  test('a signed catalog reads back only with its key and intact', () => {
    const own = keyPair()
    const other = keyPair()
    const file = signCatalog([entry('0.2.13')], own.privateKey)
    expect(readCatalog(file, own.publicKey, 'c')).toEqual([entry('0.2.13')])
    expect(() => readCatalog(file, other.publicKey, 'c')).toThrow('signature invalide')
    const envelope = JSON.parse(file)
    envelope.catalog = envelope.catalog.replace('0.2.13', '0.2.14')
    expect(() => readCatalog(JSON.stringify(envelope), own.publicKey, 'c')).toThrow('signature invalide')
    expect(() => readCatalog(' '.repeat(CATALOG_LIMIT + 1), own.publicKey, 'c')).toThrow('octets')
    expect(() => readCatalog('{}', own.publicKey, 'c')).toThrow('enveloppe')
  })

  test('a version not above the channel’s newest for its target is refused', () => {
    const channel = [entry('0.2.12'), entry('0.2.13', 'aarch64-apple-darwin')]
    expect(() => refuseNotNewer(channel, [entry('0.2.12')], 'c')).toThrow('pas plus récente')
    expect(() => refuseNotNewer(channel, [entry('0.2.11')], 'c')).toThrow('pas plus récente')
    expect(() => refuseNotNewer(channel, [entry('0.2.13')], 'c')).not.toThrow()
    expect(() => refuseNotNewer(channel, [entry('0.2.13', 'aarch64-apple-darwin')], 'c')).toThrow()
    expect(() => refuseNotNewer([], [entry('0.0.1')], 'c')).not.toThrow()
  })

  test('a channel keeps its 8 most recent versions, all targets, newest first', () => {
    const { privateKey } = keyPair()
    const channel = Array.from({ length: 10 }, (_, at) => [entry(`0.1.${at}`), entry(`0.1.${at}`, 'aarch64-apple-darwin')]).flat()
    const { releases, dropped } = merge(channel, [entry('0.2.0')], privateKey)
    const versions = [...new Set(releases.map(e => e.version))]
    expect(versions.length).toBe(KEPT_VERSIONS)
    expect(versions[0]).toBe('0.2.0')
    expect(versions.at(-1)).toBe('0.1.3')
    expect(dropped).toEqual(['0.1.2', '0.1.1', '0.1.0'])
    expect(releases.filter(e => e.version === '0.1.9').length).toBe(2)
  })

  test('a channel over 64 KiB drops its oldest versions, never the new one', () => {
    const { privateKey } = keyPair()
    const notes = Array.from({ length: 20 }, () => 'n'.repeat(200))
    const heavy = (version: string, target: string) => entry(version, target, { notes })
    const targets = ['x86_64-unknown-linux-gnu', 'aarch64-apple-darwin', 'x86_64-pc-windows-msvc']
    const channel = ['0.1.0', '0.1.1', '0.1.2', '0.1.3'].flatMap(v => targets.map(t => heavy(v, t)))
    const { file, releases, dropped } = merge(channel, targets.map(t => heavy('0.2.0', t)), privateKey)
    expect(Buffer.byteLength(file)).toBeLessThanOrEqual(CATALOG_LIMIT)
    expect(releases[0]!.version).toBe('0.2.0')
    expect(dropped.length).toBeGreaterThan(0)
    expect(dropped[0]).toBe('0.1.0')
    const huge = targets.flatMap(t => Array.from({ length: 6 }, (_, at) => heavy('0.3.0', `${t}-${at}`)))
    expect(() => merge([], huge, privateKey)).toThrow('octets')
  })
})

describe('remote tag', () => {
  const tagObject = '9721e94e2db8b92c97050d54ab8ad3f8cd2a1bcd'
  const commit = '7459d6a1e99a05a59bc238bb87ffe1e764fdc6b9'
  test('an annotated tag names its peeled commit, not the tag object', () => {
    const out = `${tagObject}\trefs/tags/v0.2.21\n${commit}\trefs/tags/v0.2.21^{}\n`
    expect(remoteTagCommit(out, 'v0.2.21')).toBe(commit)
  })
  test('a lightweight tag names its own line; an absent tag, nothing', () => {
    expect(remoteTagCommit(`${commit}\trefs/tags/v0.2.15\n`, 'v0.2.15')).toBe(commit)
    expect(remoteTagCommit(`${commit}\trefs/tags/v0.2.15\n`, 'v0.2.1')).toBeUndefined()
    expect(remoteTagCommit('', 'v0.2.21')).toBeUndefined()
  })
})

describe('promote against a local releases repository', () => {
  const git = (args: string[], cwd: string) => {
    const result = Bun.spawnSync(['git', ...args], { cwd, stdout: 'pipe', stderr: 'pipe', env: identity })
    if (result.exitCode !== 0) throw new Error(`git ${args.join(' ')} : ${result.stderr.toString()}`)
    return result.stdout.toString()
  }
  const identity = {
    ...process.env,
    GIT_AUTHOR_NAME: 'test',
    GIT_AUTHOR_EMAIL: 'test@example.invalid',
    GIT_COMMITTER_NAME: 'test',
    GIT_COMMITTER_EMAIL: 'test@example.invalid',
  }
  const own = keyPair()
  const keyFile = join(scratch, 'key.pem')
  writeFileSync(keyFile, own.pem, { mode: 0o600 })

  /** A bare `main` holding `files`, and a way to read a file of its tip. */
  function repository(files: Record<string, string>) {
    const dir = mkdtempSync(join(scratch, 'repo-'))
    const bare = join(dir, 'bare.git')
    git(['init', '--quiet', '--bare', '--initial-branch', 'main', bare], dir)
    const seed = join(dir, 'seed')
    git(['clone', '--quiet', bare, seed], dir)
    writeFileSync(join(seed, 'README.md'), '# releases\n')
    for (const [name, text] of Object.entries(files)) writeFileSync(join(seed, name), text)
    git(['add', '.'], seed)
    git(['commit', '--quiet', '-m', 'seed'], seed)
    git(['push', '--quiet', 'origin', 'HEAD:main'], seed)
    const show = (name: string) => {
      const result = Bun.spawnSync(['git', 'show', `main:${name}`], { cwd: bare, stdout: 'pipe', stderr: 'pipe' })
      return result.exitCode === 0 ? result.stdout.toString() : undefined
    }
    return { bare, show, commits: () => git(['rev-list', '--count', 'main'], bare).trim() }
  }

  function release(args: string[], bare: string, key = keyFile) {
    const result = Bun.spawnSync([process.execPath, join(import.meta.dir, 'scripts-release.ts'), ...args], {
      cwd: import.meta.dir,
      stdout: 'pipe',
      stderr: 'pipe',
      env: { ...identity, TERMORCHARNESS_RELEASE_KEY: key, TERMORCHARNESS_RELEASES_GIT: bare },
    })
    return { code: result.exitCode, said: result.stderr.toString() }
  }

  const published = [
    entry('0.2.13', 'x86_64-unknown-linux-gnu', { notes: ['fix(compat): x'], publishedAt: '2026-12-06T10:00:00Z' }),
    entry('0.2.13', 'aarch64-apple-darwin', { notes: ['fix(compat): x'], publishedAt: '2026-12-06T10:00:00Z' }),
    entry('0.2.12'),
  ]

  test('copies one version’s entries unchanged, once, and only for real', () => {
    const repo = repository({
      [CHANNELS.latest]: signCatalog(published, own.privateKey),
      [CHANNELS.stable]: signCatalog([entry('0.2.11')], own.privateKey),
    })
    const before = repo.commits()
    const dry = release(['promote', 'v0.2.13', '--dry-run'], repo.bare)
    expect(dry.code).toBe(0)
    expect(dry.said).toContain('clé publique')
    expect(repo.commits()).toBe(before)

    const done = release(['promote', 'v0.2.13'], repo.bare)
    expect(done.said).toContain('promue')
    expect(done.code).toBe(0)
    const stable = readCatalog(repo.show(CHANNELS.stable)!, own.publicKey, 'stable')
    expect(stable).toEqual([published[1]!, published[0]!, entry('0.2.11')])
    // The latest channel is left as it was.
    expect(readCatalog(repo.show(CHANNELS.latest)!, own.publicKey, 'latest')).toEqual(published)

    const again = release(['promote', 'v0.2.13'], repo.bare)
    expect(again.code).toBe(0)
    expect(again.said).toContain('déjà')
    expect(Number(repo.commits())).toBe(Number(before) + 1)
  })

  test('a version absent from latest, or older than stable, is refused', () => {
    const repo = repository({
      [CHANNELS.latest]: signCatalog(published, own.privateKey),
      [CHANNELS.stable]: signCatalog([entry('0.2.13', 'x86_64-unknown-linux-gnu', { build: '0.2.13+1234567' })], own.privateKey),
    })
    expect(release(['promote', 'v0.2.14'], repo.bare).said).toContain('absente')
    expect(release(['promote', 'v0.2.12'], repo.bare).said).toContain('pas plus récente')
    expect(release(['promote', 'v0.2.13'], repo.bare).said).toContain('une autre 0.2.13')
    expect(repo.show(CHANNELS.stable)).toBe(signCatalog([entry('0.2.13', 'x86_64-unknown-linux-gnu', { build: '0.2.13+1234567' })], own.privateKey))
  })

  test('a catalog signed by another key is never rewritten', () => {
    const other = keyPair()
    const repo = repository({ [CHANNELS.latest]: signCatalog(published, other.privateKey) })
    const refused = release(['promote', 'v0.2.13'], repo.bare)
    expect(refused.code).toBe(1)
    expect(refused.said).toContain('signature invalide')
    expect(repo.show(CHANNELS.stable)).toBeUndefined()
  })

  test('a missing key stops before anything is read', () => {
    const repo = repository({})
    const missing = release(['promote', 'v0.2.13'], repo.bare, join(scratch, 'absent.pem'))
    expect(missing.code).toBe(1)
    expect(missing.said).toContain('clé de release introuvable')
  })

  test('publish refuses a version the latest channel already has for this host, before building', () => {
    const tags = Bun.spawnSync(['git', 'tag', '--list', 'v*'], { cwd: import.meta.dir, stdout: 'pipe' }).stdout.toString().trim()
    const rustc = Bun.spawnSync(['rustc', '-vV'], { stdout: 'pipe', stderr: 'pipe' })
    if (!tags || rustc.exitCode !== 0) return
    const host = /^host: (.+)$/m.exec(rustc.stdout.toString())![1]!
    const repo = repository({ [CHANNELS.latest]: signCatalog([entry('999.0.0', host)], own.privateKey) })
    const refused = release(['publish', '--dry-run'], repo.bare)
    expect(refused.code).toBe(1)
    expect(refused.said).toContain('pas plus récente')
    expect(existsSync(join(import.meta.dir, 'dist', 'release', 'v999.0.0'))).toBe(false)
  })

  test('an archive whose build id is not the tag’s is refused', () => {
    const tags = Bun.spawnSync(['git', 'tag', '--list', 'v*'], { cwd: import.meta.dir, stdout: 'pipe' }).stdout.toString().trim()
    if (!tags) return
    const folder = mkdtempSync(join(scratch, 'pkg-'))
    writeFileSync(
      join(folder, 'harness.json'),
      JSON.stringify({ format: 1, id: 'termorcharness', version: '0.0.1+0000000.dirty.20261206T000000', target: 'x86_64-unknown-linux-gnu', rpcProtocol: 2 }),
    )
    const archive = join(scratch, 'pkg.tar.gz')
    Bun.spawnSync(['tar', '-czf', archive, '-C', folder, 'harness.json'])
    const repo = repository({})
    const refused = release(['publish', '--add', archive, '--dry-run'], repo.bare)
    expect(refused.code).toBe(1)
    expect(refused.said).toContain('reconstruire depuis un arbre propre')
    expect(readFileSync(archive).length).toBeGreaterThan(0)
  })
})
