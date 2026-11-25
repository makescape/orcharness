// Nightly contract drift (`.github/workflows/contract-drift.yml`): the latest released
// version of one engine against its contract tests. Never changes a pin.
//   bun scripts-contract-drift.ts resolve <codex|claude|opencode>  -> $GITHUB_OUTPUT
//   bun scripts-contract-drift.ts report <codex|claude|opencode>   -> $GITHUB_STEP_SUMMARY
// GITHUB_TOKEN (the workflow's read-only token) only raises the GitHub API rate limit;
// it is sent in a header and never printed.
import { appendFile, readFile } from 'node:fs/promises'

type Engine = 'codex' | 'claude' | 'opencode'
const engines: Record<Engine, { name: string, source: string, constant: string }> = {
  codex: { name: 'Codex', source: 'crates/codeharness-engine-codex/src/release.rs', constant: 'CODEX_VERSION' },
  claude: { name: 'Claude Code', source: 'crates/codeharness-engine-claude/src/lib.rs', constant: 'CLAUDE_VERSION' },
  opencode: { name: 'OpenCode', source: 'crates/codeharness-engine-acp/src/opencode.rs', constant: 'OPENCODE_VERSION' },
}
const semver = /^(\d+)\.(\d+)\.(\d+)$/
const [command, engine, candidate = ''] = process.argv.slice(2) as [string, Engine, string?]
if (!Object.hasOwn(engines, engine) || !['resolve', 'report'].includes(command) ||
  (candidate && (command !== 'resolve' || !semver.test(candidate)))) {
  throw new Error('usage: bun scripts-contract-drift.ts <resolve|report> <codex|claude|opencode> [x.y.z for resolve]')
}

async function pinned(): Promise<string> {
  const { source, constant } = engines[engine]
  const text = await readFile(new URL(source, import.meta.url), 'utf8')
  const version = text.match(new RegExp(`^pub const ${constant}: &str = "(.*)";$`, 'm'))?.[1]
  if (!version || !semver.test(version)) throw new Error(`${constant} unreadable in ${source}`)
  return version
}

function compare(a: string, b: string): number {
  const [x, y] = [a, b].map((v) => v.match(semver)!.slice(1).map(Number))
  for (let i = 0; i < 3; i++) if (x[i] !== y[i]) return x[i] - y[i]
  return 0
}

async function get(url: string, accept: string, maxBytes = 1024 * 1024): Promise<string> {
  const headers: Record<string, string> = { 'User-Agent': 'codeharness-contract-drift', Accept: accept }
  const token = process.env.GITHUB_TOKEN
  if (token && url.startsWith('https://api.github.com/')) headers.Authorization = `Bearer ${token}`
  const response = await fetch(url, { headers, signal: AbortSignal.timeout(30_000) })
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`)
  const body = await response.text()
  if (body.length > maxBytes) throw new Error(`${url}: answer larger than ${maxBytes} bytes`)
  return body
}

type Latest = { version: string, released: string, url: string, sha256: string }

// Codex and OpenCode: the GitHub release the archive comes from (as contracts.yml and
// harness.yml download the pinned one), its date, and GitHub's sha256 of the asset.
async function github(repo: string, tag: RegExp, prefix: string, asset: string): Promise<Latest> {
  const endpoint = candidate ? `tags/${prefix}${candidate}` : 'latest'
  const release = JSON.parse(await get(`https://api.github.com/repos/${repo}/releases/${endpoint}`, 'application/vnd.github+json'))
  const version = String(release.tag_name).match(tag)?.[1]
  if (!version || (candidate && version !== candidate)) throw new Error(`${repo}: unexpected release tag '${release.tag_name}'`)
  const name = asset
  const found = (release.assets as { name: string, browser_download_url: string, digest?: string }[]).find((a) => a.name === name)
  if (!found) throw new Error(`${repo} ${release.tag_name}: no asset ${name}`)
  // No pinned checksum exists for an unvalidated version: GitHub's digest is the only one.
  const sha256 = found.digest?.match(/^sha256:([0-9a-f]{64})$/)?.[1]
  if (!sha256) throw new Error(`${repo} ${release.tag_name}: asset ${name} has no sha256 digest`)
  return { version, released: String(release.published_at ?? ''), url: found.browser_download_url, sha256 }
}

