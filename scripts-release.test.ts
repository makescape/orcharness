import { checkClientBoundary } from './scripts/dev-version'
// `bun test ./scripts-release.test.ts`: release rules, artifact preparation and early refusals.
import { afterAll, describe, expect, test } from 'bun:test'
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { apply, bump, checkWorkspace, devTag, nextDevVersion, plan, workspaceVersion } from './scripts/dev-version'
import { assetNames, compare, cutUtf8, mergeSums, notesOf, remoteTagCommit, serverAssetNames } from './scripts-release'

const scratch = mkdtempSync(join(tmpdir(), 'orcharness-release-test-'))
afterAll(() => rmSync(scratch, { recursive: true, force: true }))

const a = 'a'.repeat(64)
const b = 'b'.repeat(64)
const c = 'c'.repeat(64)

describe('numbering shared with Inser', () => {
  test('one to three digits, from 0.1.5, no rollover into another series', () => {
    for (const n of [5, 9, 99, 998]) expect(nextDevVersion('0.1.' + n)).toBe('0.1.' + (n + 1))
    for (const v of ['0.1.0', '0.1.4', '0.1.05', '0.1.999', '0.1.1000', '0.1.5+dev', '0.0.3', '0.2.5']) {
      expect(() => nextDevVersion(v)).toThrow()
    }
  })

  test('Kernel, Bash and orcli only ship under the complete workspace tag', () => {
    const current = workspaceVersion(import.meta.dir)
    expect(checkWorkspace(import.meta.dir, 'v' + current)).toBe(current)
    for (const n of [5, 10, 100, 999]) expect(devTag('0.1.' + n)).toBe('v0.1.' + n)
    for (const tag of ['bash-v0.1.5', 'kernel/v0.1.5', 'v0.1.6', 'v0.1.05', 'v0.1.5+dev', '']) {
      expect(() => devTag('0.1.5', tag)).toThrow('single workspace tag')
    }
    for (const v of ['0.1.1000', '0.1.4', '0.0.3', '0.0.0', '0.6.8']) expect(() => devTag(v)).toThrow()
  })

  test('every local crate inherits the workspace version, locked registry versions do not change', () => {
    const current = workspaceVersion(import.meta.dir)
    const changes = plan(import.meta.dir, current, '0.1.111')
    const lock = changes.find(c => c.path.endsWith('Cargo.lock'))!
    const external = (s: string) => s.split('[[package]]').filter(block => block.includes('source = '))
    expect(external(lock.after)).toEqual(external(lock.before))
    expect(lock.after).toContain('name = "orcli"\nversion = "0.1.111"')
    expect(lock.after).toContain('name = "orcharness-bash"\nversion = "0.1.111"')
  })

  test('an edit to a second file preserves the edit and rolls back the first write', () => {
    const paths = ['first', 'second'].map(name => join(scratch, name))
    const changes = paths.map(path => ({ path, before: 'old', after: 'new' }))
    for (const path of paths) writeFileSync(path, 'old')
    writeFileSync(paths[1]!, 'edited')
    expect(() => apply(changes)).toThrow('Concurrent edit')
    expect(paths.map(file => readFileSync(file, 'utf8'))).toEqual(['old', 'edited'])
  })

  test('the shared series is never published by the stable command, before looking up a tag', () => {
    for (const tag of [[], ['v0.1.5'], ['v0.0.1']]) {
      const result = Bun.spawnSync([process.execPath, 'scripts-release.ts', 'publish', ...tag, '--dry-run'], {cwd: import.meta.dir})
      expect(result.exitCode).toBe(1)
      expect(result.stderr.toString()).toContain('verified tag run')
    }
  })

  test('a bump always covers Inser, brings two different numbers to one and never goes back', () => {
    const tree = (name: string, version: string, crates: string[]) => {
      const cwd = mkdtempSync(join(scratch, name))
      writeFileSync(join(cwd, 'Cargo.toml'), '[workspace]\nresolver = "2"\nmembers = ["crates/*"]\n\n[workspace.package]\nversion = "' + version + '"\n')
      for (const crate of crates) {
        mkdirSync(join(cwd, 'crates', crate, 'src'), { recursive: true })
        writeFileSync(join(cwd, 'crates', crate, 'src/lib.rs'), '')
        const rpc = crate === 'orcli' ? '\n[dependencies]\norcharness-rpc = { path = "../orcharness-rpc" }\n' : ''
        writeFileSync(join(cwd, 'crates', crate, 'Cargo.toml'), '[package]\nname = "' + crate + '"\nversion.workspace = true\n' + rpc)
      }
      mkdirSync(join(cwd, 'packaging'))
      writeFileSync(join(cwd, 'packaging/Packager.toml'), 'name = "inser"\nversion = "' + version + '"\n')
      expect(Bun.spawnSync(['cargo', 'generate-lockfile', '--offline'], { cwd }).exitCode).toBe(0)
      return cwd
    }
    const harness = tree('harness-', '0.0.3', ['orcli', 'orcharness-rpc', 'orcharness-bash', 'orcharness-kernel-host'])
    const inser = tree('inser-', '0.0.2', ['inser-app'])
    const versions = () => [workspaceVersion(harness), workspaceVersion(inser)]
    const lock = () => [harness, inser].map(cwd => [...readFileSync(join(cwd, 'Cargo.lock'), 'utf8').matchAll(/^version = "(.+)"$/gm)].map(m => m[1]))
    for (const args of [['dev'], ['0.1.5'], ['0.0.4', '--inser', inser], ['0.1.4', '--inser', inser], ['dev', '--inser', inser]]) {
      expect(() => bump(harness, args, false)).toThrow()
      expect(versions()).toEqual(['0.0.3', '0.0.2'])
    }
    bump(harness, ['0.1.5', '--inser', inser], true)
    expect(versions()).toEqual(['0.0.3', '0.0.2'])
    bump(harness, ['0.1.5', '--inser', inser], false)
    expect(versions()).toEqual(['0.1.5', '0.1.5'])
    expect(new Set(lock().flat().slice(1).filter(v => v !== '4'))).toEqual(new Set(['0.1.5']))
    expect(readFileSync(join(inser, 'packaging/Packager.toml'), 'utf8')).toContain('version = "0.1.5"')
    bump(harness, ['dev', '--inser', inser], false)
    expect(versions()).toEqual(['0.1.6', '0.1.6'])
    expect(() => bump(harness, ['0.1.5', '--inser', inser], false)).toThrow('newer than')
    expect(versions()).toEqual(['0.1.6', '0.1.6'])
  }, 60_000)
})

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
    expect(serverAssetNames('x86_64-unknown-linux-gnu')).toEqual({
      archive: 'orcharness-server-x86_64-unknown-linux-gnu.tar.gz',
      manifest: 'orcharness-server-x86_64-unknown-linux-gnu.json',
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

// A shallow archive has no historical tags. Give release checks their own
// repository so that they exercise the same paths even with no origin.
const tag = 'v0.4.5'
const repo = join(scratch, 'release-source')
const env = {
  ...Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('GIT_'))),
  GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: join(scratch, 'empty.gitconfig'),
  GIT_DIR: join(repo, '.git'), GIT_WORK_TREE: repo,
  GIT_AUTHOR_NAME: 'Test', GIT_AUTHOR_EMAIL: 'test@example.invalid',
  GIT_COMMITTER_NAME: 'Test', GIT_COMMITTER_EMAIL: 'test@example.invalid',
}
function git(...args: string[]) {
  const result = Bun.spawnSync(['git', ...args], { cwd: repo, env })
  if (result.exitCode !== 0) throw new Error(result.stderr.toString())
  return result.stdout.toString().trim()
}
const contract = 'packages/harness-client/src/contract.ts'
mkdirSync(join(repo, 'packages/harness-client/src'), { recursive: true })
writeFileSync(join(repo, contract), 'export const PROTOCOL_VERSION = 4;\n')
git('init', '--quiet', '--template=')
git('add', '--', contract)
const commit = git('commit-tree', git('write-tree'), '-m', 'Test release')
git('update-ref', 'refs/tags/' + tag, commit)
git('update-ref', 'refs/heads/v0.4.6', commit)
const build = tag.slice(1) + '+' + commit.slice(0, 7)

