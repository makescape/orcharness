#!/usr/bin/env bun
// Builds the harness package the Escape desktop installs (Réglages → Harness): `escaped`
// and the Claude SDK bridge beside it, with a `harness.json` manifest that pins every file
// by sha256. Format and launch contract: Escape's `docs/agents/harness-packages.md`.
//
//   bun scripts-package.ts [--out <dir>] [--sdk <dir with escape-claude-sdk>]
//
// Prints the package folder on its last line. The build id is baked into `escaped`
// (`ESCAPE_BUILD_ID`) and written as the manifest's `version`: the desktop compares the
// two to know whether the daemon that answers is this package's.
import { createHash } from 'node:crypto'
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const root = import.meta.dir
const args = process.argv.slice(2)
const option = (name: string) => {
  const at = args.indexOf(name)
  if (at < 0) return undefined
  const value = args[at + 1]
  if (!value) throw new Error(`${name} attend une valeur`)
  return value
}

function run(cmd: string[], env: Record<string, string> = {}, cwd = root): string {
  const result = Bun.spawnSync(cmd, { cwd, env: { ...process.env, ...env }, stdout: 'pipe', stderr: 'inherit' })
  if (result.exitCode !== 0) throw new Error(`${cmd.join(' ')} a échoué (code ${result.exitCode})`)
  return result.stdout.toString().trim()
}

const sha256 = (path: string) => createHash('sha256').update(readFileSync(path)).digest('hex')

const version = /^\s*version\s*=\s*"([^"]+)"/m.exec(readFileSync(join(root, 'Cargo.toml'), 'utf8'))?.[1]
if (!version) throw new Error('version introuvable dans Cargo.toml ([workspace.package])')
const target = /^host: (.+)$/m.exec(run(['rustc', '-vV']))?.[1]
if (!target) throw new Error('cible de rustc introuvable')
const revision = run(['git', 'rev-parse', '--short=7', 'HEAD'])
// A build from uncommitted sources says so, with the time: two of them never share an id.
const dirty = run(['git', 'status', '--porcelain', '--untracked-files=no']) !== ''
const stamp = new Date().toISOString().replace(/[-:]/g, '').replace(/\..+$/, '')
const buildId = `${version}+${revision}${dirty ? `.dirty.${stamp}` : ''}`

console.error(`[package] escaped ${buildId} (${target})`)
run(['cargo', 'build', '--release', '--locked', '-p', 'escape-host', '--bin', 'escaped'], { ESCAPE_BUILD_ID: buildId })
const escaped = join(root, 'target', 'release', 'escaped')

const sdkDir = resolve(option('--sdk') ?? join(root, 'claude-sdk', 'dist'))
const sdkManifest = JSON.parse(readFileSync(join(sdkDir, 'manifest.json'), 'utf8')) as { target: string; executable: string; sha256: string; sdkVersion: string }
if (sdkManifest.target !== target) throw new Error(`le pont Claude SDK de ${sdkDir} vise ${sdkManifest.target}, pas ${target} : reconstruis-le (cd claude-sdk && bun run build)`)
const sdk = join(sdkDir, sdkManifest.executable)
if (sha256(sdk) !== sdkManifest.sha256) throw new Error(`${sdk} ne correspond pas à son manifest.json : reconstruis-le`)

const id = 'escape-harness'
const out = resolve(option('--out') ?? join(root, 'dist', 'packages'))
const name = `${id}-${buildId}-${target}`
const folder = join(out, name)
const staging = join(out, `.${name}.part`)
rmSync(staging, { recursive: true, force: true })
mkdirSync(join(staging, 'bin'), { recursive: true })

const files: Record<string, { sha256: string; executable: boolean }> = {}
for (const [source, path] of [[escaped, 'bin/escaped'], [sdk, 'bin/escape-claude-sdk']] as const) {
  const destination = join(staging, path)
  copyFileSync(source, destination)
  chmodSync(destination, 0o755)
  files[path] = { sha256: sha256(destination), executable: true }
}

const manifest = {
  format: 1,
  id,
  name: 'Escape Harness',
  version: buildId,
  target,
  launch: { protocol: 1, program: 'bin/escaped' },
  rpcProtocol: 1,
  // What the window may ask of this package outside its socket: `escaped --factory-reset`.
  capabilities: ['factory-reset'],
  components: { claudeSdk: sdkManifest.sdkVersion },
  files,
}
writeFileSync(join(staging, 'harness.json'), `${JSON.stringify(manifest, null, 2)}\n`)
if (existsSync(folder)) rmSync(folder, { recursive: true })
renameSync(staging, folder)
const size = Object.keys(files).reduce((total, path) => total + statSync(join(folder, path)).size, 0)
console.error(`[package] ${(size / 1024 / 1024).toFixed(0)} Mo`)
console.log(folder)
