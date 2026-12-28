#!/usr/bin/env bun
// Builds the harness package Codescape installs (Réglages → Extensions): `orcharness-kerneld`
// and the Claude SDK bridge beside it, with a `harness.json` manifest that pins every file
// by sha256.
//
//   bun scripts-package.ts [--server] [--archive] [--out <dir>] [--sdk <dir with orcharness-kernel-claude-sdk>]
//
// Prints the archive path with `--archive`, otherwise the package folder. The build id is baked
// into `orcharness-kerneld` (`ORCHARNESS_KERNEL_BUILD_ID`) and written as the manifest's `version` for the desktop.
//
// A Windows package names `.exe` files and launches `orcharness-kerneld --stdio`: the daemon has no socket
// there, it serves the process that started it on its standard streams (`launch.args`).
//
// macOS and Linux packages also ship `orcharness-bash`, the minimal harness, pinned in `files` like the others:
// a client offers it when that file is pinned. `launch.program` stays the Kernel daemon. Not on Windows yet:
// orcharness-bash has no Windows sandbox, so the Windows package ships the Kernel only.
//
// `--server` builds the package of a machine reached over SSH instead, on Linux only: `orcharness-kernel-server`
// in place of `orcharness-kerneld`, with orcharness-bash and the bridge, under the manifest id `orcharness-server`.
// A client copies it there and runs `launch` through `ssh` (`docs/agents/remote-hosts.md`).
import { createHash } from 'node:crypto'
import { checkWorkspace } from './scripts/dev-version'
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { basename, join, resolve } from 'node:path'
// Generated from `orcharness-rpc`, kept fresh by its test: the manifest announces what the daemon speaks.
import { PROTOCOL_VERSION } from './packages/harness-client/src/contract'
import { checkBridge, METADATA, rustProtocol } from './kernel/claude-sdk/scripts/bridge-metadata'
import { containsBuilderHome, packageBuildFlags, windowsHomePattern } from './scripts-package-paths'

const root = import.meta.dir
const args = process.argv.slice(2)
const option = (name: string) => {
  const at = args.indexOf(name)
  if (at < 0) return undefined
  const value = args[at + 1]
  if (!value) throw new Error(`${name} expects a value`)
  return value
}

function run(cmd: string[], env: Record<string, string> = {}, cwd = root, privatePath?: RegExp): string {
  const result = Bun.spawnSync(cmd, { cwd, env: { ...process.env, ...env }, stdout: 'pipe', stderr: privatePath ? 'pipe' : 'inherit' })
  if (privatePath && result.stderr) {
    for (const line of result.stderr.toString().trimEnd().split('\n')) {
      if (line && !privatePath.test(line)) console.error(line)
    }
  }
  if (result.exitCode !== 0) throw new Error(`${cmd.join(' ')} failed (code ${result.exitCode})`)
  return result.stdout.toString().trim()
}

const sha256 = (path: string) => createHash('sha256').update(readFileSync(path)).digest('hex')

const version = checkWorkspace(root)
const target = /^host: (.+)$/m.exec(run(['rustc', '-vV']))?.[1]
if (!target) throw new Error('cible de rustc introuvable')
const windows = target.includes('windows')
const suffix = windows ? '.exe' : ''
const server = args.includes('--server')
if (server && !target.includes('-linux-')) throw new Error(`the server package is built on Linux, not on ${target}`)
const bridgeExecutable = `orcharness-kernel-claude-sdk${suffix}`