describe('publish refusals', () => {
  test('a branch named like a release cannot substitute for its tag', () => {
    const run = Bun.spawnSync([process.execPath, 'scripts-release.ts', 'prepare', 'v0.4.6', '--out', scratch, 'unused.tar.gz'], {
      cwd: import.meta.dir, env,
    })
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain('tag v0.4.6 not found')
  })

  test('an archive whose build id is not the tag’s is refused before any build', () => {
    const folder = mkdtempSync(join(scratch, 'pkg-'))
    writeFileSync(
      join(folder, 'harness.json'),
      JSON.stringify({ format: 1, id: 'orcharness', version: '0.0.1+0000000', target: 'x86_64-unknown-linux-gnu', rpcProtocol: 4 }),
    )
    const archive = join(folder, 'pkg.tar.gz')
    expect(Bun.spawnSync(['tar', '-czf', 'pkg.tar.gz', 'harness.json'], { cwd: folder }).exitCode).toBe(0)
    const run = Bun.spawnSync([process.execPath, 'scripts-release.ts', 'publish', tag, '--add', archive, '--dry-run'], {
      cwd: import.meta.dir, env,
      stdout: 'pipe',
      stderr: 'pipe',
    })
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain('build it again from a clean tree of the tag')
    expect(readFileSync(archive).length).toBeGreaterThan(0)
  })
})

