// Exercise the exact archives staged by the job using the shipped installer.
import assert from 'node:assert/strict'
import { mergeSums, readPackage, SERVER_TARGET, serverAssetNames } from '../../scripts-release'
import { checkWorkspace } from '../../scripts/dev-version'
import { PROTOCOL_VERSION } from '../../packages/harness-client/src/contract'
import { spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, realpathSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { pathToFileURL } from 'node:url'

const windows = process.platform === 'win32'
const suffix = windows ? '.exe' : ''
const { NATIVE_TARGET: target, ORCHARNESS_ARCHIVE: archivePath, ORCHARNESS_SERVER_ARCHIVE: serverPath } = process.env
assert(target && archivePath, 'The native build must provide the target and harness archive')
assert.equal(Boolean(serverPath), target === SERVER_TARGET, `Only ${SERVER_TARGET} ships a server archive, and always does`)
const archive = resolve(archivePath)
const cliBuild = resolve('native-build/orcli')
const assets = resolve('native-artifacts')
const harnessAssets = join(assets, 'release')
const cliArchive = `orcli-${target}.tar.gz`
const harnessArchive = `orcharness-kernel-${target}.tar.gz`
const harnessManifest = `orcharness-kernel-${target}.json`
const sums = 'SHA256SUMS'

function run(command: string, args: string[], options: { cwd?: string; env?: NodeJS.ProcessEnv } = {}): Buffer {
  console.log(`> ${command} ${args.join(' ')}`)
  const result = spawnSync(command, args, { ...options, input: '', timeout: 120_000, stdio: ['pipe', 'pipe', 'inherit'] })
  if (result.error) throw result.error
  if (result.status !== 0) {
    process.stderr.write(result.stdout)
    throw new Error(`${command} exited with ${result.status ?? result.signal}`)
  }
  return result.stdout
}

const text = (path: string) => readFileSync(path, 'utf8')
const sha256 = (path: string) => createHash('sha256').update(readFileSync(path)).digest('hex')
const version = (repo: string) => /^version\s*=\s*"([^"]+)"/m.exec(text(`${repo}/Cargo.toml`))![1]
const fileUrl = (path: string) => pathToFileURL(path).href

const orcharnessSha = run('git', ['-C', 'orcharness', 'rev-parse', 'HEAD']).toString().trim()
const metadata = JSON.parse(run('cargo', ['metadata', '--locked', '--format-version', '1', '--no-deps'], { cwd: 'orcharness' }).toString())
const client = metadata.packages.find((p: { name: string }) => p.name === 'orcli')
const rpc = metadata.packages.find((p: { name: string }) => p.name === 'orcharness-rpc')
assert(client && rpc && !rpc.source, 'Expected the local RPC crate')
assert.equal(client.version, version('orcharness'))
assert.equal(rpc.version, client.version)
assert.equal(client.dependencies.find((d: { name: string }) => d.name === 'orcharness-rpc')?.path, realpathSync('orcharness/rpc'))
const codexVersion = /pub const CODEX_VERSION: &str = "([^"]+)";/.exec(text('orcharness/kernel/engine-codex/src/release.rs'))?.[1]
assert(codexVersion, 'Expected the harness Codex contract version')

const shipped = sha256(join(cliBuild, cliArchive))
const [expected, filename] = text(join(cliBuild, sums)).trim().split(/\s+/)
assert.equal(filename?.replace(/^\*/, ''), cliArchive, 'orcli checksums must name this target archive')
assert.equal(expected, shipped, 'orcli package SHA-256')

