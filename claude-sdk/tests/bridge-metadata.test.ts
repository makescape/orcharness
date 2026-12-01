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
  const metadata = { format: 1, executable, protocolVersion: VERSION, sdkVersion: '0.0.0' }
  expect(checkBridge(metadata, executable, VERSION)).toEqual(metadata as never)
  expect(() => checkBridge({ ...metadata, protocolVersion: 1 }, executable, VERSION)).toThrow('protocole 1')
  expect(() => checkBridge({ ...metadata, executable: 'other' }, executable, VERSION)).toThrow('ne décrit pas')
  expect(() => checkBridge(null, executable, VERSION)).toThrow()
})
