// Join only the three sets of archives exercised by the same native workflow.
// No downloaded file is executed by this step. Publication stays separate.
import assert from 'node:assert/strict'
import { copyFileSync, existsSync, lstatSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { assetNames, mergeSums, REPOSITORY, SERVER_TARGET, serverAssetNames, SUMS } from '../../scripts-release'
import { checkWorkspace, devTag } from '../../scripts/dev-version'
import { PROTOCOL_VERSION } from '../../packages/harness-client/src/contract'

export const targets = ['aarch64-apple-darwin', 'x86_64-unknown-linux-gnu', 'x86_64-pc-windows-msvc']
const digest = (file: string) => new Bun.CryptoHasher('sha256').update(readFileSync(file)).digest('hex')
const read = (file: string) => {
  assert(lstatSync(file).isFile(), 'Expected a regular file ' + file)
  return readFileSync(file, 'utf8')
}

type Expected = { version: string, commit: string, workflowSha: string, attempt: string, run: string }

export function assemble(input: string, output: string, expected: Expected) {
  const { version, commit, workflowSha, attempt, run } = expected
  const tag = devTag(version)
  assert.match(commit, /^[a-f0-9]{40}$/)
  assert.match(workflowSha, /^[a-f0-9]{40}$/)
  assert.match(attempt, /^[1-9]\d*$/)
  assert.match(run, /^[1-9]\d*$/)
  const directories = targets.map(t => 'native-release-' + t + '-attempt-' + attempt)
  assert.deepEqual(readdirSync(input).sort(), directories.slice().sort(), 'Incomplete or mixed native runs')
  assert(!existsSync(output), 'Output already exists')
  const temp = mkdtempSync(output + '.partial-')
  const assets: Record<string, string> = {}
  let build: string | undefined
  try {
    for (const [index, target] of targets.entries()) {
      const dir = join(input, directories[index]!)
      assert(lstatSync(dir).isDirectory(), 'Expected a job directory')
      const p = JSON.parse(read(join(dir, 'provenance.json')))
      const smoke = JSON.parse(read(join(dir, 'smoke.json')))
      assert.equal(p.target, target)
      assert.equal(p.local, false, 'Local builds are excluded from release assembly')
      assert.equal(p.tag, tag)
      assert.equal(p.run.id, run)
      assert.equal(p.run.attempt, attempt)
      assert.equal(p.run.workflowSha, workflowSha, 'Workflow revision mismatch')
      for (const subject of [p.orcli, p.orcharness]) {
        assert.equal(subject.repository, REPOSITORY)
        assert.equal(subject.sha, commit)
      }
      assert.equal(p.orcli.rpcDependencySha, commit)
      assert.equal(p.orcli.version, 'orcli ' + version)
      assert.equal(p.orcharness.rpcProtocol, PROTOCOL_VERSION)
      build ??= p.orcharness.build
      assert.equal(p.orcharness.build, build)
      assert(typeof build === 'string' && build.startsWith(version + '+'))
      const suffix = build.slice(version.length + 1)
      assert(suffix.length >= 7 && commit.startsWith(suffix), 'Build does not match the commit')
      const windows = target.includes('windows')
      assert.equal(smoke.result, 'passed')
      assert.equal(smoke.transport, windows ? 'stdio' : 'unix-socket')
      assert.equal(smoke.harnessBuild, build)
      assert.equal(smoke.rpcProtocol, PROTOCOL_VERSION)
      assert.equal(smoke.cliVersion, p.orcli.version)
      assert.deepEqual(smoke.turn, { engine: 'codex', result: 'ORCLI_NATIVE_RELEASE_OK', isError: false })

      const packages = [{ id: 'orcharness', ...assetNames(target) }]
      if (target === SERVER_TARGET) {
        packages.push({ id: 'orcharness-server', ...serverAssetNames(target) })
        assert.equal(smoke.server?.build, build, 'Expected a server that answered as this build')
        assert.equal(smoke.server.rpcProtocol, PROTOCOL_VERSION)
      }
      const packaged = packages.flatMap(({ archive, manifest }) => [archive, manifest])
      const cli = 'orcli-' + target + '.tar.gz'
      const names = [...packaged, cli, ...(windows ? ['install.ps1', 'install.cmd'] : ['install.sh'])]
      const release = join(dir, 'release')
      assert(lstatSync(release).isDirectory(), 'Expected a release directory')
      assert.deepEqual(readdirSync(release).sort(), [...names, SUMS].sort())
      for (const { id, manifest } of packages) {
        const pkg = JSON.parse(read(join(release, manifest)))
        assert.equal(pkg.format, 1)
        assert.equal(pkg.id, id)
        assert.equal(pkg.version, build)
        assert.equal(pkg.target, target)
        assert.equal(pkg.rpcProtocol, PROTOCOL_VERSION)
      }
      const hashes: Record<string, string> = {}
      for (const name of names) {
        const source = join(release, name)
        assert(lstatSync(source).isFile(), 'Expected a regular file ' + source)
        const hash = digest(source)
        assert.equal(p.assets[name], hash, 'Digest mismatch for ' + name)
        if (assets[name]) assert.equal(assets[name], hash, 'Different copies of ' + name)
        else {
          const dest = join(temp, name)
          copyFileSync(source, dest)
          assert.equal(digest(dest), hash, 'Asset changed during copy')
          assets[name] = hash
        }
        hashes[name] = hash
      }
      assert.equal(p.orcli.sha256[cli], hashes[cli])
      for (const name of packaged) assert.equal(p.orcharness.sha256[name], hashes[name])
      assert.equal(read(join(release, SUMS)), mergeSums('', hashes))
    }
    writeFileSync(join(temp, SUMS), mergeSums('', assets))
    renameSync(temp, output)
  } finally {
    rmSync(temp, { force: true, recursive: true })
  }
}

if (import.meta.main) {
  const root = resolve(import.meta.dir, '../..')
  const env = process.env
  const version = checkWorkspace(root, env.GITHUB_REF_TYPE === 'tag' ? env.GITHUB_REF_NAME : undefined)
  const git = Bun.spawnSync(['git', 'rev-parse', 'HEAD'], { cwd: root })
  assert.equal(git.exitCode, 0)
  assemble('native-matrix', 'release', {
    version, commit: git.stdout.toString().trim(), workflowSha: env.GITHUB_WORKFLOW_SHA ?? '',
    run: env.GITHUB_RUN_ID ?? '', attempt: env.GITHUB_RUN_ATTEMPT ?? '',
  })
  console.log('Verified all native assets for ' + devTag(version))
}
