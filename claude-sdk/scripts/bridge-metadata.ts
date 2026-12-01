// The metadata written beside the bridge (`bridge.json`): the protocol it speaks, which the host
// reads to choose a bridge without running one (`sdk.rs`, `choose`). Shared by the build and
// the package, which refuses a bridge of another protocol than the harness's.
export const METADATA = 'bridge.json'

export interface BridgeMetadata {
  format: 1
  executable: string
  protocolVersion: number
  sdkVersion: string
}

/** `PROTOCOL_VERSION` as `crates/termorcharness-engine-claude/src/sdk.rs` declares it. */
export function rustProtocol(sdkRs: string): number {
  const found = /pub const PROTOCOL_VERSION: u64 = (\d+);/.exec(sdkRs)?.[1]
  if (!found) throw new Error('PROTOCOL_VERSION introuvable dans sdk.rs')
  return Number(found)
}

/** The metadata of a bridge the harness of protocol `expected` can use, or why not. */
export function checkBridge(metadata: unknown, executable: string, expected: number): BridgeMetadata {
  const read = metadata as Partial<BridgeMetadata> | null
  if (!read || read.executable !== executable) {
    throw new Error(`${METADATA} ne décrit pas ${executable} : reconstruis le pont (cd claude-sdk && bun run build)`)
  }
  if (read.protocolVersion !== expected) {
    throw new Error(`le pont Claude SDK parle le protocole ${read.protocolVersion}, le harnais le ${expected} : reconstruis-le (cd claude-sdk && bun run build)`)
  }
  return read as BridgeMetadata
}