const linux = 'x86_64-unknown-linux-gnu'
const mac = 'aarch64-apple-darwin'
const windows = 'x86_64-pc-windows-msvc'
const digest = (data: string | Buffer) => createHash('sha256').update(data).digest('hex')

type Defect = 'rpc' | 'launch' | 'missing' | 'digest' | 'unpinned' | 'mode'

/**
 * A native archive for `target`. `bash` ships `bin/orcharness-bash` (macOS and Linux by default, as
 * `scripts-package.ts` builds them; `false` is an older tag's layout). A file defect (`missing` from the
 * archive, a `digest` that does not match, `unpinned` in the manifest, the wrong executable `mode`)
 * applies to `subject`, the bridge unless named. `server` is the package of a machine reached over SSH.
 */
function fixture(target: string, defect?: Defect, { bash = target !== windows, subject, server = false }: { bash?: boolean; subject?: string; server?: boolean } = {}) {
  const dir = mkdtempSync(join(scratch, 'native-'))
  mkdirSync(join(dir, 'bin'))
  const suffix = target === windows ? '.exe' : ''
  const program = `bin/${server ? 'orcharness-kernel-server' : 'orcharness-kerneld'}${suffix}`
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
  const args = target === windows ? ['--stdio'] : server ? ['attach'] : undefined
  const manifest = JSON.stringify({
    format: 1, id: server ? 'orcharness-server' : 'orcharness', version: build, target, rpcProtocol: defect === 'rpc' ? 3 : 4,
    launch: { protocol: 1, program, ...(args && defect !== 'launch' ? { args } : {}) },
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
    cwd: import.meta.dir, env, stdout: 'pipe', stderr: 'pipe',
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

  test('stages the server package beside the desktop package of the same target', () => {
    const [desktop, server] = [fixture(linux), fixture(linux, undefined, { server: true })]
    const out = join(scratch, 'with-server')
    const run = prepare(out, desktop.archive, server.archive)
    expect(run.stderr.toString()).toContain('release assets prepared')
    expect(run.exitCode).toBe(0)
    expect(readdirSync(out).sort()).toEqual([
      'SHA256SUMS',
      `orcharness-kernel-${linux}.json`, `orcharness-kernel-${linux}.tar.gz`,
      `orcharness-server-${linux}.json`, `orcharness-server-${linux}.tar.gz`,
    ])
    expect(readFileSync(join(out, `orcharness-server-${linux}.json`), 'utf8')).toBe(server.manifest)
    const sums = readFileSync(join(out, 'SHA256SUMS'), 'utf8')
    expect(sums).toContain(`${digest(readFileSync(server.archive))}  orcharness-server-${linux}.tar.gz\n`)
    expect(sums).toContain(`${digest(server.manifest)}  orcharness-server-${linux}.json\n`)
    expect(prepare(join(scratch, 'twice'), server.archive, server.archive).stderr.toString()).toContain('two archives for one target')
  })

  test.each([
    ['launch', undefined, 'invalid launch configuration'],
    ['digest', 'bin/orcharness-kernel-server', 'SHA-256 mismatch for bin/orcharness-kernel-server'],
    ['mode', 'bin/orcharness-kernel-server', 'invalid manifest entry for bin/orcharness-kernel-server'],
    ['missing', 'bin/orcharness-bash', 'files do not match'],
  ] as const)('refuses a server package with a %s defect', (defect, subject, message) => {
    const out = join(scratch, `server-${defect}`)
    const run = prepare(out, fixture(linux, defect, { server: true, subject }).archive)
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain(message)
    expect(existsSync(out)).toBe(false)
  })

  test('refuses a server package without Bash or for another system than Linux', () => {
    const out = join(scratch, 'server-layout')
    expect(prepare(out, fixture(linux, undefined, { server: true, bash: false }).archive).stderr.toString()).toContain('files do not match')
    expect(prepare(out, fixture(mac, undefined, { server: true }).archive).stderr.toString()).toContain('runs on Linux')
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

test('the terminal client only links the local RPC contract', () => {
  const rpc = { name: 'orcharness-rpc', path: '/test/rpc' }
  checkClientBoundary([rpc, { name: 'serde' }])
  expect(() => checkClientBoundary([{ name: 'orcharness-rpc' }])).toThrow('only local')
  expect(() => checkClientBoundary([rpc, { name: 'orcharness-kernel-host', path: '/test/host' }])).toThrow('only local')
})
