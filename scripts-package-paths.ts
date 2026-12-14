import { win32 } from 'node:path'

export function packageBuildFlags(target: string, home: string, env: NodeJS.ProcessEnv): Record<string, string> {
  const msvc = target.endsWith('-windows-msvc')
  const flags = env.CARGO_ENCODED_RUSTFLAGS ?? (
    env.RUSTFLAGS ?? env[`CARGO_TARGET_${target.toUpperCase().replaceAll('-', '_')}_RUSTFLAGS`] ??
    env.CARGO_BUILD_RUSTFLAGS ?? ''
  ).trim().split(/\s+/).join('\x1f')
  const prefixes = new Set([home])
  const nativeHome = win32.normalize(home).replace(/\\+$/, '')
  if (target.includes('-windows-')) {
    // rustc remaps textually. Cargo and native tools can use different separators.
    prefixes.add(nativeHome)
    prefixes.add(nativeHome.replaceAll('\\', '/'))
  }
  const rustFlags = [flags, ...Array.from(prefixes, prefix => `--remap-path-prefix=${prefix}=/build`)]
  const buildEnv: Record<string, string> = {}
  if (!target.includes('-windows-')) {
    // The macOS and Linux packages include Bash. QuickJS is compiled by cc-rs, so
    // rustc's path remapping cannot change its C __FILE__ strings.
    const key = `CFLAGS_${target.replaceAll('-', '_')}`
    let map = `-ffile-prefix-map=${home}=/build`
    if (/[\s'"\\]/.test(home)) {
      buildEnv.CC_SHELL_ESCAPED_FLAGS = '1'
      map = JSON.stringify(map)
    }
    buildEnv[key] = [env[key], map].filter(Boolean).join(' ')
  }
  if (msvc) {
    // Native build scripts invoke cl.exe independently of rustc. _CL_ also reaches
    // CMake builds and keeps a profile directory with spaces in a single argument.
    buildEnv._CL_ = [env._CL_, '/Brepro', `/d1trimfile:"${nativeHome}"`].filter(Boolean).join(' ')
    rustFlags.push('-Clink-arg=/PDBALTPATH:%_PDB%')
  }
  buildEnv.CARGO_ENCODED_RUSTFLAGS = rustFlags.filter(Boolean).join('\x1f')
  return buildEnv
}

export function windowsHomePattern(home: string): RegExp {
  // Match both native paths and paths with separators escaped in command diagnostics.
  const pattern = home.split(/[\\/]+/).map(part => RegExp.escape(part)).join('[\\\\/]+')
  return new RegExp(pattern, 'iu')
}

export function containsBuilderHome(bytes: Buffer, home: string, windowsHome?: RegExp): boolean {
  if (bytes.includes(home)) return true
  if (!windowsHome) return false
  // PE resources and native wide strings can put UTF-16LE at either byte alignment.
  return windowsHome.test(bytes.toString('utf8')) ||
    windowsHome.test(bytes.toString('utf16le')) ||
    windowsHome.test(bytes.subarray(1).toString('utf16le'))
}
