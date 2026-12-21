// One local number for the workspace and, when selected, the adjacent Inser source tree.
// No git operations, network access, package resolution or release credentials are needed.
import { readFileSync, renameSync, writeFileSync, rmSync, statSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { randomUUID } from 'node:crypto'

type Change = { path: string, before: string, after: string }
const read = (file: string) => readFileSync(file, 'utf8')

export function devTag(version: string, requested?: string): string {
  if (!/^0\.0\.[1-9]\d{0,2}$/.test(version)) throw new Error('Expected 0.0.1 through 0.0.999, got ' + version)
  const tag = 'v' + version
  if (requested !== undefined && requested !== tag) throw new Error('Expected the single workspace tag ' + tag + ', got ' + requested)
  return tag
}

export function nextDevVersion(version: string): string {
  devTag(version)
  const patch = Number(version.split('.')[2])
  if (patch === 999) throw new Error('0.0.999 is the last local version')
  return '0.0.' + (patch + 1)
}

export function workspaceVersion(root: string): string {
  const cargo = Bun.TOML.parse(read(join(root, 'Cargo.toml')))
  const version = cargo.workspace?.package?.version
  if (typeof version !== 'string') throw new Error('Missing workspace version in ' + root)
  return version
}

// Keep the terminal independent from both engine implementations, including
// optional dependencies that the current platform might not compile.
export function checkClientBoundary(deps: { name: string, path?: string }[]) {
  const local = deps.filter(d => d.path)
  if (local.length !== 1 || local[0]?.name !== 'orcharness-rpc') {
    throw new Error('The only local dependency of orcli must be orcharness-rpc')
  }
}

export function plan(root: string, current: string, next: string, inser = false): Change[] {
  const changes: Change[] = []
  const add = (file: string, convert: (text: string) => string) => {
    const path = join(root, file)
    const before = read(path)
    changes.push({ path, before, after: convert(before) })
  }
  const rewrite = (text: string, key: RegExp, name: string) => {
    const match = key.exec(text)
    if (!match || match[2] !== current) throw new Error('Version mismatch in ' + name + ', expected ' + current)
    return text.replace(key, (_, prefix) => prefix + next + '"')
  }
  add('Cargo.toml', text => rewrite(text, /(^\[workspace\.package\][^\[]*?^version\s*=\s*")([^"]+)"/m, root))
  if (inser) add('packaging/Packager.toml', text => rewrite(text, /(^version\s*=\s*")([^"]+)"/m, 'Packager'))
  const result = Bun.spawnSync(['cargo', 'metadata', '--format-version', '1', '--offline', '--locked', '--no-deps'], { cwd: root })
  if (result.exitCode !== 0) throw new Error(result.stderr.toString())
  const members = new Set<string>()
  for (const pkg of JSON.parse(result.stdout.toString()).packages) {
    if (pkg.version !== current || !/^version\.workspace\s*=\s*true\s*$/m.test(read(pkg.manifest_path))) {
      throw new Error('Expected inherited version ' + current + ' for ' + pkg.name)
    }
    if (!inser && pkg.name === 'orcli') checkClientBoundary(pkg.dependencies)
    members.add(pkg.name)
  }
  const required = inser ? ['inser-app'] : ['orcli', 'orcharness-rpc', 'orcharness-bash', 'orcharness-kernel-host']
  for (const name of required) {
    if (!members.has(name)) throw new Error('Missing workspace member ' + name + ' at ' + root)
  }
  add('Cargo.lock', text => {
    const parts = text.split(/(?=^\[\[package\]\])/m).map(block => {
      const name = /^name = "([^"]+)"$/m.exec(block)?.[1]
      if (!name || /^source = /m.test(block) || !members.delete(name)) return block
      return rewrite(block, /(^version = ")([^"]+)"/m, name)
    })
    if (members.size) throw new Error('Missing local Cargo.lock entries for ' + [...members].join(', '))
    return parts.join('')
  })
  return changes
}

// Stage on the destination volume. Never replace edits that appeared during the bump.
function replace(change: Change, reverse = false) {
  const { path, before, after } = change
  const tmp = join(dirname(path), '.dev-version-' + randomUUID())
  writeFileSync(tmp, reverse ? before : after, { flag: 'wx', mode: statSync(path).mode & 0o777 })
  try {
    if (read(path) !== (reverse ? after : before)) throw new Error('Concurrent edit in ' + path)
    renameSync(tmp, path)
  } finally {
    rmSync(tmp, { force: true })
  }
}

export function apply(changes: Change[]) {
  const written: Change[] = []
  try {
    for (const change of changes) {
      replace(change)
      written.push(change)
    }
  } catch (error) {
    const errors = [String(error)]
    for (const change of written.reverse()) {
      try { replace(change, true) } catch (failure) { errors.push(String(failure)) }
    }
    throw new Error(errors.join('\n'))
  }
}

// Every member must inherit its version from Cargo. This also checks the lockfile
// and catches a local patch that silently pinned a host before packaging.
export function checkWorkspace(root: string, requested?: string): string {
  const version = workspaceVersion(root)
  devTag(version, requested)
  plan(root, version, version)
  return version
}

export function bump(root: string, args: string[], dryRun: boolean) {
  if (args[0] !== 'dev' || !(args.length === 1 || (args.length === 3 && args[1] === '--inser' && args[2]))) {
    throw new Error('Usage: bump dev [--inser ../inser-native] [--dry-run]')
  }
  const version = workspaceVersion(root)
  const next = nextDevVersion(version)
  const changes = plan(root, version, next)
  if (args[2]) changes.push(...plan(resolve(args[2]), version, next, true))
  if (!dryRun) apply(changes)
  console.log(version + ' -> ' + next + (dryRun ? ' (dry run)' : '') + '\n' + changes.map(c => c.path).join('\n'))
}
