// `bun test ./scripts-release.test.ts`: the pure rules of the release publisher, and its refusals
// that happen before any build or upload.
import { afterAll, describe, expect, test } from 'bun:test'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { assetNames, compare, cutUtf8, mergeSums, notesOf, remoteTagCommit } from './scripts-release'

const scratch = mkdtempSync(join(tmpdir(), 'orcharness-release-test-'))
afterAll(() => rmSync(scratch, { recursive: true, force: true }))

const a = 'a'.repeat(64)
const b = 'b'.repeat(64)
const c = 'c'.repeat(64)

describe('release rules', () => {
  test('versions compare as numbers', () => {
    expect(compare('0.2.10', '0.2.9')).toBeGreaterThan(0)
    expect(compare('1.0.0', '1.0.0')).toBe(0)
    expect(() => compare('1.0', '1.0.0')).toThrow()
  })

  test('notes keep 20 subjects, each cut to 200 bytes on a character boundary', () => {
    const subjects = Array.from({ length: 25 }, (_, at) => `fix(scope): change ${at}`)
    expect(notesOf(['', ...subjects])).toEqual(subjects.slice(0, 20))
    const [cut] = notesOf([`${'a'.repeat(199)}é and more`])
    expect(cut).toBe('a'.repeat(199))
    expect(Buffer.byteLength(cutUtf8('ééé', 5))).toBe(4)
  })

  test('asset names are the ones orcli looks up', () => {
    expect(assetNames('x86_64-unknown-linux-gnu')).toEqual({
      archive: 'orcharness-kernel-x86_64-unknown-linux-gnu.tar.gz',
      manifest: 'orcharness-kernel-x86_64-unknown-linux-gnu.json',
    })
  })

  test('SHA256SUMS keeps the other targets and replaces this run’s files', () => {
    const published = `${a}  orcharness-kernel-aarch64-apple-darwin.tar.gz\n${b}  orcharness-kernel-x86_64-unknown-linux-gnu.tar.gz\n`
    expect(mergeSums(published, { 'orcharness-kernel-x86_64-unknown-linux-gnu.tar.gz': c })).toBe(
      `${a}  orcharness-kernel-aarch64-apple-darwin.tar.gz\n${c}  orcharness-kernel-x86_64-unknown-linux-gnu.tar.gz\n`,
    )
    expect(mergeSums('', { z: a, y: b })).toBe(`${b}  y\n${a}  z\n`)
    expect(() => mergeSums('', { x: 'not-a-digest' })).toThrow('not a SHA-256')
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

describe('publish refusals', () => {
  test('an archive whose build id is not the tag’s is refused before any build', () => {
    const tags = Bun.spawnSync(['git', 'tag', '--list', 'v*'], { cwd: import.meta.dir, stdout: 'pipe' }).stdout.toString().trim()
    if (!tags) return
    const folder = mkdtempSync(join(scratch, 'pkg-'))
    writeFileSync(
      join(folder, 'harness.json'),
      JSON.stringify({ format: 1, id: 'orcharness', version: '0.0.1+0000000', target: 'x86_64-unknown-linux-gnu', rpcProtocol: 4 }),
    )
    const archive = join(scratch, 'pkg.tar.gz')
    Bun.spawnSync(['tar', '-czf', archive, '-C', folder, 'harness.json'])
    const run = Bun.spawnSync([process.execPath, 'scripts-release.ts', 'publish', '--add', archive, '--dry-run'], {
      cwd: import.meta.dir,
      stdout: 'pipe',
      stderr: 'pipe',
    })
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain('build it again from a clean tree of the tag')
    expect(readFileSync(archive).length).toBeGreaterThan(0)
  })
})
