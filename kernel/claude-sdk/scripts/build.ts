// Build a self-contained bridge payload. No application paths belong here.
import { mkdtemp, mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { createHash } from 'node:crypto'
import { METADATA } from './bridge-metadata'

const root = resolve(import.meta.dir, '..')
const installed = Bun.spawnSync(['bun', 'install', '--frozen-lockfile'], { cwd: root, stdio: ['inherit', 'inherit', 'inherit'] })
if (installed.exitCode !== 0) process.exit(installed.exitCode)
const { VERSION, SDK_VERSION } = await import('../src/protocol')
const cargo = await readFile(join(root, '../../Cargo.toml'), 'utf8')
const version = cargo.match(/\[workspace\.package\]\s*version = "([^"]+)"/)?.[1]
if (!version) throw new Error('Harness workspace version is missing')
const arch = process.arch === 'arm64' ? 'aarch64' : process.arch === 'x64' ? 'x86_64' : undefined
if (!arch) throw new Error(`Unsupported bridge architecture: ${process.arch}`)
const platform = process.platform === 'darwin' ? 'apple-darwin' : process.platform === 'win32' ? 'pc-windows-msvc' : process.platform === 'linux' ? 'unknown-linux-gnu' : undefined
if (!platform) throw new Error(`Unsupported bridge platform: ${process.platform}`)
const targets = process.argv.includes('--server')
  ? [{ triple: 'x86_64-unknown-linux-musl', bun: 'bun-linux-x64-musl' }, { triple: 'aarch64-unknown-linux-musl', bun: 'bun-linux-arm64-musl' }]
  : [{ triple: `${arch}-${platform}`, bun: `bun-${process.platform === 'win32' ? 'windows' : process.platform}-${process.arch}` }]
const dist = resolve(root, 'dist')
await mkdir(dist, { recursive: true })
for (const target of targets) {
  const out = process.argv.includes('--server') ? join(dist, target.triple) : dist
  const staging = await mkdtemp(join(dist, '.build-'))
  try {
    const executable = `orcharness-kernel-claude-sdk${target.triple.includes('windows') ? '.exe' : ''}`
    const built = Bun.spawnSync(['bun', 'build', 'src/main.ts', '--compile', `--target=${target.bun}`, '--outfile', join(staging, executable)], { cwd: root, stdio: ['inherit', 'inherit', 'inherit'] })
    if (built.exitCode !== 0) throw new Error(`Bridge compilation failed (${built.exitCode})`)
    const sha256 = createHash('sha256').update(await readFile(join(staging, executable))).digest('hex')
    const manifest = { format: 1, harnessVersion: version, sdkVersion: SDK_VERSION, protocolVersion: VERSION, target: target.triple, executable, sha256 }
    await writeFile(join(staging, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n')
    // Read by the host to choose a bridge without running one, and shipped beside it; the
    // sha256 binds it to this binary.
    const metadata = { format: 1, executable, protocolVersion: VERSION, sdkVersion: SDK_VERSION, sha256 }
    await writeFile(join(staging, METADATA), JSON.stringify(metadata, null, 2) + '\n')
    await mkdir(out, { recursive: true })
    // Publish the manifest last: an interrupted replacement fails checksum validation.
    await rename(join(staging, executable), join(out, executable))
    await rename(join(staging, METADATA), join(out, METADATA))
    await rename(join(staging, 'manifest.json'), join(out, 'manifest.json'))
  } finally {
    await rm(staging, { recursive: true, force: true })
  }
}