const sdkDir = resolve(option('--sdk') ?? join(root, 'kernel/claude-sdk', 'dist'))
const sdkManifest = JSON.parse(readFileSync(join(sdkDir, 'manifest.json'), 'utf8')) as { harnessVersion: string; target: string; executable: string; sha256: string; sdkVersion: string; protocolVersion?: number }
if (sdkManifest.harnessVersion !== version) throw new Error(`the Claude SDK bridge was built for ${sdkManifest.harnessVersion}, not ${version}: build it again (cd kernel/claude-sdk && bun run build)`)
if (sdkManifest.target !== target) throw new Error(`the Claude SDK bridge in ${sdkDir} targets ${sdkManifest.target}, not ${target}: build it again (cd kernel/claude-sdk && bun run build)`)
const sdk = join(sdkDir, sdkManifest.executable)
// The bridge must speak this harness's protocol. Check its metadata before building the daemon.
const protocol = rustProtocol(readFileSync(join(root, 'kernel/engine-claude/src/sdk.rs'), 'utf8'))
const bridgeMetadata = join(sdkDir, METADATA)
if (!existsSync(bridgeMetadata)) throw new Error(`${bridgeMetadata} missing: build the bridge again (cd kernel/claude-sdk && bun run build)`)
const sdkMetadata = checkBridge(JSON.parse(readFileSync(bridgeMetadata, 'utf8')), sdkManifest, protocol)
if (sha256(sdk) !== sdkMetadata.sha256) throw new Error(`${sdk} does not match ${METADATA}: build the bridge again`)

// git --short can return more digits in a clone with extra refs. Keep the release ID stable.
const revision = run(['git', 'rev-parse', 'HEAD']).slice(0, 7)
// A build from uncommitted sources says so, with the time: two of them never share an id.
const dirty = run(['git', 'status', '--porcelain', '--untracked-files=normal']) !== ''
const stamp = new Date().toISOString().replace(/[-:]/g, '').replace(/\..+$/, '')
const buildId = `${version}+${revision}${dirty ? `.dirty.${stamp}` : ''}`

const kernel = server ? 'orcharness-kernel-server' : 'orcharness-kerneld'
const programs: [string, string][] = [['orcharness-kernel-host', kernel]]
if (!windows) programs.push(['orcharness-bash', 'orcharness-bash'])
// Never both hosts in one call: Cargo unifies its features, and the `host` sandbox fallback that `server` turns on
// makes `orcharness-kerneld` refuse to start.
const features = server ? ['--features', 'orcharness-kernel-host/server'] : []
const binaries = new Set(programs.map(([, program]) => program))
const builderHome = (windows ? process.env.USERPROFILE : undefined) || process.env.HOME
const privatePath = windows && builderHome ? windowsHomePattern(builderHome) : undefined
const buildEnv = {
  ORCHARNESS_KERNEL_BUILD_ID: buildId,
  ...(builderHome ? packageBuildFlags(target, builderHome, process.env) : {}),
}
console.error(`[package] ${buildId} (${target}): ${[...binaries].join(', ')}`)
const build = run(
  ['cargo', 'build', '--release', '--locked', '--target', target,
    ...programs.flatMap(([pkg, program]) => ['-p', pkg, '--bin', program]), ...features, '--message-format=json-render-diagnostics'],
  buildEnv, root, privatePath,
)
const executables = build.split('\n')
  .filter(line => line.startsWith('{'))
  .flatMap(line => {
    const message = JSON.parse(line) as { reason?: string; target?: { name: string }; executable?: string }
    const name = message.target?.name
    return message.reason === 'compiler-artifact' && name && binaries.has(name) && message.executable
      ? [[message.executable, name] as const]
      : []
  })
if (new Set(executables.map(([, name]) => name)).size !== binaries.size || executables.length !== binaries.size) {
  throw new Error(`cargo did not report one executable for each of ${[...binaries].join(', ')}`)
}

// Exercise the exact executable built for this target. Neither probe starts a session.
for (const [source, program] of executables) {
  // The server says its whole build id: nothing else on its machine tells two builds of one version apart.
  const expected = program === 'orcharness-kernel-server' ? buildId : version
  if (run([source, '--version']) !== `${program} ${expected}`) throw new Error(`${program} is not part of ${expected}`)
  if (run([source, '--rpc-protocol']) !== String(PROTOCOL_VERSION)) throw new Error(program + ' speaks a different RPC protocol')
}