// Prefer Windows' system tar and curl when a child is started from a Git Bash step.
const systemDir = windows ? join(process.env.SystemRoot!, 'System32') : ''
const tar = windows ? join(systemDir, 'tar.exe') : 'tar'
const manifestBytes = run(tar, ['-xOf', archive, 'harness.json'])
const manifest = JSON.parse(manifestBytes.toString())
const releaseVersion = checkWorkspace(resolve('orcharness'), process.env.GITHUB_REF_TYPE === 'tag' ? process.env.GITHUB_REF_NAME : undefined)
const tag = 'v' + releaseVersion
const base = releaseVersion + '+' + orcharnessSha.slice(0, 7)
const local = process.argv.slice(2).length === 1 && process.argv[2] === '--local'
assert(!local || !process.env.GITHUB_ACTIONS, '--local cannot be used to stage CI releases')
function checkedBuild(build: string): string {
  if (local && build !== base) {
    assert(build.startsWith(base) && /^\.dirty\.\d{8}T\d{6}$/.test(build.slice(base.length)), 'Local build must match the checkout')
  } else {
    assert.equal(build, base, 'Orcharness build ID')
  }
  return build
}
const build = checkedBuild(manifest.version)
const verified = readPackage(archive, build, PROTOCOL_VERSION)
assert.equal(manifest.target, target, 'Orcharness package target')
assert(Number.isSafeInteger(manifest.rpcProtocol) && manifest.rpcProtocol > 0, 'Orcharness RPC protocol')
assert.equal(manifest.launch.program, `bin/orcharness-kerneld${suffix}`)
assert.deepEqual(manifest.launch.args ?? [], windows ? ['--stdio'] : [])
assert(manifest.files[`bin/orcharness-kernel-claude-sdk${suffix}`], 'Expected the official bridge in the package')

mkdirSync(assets)
mkdirSync(harnessAssets)
const installers = windows ? ['install.ps1', 'install.cmd'] : ['install.sh']
for (const name of [cliArchive, ...installers]) copyFileSync(join(cliBuild, name), join(harnessAssets, name))
copyFileSync(archive, join(harnessAssets, harnessArchive))
writeFileSync(join(harnessAssets, harnessManifest), manifestBytes)
const harnessNames = [harnessArchive, harnessManifest]
const serverNames = serverAssetNames(target)
let serverBuild: string | undefined
if (serverPath) {
  const source = resolve(serverPath)
  // A dirty local build stamps each package with its own time; CI requires one build ID for all.
  serverBuild = checkedBuild(JSON.parse(run(tar, ['-xOf', source, 'harness.json']).toString()).version)
  const server = readPackage(source, serverBuild, PROTOCOL_VERSION)
  assert(server.server && server.target === target, 'Expected the server package of this target')
  copyFileSync(source, join(harnessAssets, serverNames.archive))
  assert.equal(sha256(join(harnessAssets, serverNames.archive)), server.digest, 'Server package changed after verification')
  writeFileSync(join(harnessAssets, serverNames.manifest), server.manifest)
  harnessNames.push(serverNames.archive, serverNames.manifest)
}
const harnessHashes = Object.fromEntries(harnessNames.map(name => [name, sha256(join(harnessAssets, name))]))
assert.equal(harnessHashes[harnessArchive], verified.digest, 'Package changed after verification')
assert.equal(sha256(join(harnessAssets, cliArchive)), shipped, 'CLI changed after verification')
const installerHashes = Object.fromEntries(installers.map(name => [name, sha256(join(harnessAssets, name))]))
const hashes = { ...harnessHashes, [cliArchive]: shipped, ...installerHashes }
writeFileSync(join(harnessAssets, sums), mergeSums('', hashes))

// On macOS keep the daemon socket below the sockaddr_un path limit.
const work = mkdtempSync(join(windows ? tmpdir() : '/tmp', 'orcli-native-'))
const home = join(work, 'install')
const data = join(home, 'data')
const project = join(work, 'project')
const releaseList = join(work, 'releases.json')
const fixture = join(work, `codex-fixture${suffix}`)
const cli = join(home, 'bin', `orcli${suffix}`)
const env = {
  ...process.env,
  PATH: windows ? `${systemDir}${delimiter}${process.env.PATH}` : process.env.PATH,
  ORCLI_HOME: home,
  ORCLI_LANG: 'en',
  ORCLI_RELEASE_URL: fileUrl(harnessAssets),
  ORCLI_HARNESS_RELEASES: fileUrl(releaseList),
  ORCHARNESS_KERNEL_CODEX: fixture,
  ORCHARNESS_KERNELD_WATCH_PID: String(process.pid),
  XDG_CONFIG_HOME: join(work, 'config'),
}
const options = { cwd: project, env }

