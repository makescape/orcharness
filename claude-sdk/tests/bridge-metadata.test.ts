import { expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { checkBridge, rustProtocol } from '../scripts/bridge-metadata'
import { VERSION } from '../src/protocol'

const sdkRs = readFileSync(join(import.meta.dir, '../../crates/termorcharness-engine-claude/src/sdk.rs'), 'utf8')

test('the bridge speaks the protocol the harness expects', () => {
  expect(rustProtocol(sdkRs)).toBe(VERSION)
})

test('a bridge of another protocol, or metadata of another file, is refused', () => {
  const executable = 'termorcharness-claude-sdk'
  const metadata = { format: 1, executable, protocolVersion: VERSION, sdkVersion: '0.0.0', sha256: 'a' }
  const manifest = { executable, protocolVersion: VERSION, sha256: 'a' }
  expect(checkBridge(metadata, manifest, VERSION)).toEqual(metadata as never)
  expect(() => checkBridge({ ...metadata, protocolVersion: 1 }, { ...manifest, protocolVersion: 1 }, VERSION)).toThrow('protocole 1')
  expect(() => checkBridge({ ...metadata, executable: 'other' }, manifest, VERSION)).toThrow('ne décrit pas')
  expect(() => checkBridge(null, manifest, VERSION)).toThrow()
})

test('an older binary pinned by its manifest is refused even beside metadata of this protocol', () => {
  const executable = 'termorcharness-claude-sdk'
  const metadata = { format: 1, executable, protocolVersion: VERSION, sdkVersion: '0.0.0', sha256: 'a' }
  expect(() => checkBridge(metadata, { executable, protocolVersion: 1, sha256: 'a' }, VERSION)).toThrow('manifest.json dit le protocole 1')
  expect(() => checkBridge(metadata, { executable, sha256: 'a' }, VERSION)).toThrow('manifest.json')
})

test('metadata of another binary than the one the manifest pins is refused', () => {
  const executable = 'termorcharness-claude-sdk'
  const metadata = { format: 1, executable, protocolVersion: VERSION, sdkVersion: '0.0.0', sha256: 'new' }
  const manifest = { executable, protocolVersion: VERSION, sha256: 'old' }
  expect(() => checkBridge(metadata, manifest, VERSION)).toThrow('un autre binaire')
  const { sha256: _, ...unbound } = metadata
  expect(() => checkBridge(unbound, manifest, VERSION)).toThrow('un autre binaire')
})