async function releaseToTest(): Promise<Latest> {
  const arm = process.arch === 'arm64'
  if (!arm && process.arch !== 'x64') throw new Error(`unsupported runner architecture: ${process.arch}`)
  switch (engine) {
    case 'codex':
      return github('openai/codex', /^rust-v(\d+\.\d+\.\d+)$/, 'rust-v', `codex-package-${arm ? 'aarch64' : 'x86_64'}-apple-darwin.tar.gz`)
    case 'opencode':
      return github('anomalyco/opencode', /^v(\d+\.\d+\.\d+)$/, 'v', `opencode-darwin-${arm ? 'arm64' : 'x64'}.zip`)
    case 'claude': {
      // The channel the official installer and codeharness-host's maintenance read; the
      // installer verifies its own checksums. The date comes from the npm registry.
      const version = candidate || (await get('https://downloads.claude.ai/claude-code-releases/latest', 'text/plain')).trim()
      if (!semver.test(version)) throw new Error(`Claude Code latest channel: unexpected '${version.slice(0, 40)}'`)
      let released = ''
      try {
        const packument = JSON.parse(await get('https://registry.npmjs.org/@anthropic-ai/claude-code', 'application/json', 64 * 1024 * 1024))
        released = String(packument.time?.[version] ?? '')
      } catch (error) {
        console.warn(`release date unavailable: ${error instanceof Error ? error.message : error}`)
      }
      return { version, released, url: '', sha256: '' }
    }
  }
}

async function output(values: Record<string, string>) {
  const lines = Object.entries(values).map(([key, value]) => {
    if (/[\r\n]/.test(value)) throw new Error(`output ${key} spans lines`)
    return `${key}=${value}\n`
  }).join('')
  const file = process.env.GITHUB_OUTPUT
  if (file) await appendFile(file, lines)
  else process.stdout.write(lines)
}

function age(released: string): string {
  const time = Date.parse(released)
  if (!released || Number.isNaN(time)) return 'date de publication non fournie par le registre'
  const hours = Math.max(0, Math.round((Date.now() - time) / 3_600_000))
  return `publiée le ${new Date(time).toISOString().replace('T', ' ').slice(0, 16)} UTC (il y a ${hours} h)`
}

if (command === 'resolve') {
  const pin = await pinned()
  const last = await releaseToTest()
  const order = compare(last.version, pin)
  console.info(`${engines[engine].name}: pinned ${pin}, candidate ${last.version}, ${age(last.released)}`)
  await output({ pinned: pin, latest: last.version, released: last.released, url: last.url, sha256: last.sha256, run: String(!!candidate || order > 0) })
} else {
  // Everything comes from the workflow's step outputs and outcomes, any of which may be
  // empty when an earlier step failed: say which, never report a pass that did not run.
  const env = (key: string) => process.env[key] ?? ''
  const { name } = engines[engine]
  const [pin, last, released] = [env('PINNED'), env('LATEST'), env('RELEASED')]
  const failed: string[] = []
  let binary = '?'
  const log = await readFile(env('LOG') || '/nonexistent', 'utf8').catch(() => '')
  for (const line of log.split('\n')) {
    const running = line.match(/^\s+Running (\S+) \(/)
    if (running) binary = running[1]
    const test = line.match(/^test (\S+) \.\.\. FAILED$/)
    if (test) failed.push(`${binary} : ${test[1]}`)
  }
  let verdict: string
  if (env('RESOLVE') !== 'success') verdict = '**Inconnu** : la version à tester n’a pas pu être résolue (voir le journal de l’étape).'
  else if (env('RUN') !== 'true') {
    verdict = compare(last, pin) === 0
      ? 'À jour : la dernière version publiée est la version épinglée, contrat non relancé.'
      : `Non relancé : la version épinglée ${pin} est plus récente que la dernière publiée.`
  } else if (env('INSTALL') !== 'success') verdict = `**Échec** : ${name} ${last} n’a pas pu être installé (voir l’étape d’installation) : son paquet ou sa commande ont changé.`
  else if (env('CONTRACT') === 'success') verdict = `**Réussi** : ${name} ${last} passe le contrat, aucun test sauté (CODEHARNESS_CONTRACT_REQUIRED=1).`
  else if (env('CONTRACT') === 'failure') {
    verdict = failed.length
      ? `**Échec** : ${failed.length} test(s) de contrat échouent contre ${name} ${last}.`
      : `**Échec** : cargo test a échoué sans nommer de test (compilation ou panique hors test, voir le journal).`
  } else verdict = '**Non exécuté** : une étape préparatoire a échoué (voir le journal).'
  const run = `${env('GITHUB_SERVER_URL')}/${env('GITHUB_REPOSITORY')}/actions/runs/${env('GITHUB_RUN_ID')}`
  const lines = [
    `### Dérive du contrat ${name}`,
    '',
    '| Épinglée | Version testée si le contrat a tourné | Publication |',
    '| --- | --- | --- |',
    `| ${pin || '?'} | ${last || '?'} | ${last ? age(released) : '?'} |`,
    '',
    verdict,
    ...(failed.length ? ['', 'Tests en échec :', '', ...failed.map((test) => `- \`${test}\``)] : []),
    '',
    `Journal : ${run}. Revalidation : docs/agents/release.md, section « Contract drift ».`,
    '',
  ]
  const file = process.env.GITHUB_STEP_SUMMARY
  if (file) await appendFile(file, lines.join('\n'))
  else process.stdout.write(lines.join('\n'))
}
