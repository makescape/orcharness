// The pilot's hidden material (each case's oracle, reference solution and wrong answers) lives in the repository
// only encrypted, in tools/bench/pilot/hidden.enc (AES-256-GCM). Its key (32 bytes in hex) is never a file of this
// machine: the native arms keep their own policies and read the whole home, so a key file there would open the vault
// to them. The owner keeps it in a password manager and pipes it to the standard input of whatever unseals the vault,
// which holds it in memory only (never an argument, a variable of the environment or a log line). No arm finds an
// answer in a checkout, a campaign folder or a run folder, and the runner writes an oracle to disk only once a run
// has ended.
//
//   <key> | bun tools/bench/scripts/pilot-vault.ts check         the cases' validation (test_cases.py), no model
//   <key> | bun tools/bench/scripts/pilot-vault.ts unseal <dir>   the hidden files, laid out by case, to edit
//   <key> | bun tools/bench/scripts/pilot-vault.ts seal <dir>     encrypt <dir> (as unsealed) into hidden.enc
import { createCipheriv, createDecipheriv, randomBytes } from 'node:crypto'
import { chmodSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, relative, resolve } from 'node:path'
import { allowedEnv } from './pilot-rules'

export const VAULT = resolve(import.meta.dir, '../pilot/hidden.enc')

/** The key, from this process's standard input: a pipe, never a terminal (it would echo it). */
export function vaultKey(): Buffer {
  if (process.stdin.isTTY) throw new Error('clé du coffre du pilote absente : la passer sur l’entrée standard, depuis le gestionnaire de mots de passe qui la garde')
  const key = Buffer.from(readFileSync(0, 'utf8').trim(), 'hex')
  if (key.length !== 32) throw new Error('l’entrée standard ne porte pas la clé du coffre du pilote (32 octets en hexadécimal)')
  return key
}

/** Every file of the vault, by path relative to the cases folder (`tool-heavy/oracle.py`). */
export function unseal(key: Buffer, vault = VAULT): Map<string, Buffer> {
  const sealed = readFileSync(vault)
  const decipher = createDecipheriv('aes-256-gcm', key, sealed.subarray(0, 12))
  decipher.setAuthTag(sealed.subarray(12, 28))
  const plain = Buffer.concat([decipher.update(sealed.subarray(28)), decipher.final()])
  return new Map(Object.entries(JSON.parse(plain.toString()) as Record<string, string>).map(([k, v]) => [k, Buffer.from(v, 'base64')]))
}

export function seal(key: Buffer, files: Map<string, Buffer>, vault = VAULT) {
  const iv = randomBytes(12)
  const cipher = createCipheriv('aes-256-gcm', key, iv)
  const body = Buffer.from(JSON.stringify(Object.fromEntries([...files].sort().map(([k, v]) => [k, v.toString('base64')]))))
  const sealed = Buffer.concat([cipher.update(body), cipher.final()])
  writeFileSync(vault, Buffer.concat([iv, cipher.getAuthTag(), sealed]))
}

/** The files of one case (`multifile/oracle.py` → `oracle.py`), or of one part of it (`reference`). */
export function caseFiles(files: Map<string, Buffer>, name: string, part = ''): Map<string, Buffer> {
  const prefix = `${name}/${part ? `${part}/` : ''}`
  return new Map([...files].filter(([k]) => k.startsWith(prefix)).map(([k, v]) => [k.slice(prefix.length), v]))
}

export function writeTree(dir: string, files: Map<string, Buffer>) {
  for (const [path, data] of files) {
    mkdirSync(dirname(join(dir, path)), { recursive: true })
    writeFileSync(join(dir, path), data, { mode: 0o600 })
  }
}

/** The cases' validation (`test_cases.py`) against `files`, unsealed by the caller, which holds the key: no other
 * process gets it. One source case at a time is written, to `root` (a private folder, 0700, the caller's: under the
 * campaign it has locked), and removed before the next one; a folder a crash left there is removed first. Python
 * runs isolated (`-I`), with a scratch HOME and the environment `env` (the caller's allowed one), so no profile of
 * the user's runs. */
export function checkCases(files: Map<string, Buffer>, root: string, env: Record<string, string> = allowedEnv(process.env)) {
  const protocol = JSON.parse(readFileSync(resolve(import.meta.dir, '../pilot/protocol.json'), 'utf8')) as { cases: string[]; sharedRepo: Record<string, string> }
  const sources = [...new Set(protocol.cases.map((name) => protocol.sharedRepo[name] ?? name))]
  const script = resolve(import.meta.dir, '../pilot/test_cases.py')
  const outputs: string[] = []
  let ok = true
  rmSync(root, { recursive: true, force: true })
  try {
    for (const source of sources) {
      mkdirSync(join(root, 'home'), { recursive: true, mode: 0o700 })
      chmodSync(root, 0o700)
      writeTree(join(root, 'hidden', source), caseFiles(files, source))
      const run = Bun.spawnSync(['python3', '-I', '-B', script, '--hidden', join(root, 'hidden'), '--case', source], { cwd: root, stdout: 'pipe', stderr: 'pipe',
        env: { ...env, HOME: join(root, 'home'), TMPDIR: root, PYTHONNOUSERSITE: '1' } })
      ok &&= run.exitCode === 0
      outputs.push(new TextDecoder().decode(run.stderr))
      rmSync(root, { recursive: true, force: true })
    }
  } finally { rmSync(root, { recursive: true, force: true }) }
  return { ok, output: outputs.join('\n') }
}

/** Where the standalone check (`pilot-vault.ts check`) writes: one fixed folder, so a crash's leftover is removed by
 * the next check. */
export const STANDALONE_CHECK = join(tmpdir(), `termorcharness-pilot-check-${process.getuid?.() ?? 0}`)

if (import.meta.main) {
  const [command, dir] = process.argv.slice(2)
  if (command === 'check') {
    const { ok, output } = checkCases(unseal(vaultKey()), STANDALONE_CHECK)
    process.stderr.write(output)
    process.exit(ok ? 0 : 1)
  }
  if (!dir || !['seal', 'unseal'].includes(command!)) throw new Error('usage: pilot-vault.ts check | seal <dir> | unseal <dir>')
  const key = vaultKey()
  if (command === 'unseal') writeTree(resolve(dir), unseal(key))
  else {
    const files = new Map<string, Buffer>()
    const walk = (at: string) => {
      for (const entry of readdirSync(at, { withFileTypes: true })) {
        const path = join(at, entry.name)
        if (entry.isDirectory()) walk(path)
        else files.set(relative(resolve(dir), path), readFileSync(path))
      }
    }
    walk(resolve(dir))
    seal(key, files)
  }
}
