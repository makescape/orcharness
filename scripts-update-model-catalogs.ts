// Refresh the public snapshots embedded in the next build. No credentials.
import { createHash } from 'node:crypto'
import { rename, rm, writeFile } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'

const root = new URL('./host/termorcharness-host/src/model_catalog/', import.meta.url)
const sources = [
  { file: 'models-dev.json', url: 'https://models.dev/api.json?type=all' },
  { file: 'openrouter.json', url: 'https://openrouter.ai/api/v1/models' },
]
const maxBytes = 32 * 1024 * 1024
const prepared = await Promise.all(sources.map(async (source) => {
  const response = await fetch(source.url, { headers: { 'User-Agent': 'termorcharness' }, signal: AbortSignal.timeout(30_000) })
  if (!response.ok) throw new Error(`${source.file}: HTTP ${response.status}`)
  const reader = response.body?.getReader()
  if (!reader) throw new Error(`${source.file}: empty response`)
  const chunks: Uint8Array[] = []
  let size = 0
  try {
    while (true) {
      const { done, value } = await reader.read()
      if (done) break
      size += value.length
      if (size > maxBytes) throw new Error(`${source.file}: exceeds 32 MiB`)
      chunks.push(value)
    }
  } finally { await reader.cancel() }
  const bytes = Buffer.concat(chunks)
  const value: unknown = JSON.parse(bytes.toString('utf8'))
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error(`${source.file}: invalid catalog`)
  // Runtime validation and the snapshot tests check the detailed schemas too.
  if (source.file === 'openrouter.json') {
    if (!('data' in value) || !Array.isArray(value.data) || !value.data.length) throw new Error('Empty OpenRouter catalog')
  } else {
    for (const provider of ['openai', 'anthropic', 'openrouter']) {
      if (!(provider in value)) throw new Error(`Missing provider: ${provider}`)
    }
  }
  return { ...source, bytes, sha256: createHash('sha256').update(bytes).digest('hex') }
}))

const snapshot = JSON.stringify({ downloadedAtMs: Date.now(), sources: prepared.map(({ file, url, sha256 }) => ({ file, url, sha256 })) }, null, 2) + '\n'
const files = [...prepared.map(({ file, bytes }) => ({ file, bytes })), { file: 'snapshot.json', bytes: Buffer.from(snapshot) }]
try {
  for (const { file, bytes } of files) await writeFile(new URL(`${file}.${process.pid}.tmp`, root), bytes)
  for (const { file } of files) await rename(new URL(`${file}.${process.pid}.tmp`, root), new URL(file, root))
} finally {
  await Promise.all(files.map(({ file }) => rm(new URL(`${file}.${process.pid}.tmp`, root), { force: true })))
}
for (const { file, bytes } of prepared) console.info(`${fileURLToPath(new URL(file, root))}: ${bytes.length} bytes`)