const id = server ? 'orcharness-server' : 'orcharness'
const out = resolve(option('--out') ?? join(root, 'dist', 'packages'))
const name = `${id}-${buildId}-${target}`
const folder = join(out, name)
const staging = join(out, `.${name}.part`)
rmSync(staging, { recursive: true, force: true })
mkdirSync(join(staging, 'bin'), { recursive: true })

const program = `bin/${kernel}${suffix}`
const files: Record<string, { sha256: string; executable: boolean }> = {}
const packagedPrograms = executables.map(([source, name]) => [source, `bin/${name}${suffix}`] as const)
const bridgePath = `bin/${bridgeExecutable}`
for (const [source, path] of [...packagedPrograms, [sdk, bridgePath] as const]) {
  if (builderHome && containsBuilderHome(readFileSync(source), builderHome, privatePath)) {
    throw new Error(`${path} still contains the builder's home directory`)
  }
  const destination = join(staging, path)
  copyFileSync(source, destination)
  chmodSync(destination, 0o755)
  files[path] = { sha256: sha256(destination), executable: true }
}
const shippedBridge = files[bridgePath].sha256
if (shippedBridge !== sdkMetadata.sha256) throw new Error(`${sdk} matches neither its ${METADATA} nor its manifest.json: build it again`)
// Beside the bridge, as the host reads it (`sdk.rs`): the metadata checked above.
{
  const destination = join(staging, 'bin', METADATA)
  writeFileSync(destination, `${JSON.stringify({ ...sdkMetadata, executable: bridgeExecutable }, null, 2)}\n`)
  chmodSync(destination, 0o644)
  files[`bin/${METADATA}`] = { sha256: sha256(destination), executable: false }
}
// Apache-2.0, section 4: whoever receives the package receives the licence and the notice;
// and the MIT text of the models.dev catalog, which the Kernel host embeds.
const notices = [
  ['LICENSE', 'LICENSE'],
  ['NOTICE', 'NOTICE'],
  ['kernel/host/src/model_catalog/LICENSE.models-dev', 'LICENSE.models-dev'],
] as const
for (const [source, path] of notices) {
  const destination = join(staging, path)
  copyFileSync(join(root, source), destination)
  chmodSync(destination, 0o644)
  files[path] = { sha256: sha256(destination), executable: false }
}

const manifest = {
  format: 1,
  id,
  name: server ? 'Orcharness server' : 'Orcharness',
  version: buildId,
  target,
  launch: { protocol: 1, program, ...(windows ? { args: ['--stdio'] } : server ? { args: ['attach'] } : {}) },
  rpcProtocol: PROTOCOL_VERSION,
  // What the window may ask of this package outside its socket: `orcharness-kerneld --factory-reset`.
  // Not on Windows nor on an SSH machine, where the harness refuses a factory reset (`reset::supported`).
  capabilities: windows || server ? [] : ['factory-reset'],
  components: { claudeSdk: sdkManifest.sdkVersion },
  files,
}
writeFileSync(join(staging, 'harness.json'), `${JSON.stringify(manifest, null, 2)}\n`)
if (existsSync(folder)) rmSync(folder, { recursive: true })
renameSync(staging, folder)
const size = Object.keys(files).reduce((total, path) => total + statSync(join(folder, path)).size, 0)
console.error(`[package] ${(size / 1024 / 1024).toFixed(0)} MB`)
if (args.includes('--archive')) {
  const archive = `${folder}.tar.gz`
  const temporary = `${archive}.${process.pid}.part`
  try {
    // Every file the manifest lists, by name: nothing else of the folder enters the archive.
    // Relative names from `out`: a GNU tar reads a drive letter (`C:\…`) as a remote host.
    run(['tar', '-czf', basename(temporary), '-C', name, 'harness.json', ...Object.keys(files)], { COPYFILE_DISABLE: '1' }, out)
    renameSync(temporary, archive)
  } finally {
    rmSync(temporary, { force: true })
  }
  console.log(archive)
} else {
  console.log(folder)
}
