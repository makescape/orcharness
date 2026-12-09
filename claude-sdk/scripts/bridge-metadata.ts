// The metadata written beside the bridge (`bridge.json`): the protocol it speaks and the sha256
// of the binary it describes, which the host reads to choose a bridge without running one
// (`sdk.rs`, `choose`): metadata beside another build's binary describes nothing. Shared by the
// build and the package, which refuses a bridge of another protocol than the harness's, and
// metadata that `manifest.json` (which pins the binary by hash) contradicts.
export const METADATA = 'bridge.json'

export interface BridgeMetadata {
  format: 1
  executable: string
  protocolVersion: number
  sdkVersion: string
  sha256: string
}

/** `PROTOCOL_VERSION` as `crates/termorcharness-engine-claude/src/sdk.rs` declares it. */
export function rustProtocol(sdkRs: string): number {
  const found = /pub const PROTOCOL_VERSION: u64 = (\d+);/.exec(sdkRs)?.[1]
  if (!found) throw new Error('PROTOCOL_VERSION not found in sdk.rs')
  return Number(found)
}

/** What `manifest.json` says of the bridge it pins by hash. */
export interface BridgeManifest {
  executable: string
  sha256: string
  protocolVersion?: number
}

/** The metadata of a bridge the harness of protocol `expected` can use, or why not. */
export function checkBridge(metadata: unknown, manifest: BridgeManifest, expected: number): BridgeMetadata {
  const read = metadata as Partial<BridgeMetadata> | null
  const { executable } = manifest
  if (!read || read.executable !== executable) {
    throw new Error(`${METADATA} does not describe ${executable}: rebuild the bridge (cd claude-sdk && bun run build)`)
  }
  // Two files of two builds: the hash checked is the manifest's, so its protocol must be this one.
  if (manifest.protocolVersion !== read.protocolVersion) {
    throw new Error(`manifest.json says protocol ${manifest.protocolVersion}, ${METADATA} says ${read.protocolVersion}: rebuild the bridge (cd claude-sdk && bun run build)`)
  }
  if (read.sha256 !== manifest.sha256) {
    throw new Error(`${METADATA} describes another binary than the one of manifest.json: rebuild the bridge (cd claude-sdk && bun run build)`)
  }
  if (read.protocolVersion !== expected) {
    throw new Error(`the Claude SDK bridge speaks protocol ${read.protocolVersion}, the harness ${expected}: rebuild it (cd claude-sdk && bun run build)`)
  }
  return read as BridgeMetadata
}
