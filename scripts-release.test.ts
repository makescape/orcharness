// `bun test ./scripts-release.test.ts`: release rules, artifact preparation and early refusals.
import { afterAll, describe, expect, test } from 'bun:test'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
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
    const archive = join(folder, 'pkg.tar.gz')
    expect(Bun.spawnSync(['tar', '-czf', 'pkg.tar.gz', 'harness.json'], { cwd: folder }).exitCode).toBe(0)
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

const tag = 'v0.4.5'
const build = '0.4.5+c3a89d2'
const linux = 'x86_64-unknown-linux-gnu'
const mac = 'aarch64-apple-darwin'
const windows = 'x86_64-pc-windows-msvc'
const digest = (data: string | Buffer) => createHash('sha256').update(data).digest('hex')

type Defect = 'rpc' | 'launch' | 'missing' | 'digest' | 'unpinned' | 'mode'

/**
 * A native archive for `target`. `bash` ships `bin/orcharness-bash` (macOS and Linux by default, as
 * `scripts-package.ts` builds them; `false` is an older tag's layout). A file defect (`missing` from the
 * archive, a `digest` that does not match, `unpinned` in the manifest, the wrong executable `mode`)
 * applies to `subject`, the bridge unless named.
 */
function fixture(target: string, defect?: Defect, { bash = target !== windows, subject }: { bash?: boolean; subject?: string } = {}) {
  const dir = mkdtempSync(join(scratch, 'native-'))
  mkdirSync(join(dir, 'bin'))
  const suffix = target === windows ? '.exe' : ''
  const program = `bin/orcharness-kerneld${suffix}`
  const bridge = `bin/orcharness-kernel-claude-sdk${suffix}`
  const broken = subject ?? bridge
  const programs = [program, bridge, ...(bash ? [`bin/orcharness-bash${suffix}`] : [])]
  const names = [...programs, 'bin/bridge.json', 'LICENSE', 'NOTICE', 'LICENSE.models-dev']
  const files = Object.fromEntries(names.map(name => {
    const contents = `fixture for ${name} on ${target}\n`
    if (defect !== 'missing' || name !== broken) writeFileSync(join(dir, name), contents)
    const executable = programs.includes(name) !== (defect === 'mode' && name === broken)
    return [name, { sha256: digest(contents), executable }]
  }))
  if (defect === 'digest') writeFileSync(join(dir, broken), 'unexpected contents')
  if (defect === 'unpinned') delete files[broken]
  const manifest = JSON.stringify({
    format: 1, id: 'orcharness', version: build, target, rpcProtocol: defect === 'rpc' ? 3 : 4,
    launch: { protocol: 1, program, ...(target === windows && defect !== 'launch' ? { args: ['--stdio'] } : {}) },
    files,
  }, null, 2) + '\n'
  writeFileSync(join(dir, 'harness.json'), manifest)
  const members = defect === 'missing' ? names.filter(name => name !== broken) : names
  const tar = Bun.spawnSync(['tar', '-czf', 'package.tar.gz', 'harness.json', ...members], {
    cwd: dir, env: { ...process.env, COPYFILE_DISABLE: '1' },
  })
  expect(tar.exitCode).toBe(0)
  return { archive: join(dir, 'package.tar.gz'), manifest }
}

function prepare(out: string, ...archives: string[]) {
  return Bun.spawnSync([process.execPath, 'scripts-release.ts', 'prepare', tag, '--out', out, ...archives], {
    cwd: import.meta.dir, stdout: 'pipe', stderr: 'pipe',
  })
}

describe('prepare release assets', () => {
  test('stages the exact manifests and checksums for the three runtime targets, Bash on macOS and Linux', () => {
    const targets = [linux, mac, windows]
    const packages = targets.map(target => fixture(target))
    const out = join(scratch, 'prepared')
    const run = prepare(out, ...packages.map(pkg => pkg.archive))
    expect(run.stderr.toString()).toContain('release assets prepared')
    expect(run.exitCode).toBe(0)

    const checksums = []
    const expected = ['SHA256SUMS']
    for (const [index, target] of targets.entries()) {
      const pkg = packages[index]!
      const archive = `orcharness-kernel-${target}.tar.gz`
      const manifest = `orcharness-kernel-${target}.json`
      expected.push(archive, manifest)
      expect(readFileSync(join(out, manifest), 'utf8')).toBe(pkg.manifest)
      expect(readFileSync(join(out, archive)).equals(readFileSync(pkg.archive))).toBe(true)
      checksums.push([archive, digest(readFileSync(pkg.archive))], [manifest, digest(pkg.manifest)])
    }
    expect(readdirSync(out).sort()).toEqual(expected.sort())
    expect(readFileSync(join(out, 'SHA256SUMS'), 'utf8')).toBe(
      checksums.sort().map(([name, hash]) => `${hash}  ${name}\n`).join(''),
    )
  })

  test('accepts macOS and Linux archives of an older tag, without the Bash harness', () => {
    const packages = [fixture(linux, undefined, { bash: false }), fixture(mac, undefined, { bash: false })]
    const out = join(scratch, 'without-bash')
    const run = prepare(out, ...packages.map(pkg => pkg.archive))
    expect(run.stderr.toString()).toContain('release assets prepared')
    expect(run.exitCode).toBe(0)
    expect(readFileSync(join(out, `orcharness-kernel-${mac}.json`), 'utf8')).toBe(packages[1]!.manifest)
  })

  test.each([
    ['digest', 'SHA-256 mismatch for bin/orcharness-bash'],
    ['missing', 'files do not match'],
    ['unpinned', 'files do not match'],
    ['mode', 'invalid manifest entry for bin/orcharness-bash'],
  ] as const)('refuses a macOS package whose Bash harness has a %s defect', (defect, message) => {
    const out = join(scratch, `bash-${defect}`)
    const run = prepare(out, fixture(linux).archive, fixture(mac, defect, { subject: 'bin/orcharness-bash' }).archive)
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain(message)
    expect(existsSync(out)).toBe(false)
  })

  test('refuses a Linux package with a tampered Bash harness', () => {
    const out = join(scratch, 'linux-bash-digest')
    const run = prepare(out, fixture(linux, 'digest', { subject: 'bin/orcharness-bash' }).archive)
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain('SHA-256 mismatch for bin/orcharness-bash')
    expect(existsSync(out)).toBe(false)
  })

  test('refuses a Windows package that ships the Bash harness', () => {
    const out = join(scratch, 'windows-bash')
    const run = prepare(out, fixture(windows, undefined, { bash: true }).archive)
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain('files do not match')
    expect(existsSync(out)).toBe(false)
  })

  test.each([
    ['rpc', 'RPC protocol 3 does not match'],
    ['launch', 'invalid launch configuration'],
    ['missing', 'files do not match'],
    ['digest', 'SHA-256 mismatch for bin/orcharness-kernel-claude-sdk.exe'],
  ] as const)('refuses a Windows package with a %s defect before writing any assets', (defect, message) => {
    const out = join(scratch, defect)
    const run = prepare(out, fixture(mac).archive, fixture(windows, defect).archive)
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain(message)
    expect(existsSync(out)).toBe(false)
  })
})
