import { afterAll, expect, test } from 'bun:test'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { assetNames, mergeSums, REPOSITORY, SUMS } from '../../scripts-release'
import { PROTOCOL_VERSION } from '../../packages/harness-client/src/contract'
import { assemble, targets } from './native-release-assemble'

const temp = mkdtempSync(join(tmpdir(), 'native-matrix-'))
afterAll(() => rmSync(temp, { recursive: true, force: true }))
const expected = { version: '0.1.19', commit: 'a'.repeat(40), workflowSha: 'c'.repeat(40), attempt: '2', run: '81' }
const build = expected.version + '+aaaaaaa'
const cliVersion = 'orcli ' + expected.version
const rpcProtocol = PROTOCOL_VERSION
const subject = { sha: expected.commit, repository: REPOSITORY }

function matrix() {
  const input = mkdtempSync(join(temp, 'run-'))
  const output = input + '-release'
  const dirs = targets.map(target => {
    const dir = join(input, 'native-release-' + target + '-attempt-2')
    const windows = target.includes('windows')
    const release = join(dir, 'release')
    mkdirSync(release, { recursive: true })
    const assets: Record<string, string> = {}
    function add(name: string, value: string) {
      writeFileSync(join(release, name), value)
      assets[name] = new Bun.CryptoHasher('sha256').update(value).digest('hex')
    }
    const { archive, manifest } = assetNames(target)
    const cli = 'orcli-' + target + '.tar.gz'
    add(archive, target)
    add(manifest, JSON.stringify({ format: 1, id: 'orcharness', target, version: build, rpcProtocol }))
    add(cli, 'cli ' + target)
    for (const name of windows ? ['install.ps1', 'install.cmd'] : ['install.sh']) add(name, 'fixture')
    writeFileSync(join(release, SUMS), mergeSums('', assets))
    writeFileSync(join(dir, 'provenance.json'), JSON.stringify({
      target, local: false, tag: 'v0.1.19', run: { id: '81', attempt: '2', workflowSha: expected.workflowSha }, assets,
      orcli: { ...subject, version: cliVersion, rpcDependencySha: subject.sha, sha256: { [cli]: assets[cli] } },
      orcharness: { ...subject, build, rpcProtocol, sha256: { [archive]: assets[archive], [manifest]: assets[manifest] } },
    }))
    writeFileSync(join(dir, 'smoke.json'), JSON.stringify({
      result: 'passed', harnessBuild: build, cliVersion, rpcProtocol, transport: windows ? 'stdio' : 'unix-socket',
      turn: { engine: 'codex', result: 'ORCLI_NATIVE_RELEASE_OK', isError: false },
    }))
    return dir
  })
  return { input, output, dirs }
}

test('one tag produces one checksum list and one copy of the shared installer', () => {
  const { input, output } = matrix()
  assemble(input, output, expected)
  const sums = readFileSync(join(output, SUMS), 'utf8')
  expect(sums.trim().split('\n')).toHaveLength(12)
  expect(readdirSync(output)).toHaveLength(13)
  expect(sums.match(/  install\.sh\n/g)).toHaveLength(1)
  expect(sums).toContain('  install.cmd\n')
  expect(() => assemble(input, output, expected)).toThrow('already exists')
  expect(readFileSync(join(output, SUMS), 'utf8')).toBe(sums)
})

test('incomplete, local, altered or mismatched jobs leave no release directory', () => {
  for (const reason of ['missing', 'local', 'sha', 'tag', 'run', 'noWorkflow', 'otherWorkflow', 'asset', 'rpc', 'smoke', 'sums']) {
    const { input, output, dirs } = matrix()
    const dir = dirs.at(-1)!
    const file = join(dir, 'provenance.json')
    const p = JSON.parse(readFileSync(file, 'utf8'))
    switch (reason) {
      case 'missing': rmSync(dir, { recursive: true }); break
      case 'asset': writeFileSync(join(dir, 'release', 'install.ps1'), 'altered'); break
      case 'sums': writeFileSync(join(dir, 'release', SUMS), ''); break
      case 'smoke': writeFileSync(join(dir, 'smoke.json'), JSON.stringify({ result: 'failed' })); break
      case 'local': p.local = true; break
      case 'sha': p.orcli.sha = 'b'.repeat(40); break
      case 'rpc': p.orcharness.rpcProtocol++; break
      case 'run': p.run.id = '89'; break
      case 'noWorkflow': delete p.run.workflowSha; break
      case 'otherWorkflow': p.run.workflowSha = expected.commit; break
      case 'tag': p.tag = 'bash-v0.1.19'; break
    }
    if (existsSync(dir)) writeFileSync(file, JSON.stringify(p))
    expect(() => assemble(input, output, expected)).toThrow()
    expect(existsSync(output)).toBe(false)
    expect(readdirSync(temp).filter(name => name.includes('.partial-'))).toEqual([])
  }
})