// A failed Windows handshake needs separate daemon stderr and a raw pipe check:
// the normal CLI command writes the daemon's stderr into the disposable data directory.
async function diagnoseWindowsStdio() {
  const log = join(data, 'orcharness-kerneld.log')
  console.error('Installed daemon log:', existsSync(log) ? text(log).slice(-4096).trim() : 'missing')
  const program = join(home, 'harness', build, 'bin', 'orcharness-kerneld.exe')
  const probe = join(work, 'pipe-probe')
  mkdirSync(probe)
  copyFileSync(join(data, 'flags.json'), join(probe, 'flags.json'))
  const child = spawn(program, ['--stdio', '--data', probe], { ...options, stdio: 'pipe' })
  const pending = new Set([1, 2])
  let received = ''
  child.stdin.on('error', () => {})
  child.stderr.setEncoding('utf8').on('data', chunk => process.stderr.write(chunk))
  child.stdout.setEncoding('utf8').on('data', chunk => {
    received += chunk
    const lines = received.split('\n')
    received = lines.pop() ?? ''
    for (const line of lines) {
      try {
        const reply = JSON.parse(line)
        pending.delete(reply.id)
        console.error('Direct daemon RPC reply', reply.id, {
          version: reply.result?.version ?? (typeof reply.result === 'string' ? reply.result : undefined),
          protocol: reply.result?.rpcProtocol,
          available: reply.result?.available,
          reason: reply.result?.reason ?? reply.error,
        })
      } catch {
        console.error('Direct daemon non-RPC output:', line.slice(0, 512))
      }
    }
    if (!pending.size) child.stdin.end()
  })
  const deadline = setTimeout(() => child.kill(), 15_000)
  try {
    await new Promise<void>(resolve => {
      child.once('error', error => { console.error('Direct daemon spawn failed:', error.message); resolve() })
      child.once('close', (code, signal) => {
        console.error('Direct daemon exit:', { code, signal, pending: [...pending] })
        resolve()
      })
      for (const [id, method] of [[1, 'server_version'], [2, 'harness_status']]) {
        child.stdin.write(JSON.stringify({ id, method, params: null }) + '\n')
      }
    })
  } finally {
    clearTimeout(deadline)
  }
}

/** The staged server as `ssh <host> <launch>` runs it, on a HOME of its own: its build, and one connection. */
async function exerciseServer(expected: string) {
  const dir = join(work, 'server')
  const home = join(work, 'server-home')
  const flags = join(home, '.orcharness', 'data')
  mkdirSync(dir)
  mkdirSync(flags, { recursive: true })
  writeFileSync(join(flags, 'flags.json'), JSON.stringify({ 'kernel.python_env': false }))
  run(tar, ['-xzf', join(harnessAssets, serverNames.archive), '-C', dir])
  const program = join(dir, 'bin', 'orcharness-kernel-server')
  const serverOptions = { cwd: home, env: { ...env, HOME: home } }
  assert.equal(run(program, ['--version'], serverOptions).toString().trim(), 'orcharness-kernel-server ' + expected)
  assert.equal(run(program, ['--rpc-protocol'], serverOptions).toString().trim(), String(PROTOCOL_VERSION))

  const child = spawn(program, ['attach'], { ...serverOptions, stdio: ['pipe', 'pipe', 'inherit'] })
  child.stdin.on('error', () => {})
  const replies = createInterface({ input: child.stdout })[Symbol.asyncIterator]()
  const deadline = setTimeout(() => child.kill(), 60_000)
  let id = 0
  const call = async (method: string) => {
    child.stdin.write(JSON.stringify({ id: ++id, method, params: null }) + '\n')
    for (;;) {
      const { value, done } = await replies.next()
      assert(!done, `orcharness-kernel-server closed the connection during ${method}`)
      const reply = JSON.parse(value)
      if (reply.id !== id) continue
      assert(!reply.error, `${method}: ${reply.error}`)
      return reply.result
    }
  }
  try {
    const status = await call('harness_status')
    assert.equal(status.available, true, status.sandboxReason ?? 'The server is unavailable')
    assert.equal(status.rpcProtocol, PROTOCOL_VERSION, 'running server RPC protocol')
    assert.equal(await call('server_version'), expected, 'running server build ID')
    return { build: expected, rpcProtocol: status.rpcProtocol, sandbox: status.sandbox }
  } finally {
    // It outlives its connection: stopped before its folder is removed.
    await call('server_shutdown').catch(error => console.error('The server did not stop:', error.message))
    clearTimeout(deadline)
  }
}
try {
  mkdirSync(project)
  writeFileSync(releaseList, JSON.stringify([{
    tag_name: tag,
    draft: false,
    prerelease: true,
    assets: [...Object.keys(hashes), sums].map(name => ({
      name, browser_download_url: fileUrl(join(harnessAssets, name)),
    })),
  }]))
  const installer = windows
    ? [join(systemDir, 'WindowsPowerShell', 'v1.0', 'powershell.exe'), '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', join(harnessAssets, 'install.ps1'), '-Version', tag, '-NoPath']
    : ['bash', join(harnessAssets, 'install.sh'), '--version', tag, '--no-link']
  console.log(run(installer[0], installer.slice(1), options).toString().trim())

  run(process.execPath, ['build', join(import.meta.dir, 'native-release-codex.ts'), '--compile',
    `--define=CODEX_VERSION=${JSON.stringify(codexVersion)}`, '--outfile', fixture])
  mkdirSync(data, { recursive: true })
  // As in the harness package smoke test, keep this fixture and the turn offline.
  writeFileSync(join(data, 'flags.json'), JSON.stringify({ 'engine.sandbox': false, 'kernel.python_env': false }))

  const cliVersion = run(cli, ['--version'], options).toString().trim()
  assert.equal(cliVersion, `orcli ${version('orcharness')}`)
  assert.equal(text(join(home, 'harness', 'current')).trim(), build)
  const programDir = join(home, 'harness', build, 'bin')
  for (const program of windows ? ['orcharness-kerneld'] : ['orcharness-kerneld', 'orcharness-bash']) {
    const binary = join(programDir, program + suffix)
    assert.equal(run(binary, ['--version'], options).toString().trim(), program + ' ' + releaseVersion)
    assert.equal(run(binary, ['--rpc-protocol'], options).toString().trim(), String(PROTOCOL_VERSION))
  }
  let status: { available: boolean; rpcProtocol: number; reason?: string; sandboxReason?: string }
  try {
    status = JSON.parse(run(cli, ['--json', 'status'], options).toString())
  } catch (error) {
    if (windows) await diagnoseWindowsStdio()
    throw error
  }
  assert.equal(status.available, true, status.reason ?? status.sandboxReason ?? 'Daemon is unavailable')
  assert.equal(status.rpcProtocol, manifest.rpcProtocol, 'running daemon RPC protocol')
  if (!windows) assert(statSync(join(data, 'orcharness-kerneld.sock')).isSocket(), 'Expected the native Unix socket')
  assert.equal(JSON.parse(run(cli, ['call', 'server_version'], options).toString()), build, 'running daemon build ID')
  const result = JSON.parse(run(cli, ['--engine', 'codex', '--model', 'gpt-test', '--json', '-p',
    'Check the native release package.'], options).toString())
  assert.equal(result.isError, false)
  assert.equal(result.engine, 'codex')
  assert.equal(result.result, 'ORCLI_NATIVE_RELEASE_OK')
  assert(result.taskId, 'Expected a daemon task ID')
  if (!windows) run(cli, ['call', 'server_shutdown'], options)
  const server = serverBuild ? await exerciseServer(serverBuild) : undefined

  writeFileSync(join(assets, 'provenance.json'), JSON.stringify({
    target,
    tag,
    local,
    assets: hashes,
    image: process.env.NATIVE_IMAGE,
    imageVersion: process.env.ImageVersion,
    run: { id: process.env.GITHUB_RUN_ID, attempt: process.env.GITHUB_RUN_ATTEMPT, workflowSha: process.env.GITHUB_WORKFLOW_SHA },
    rust: run('rustc', ['-vV']).toString().trim(),
    bun: Bun.version,
    orcli: { repository: 'makescape/orcharness', sha: orcharnessSha, version: cliVersion, rpcDependencySha: orcharnessSha, sha256: { [cliArchive]: shipped } },
    orcharness: { repository: 'makescape/orcharness', sha: orcharnessSha, build, rpcProtocol: manifest.rpcProtocol, sha256: harnessHashes },
  }, null, 2) + '\n')
  writeFileSync(join(assets, 'smoke.json'), JSON.stringify({
    result: 'passed',
    cliVersion,
    harnessBuild: build,
    rpcProtocol: status.rpcProtocol,
    transport: windows ? 'stdio' : 'unix-socket',
    turn: { engine: result.engine, result: result.result, isError: result.isError },
    server,
  }, null, 2) + '\n')
  console.log(`Native smoke passed: ${cliVersion}, ${build}, RPC ${status.rpcProtocol}, ${result.result}`)
} finally {
  rmSync(work, { recursive: true, force: true, maxRetries: 5 })
}
