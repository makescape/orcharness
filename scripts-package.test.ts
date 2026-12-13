import { expect, test } from 'bun:test'
import { containsBuilderHome, packageBuildFlags, windowsHomePattern } from './scripts-package-paths'

const windows = 'x86_64-pc-windows-msvc'
const home = 'X:\\Fixture\\Builder Profile'
const forwardHome = 'X:/Fixture/Builder Profile'
const encoded = '\x1f'

test('Windows packaging extends the Rust, native compiler and linker flags', () => {
  const rustFlags = ['-Ctarget-feature=+crt-static', '--remap-path-prefix=X:\\Other Profile=/other']
  const env = packageBuildFlags(windows, home, {
    CARGO_ENCODED_RUSTFLAGS: rustFlags.join(encoded),
    RUSTFLAGS: '-Copt-level=1',
    _CL_: '/guard:cf',
  })
  expect(env.CARGO_ENCODED_RUSTFLAGS.split(encoded)).toEqual([
    ...rustFlags,
    `--remap-path-prefix=${home}=/build`,
    `--remap-path-prefix=${forwardHome}=/build`,
    '-Clink-arg=/PDBALTPATH:%_PDB%',
  ])
  expect(env._CL_).toBe(`/guard:cf /Brepro /d1trimfile:"${home}"`)
})

test('packaging uses the explicit Rust flag source in Cargo precedence order', () => {
  const targetFlags = 'CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS'
  const env = { RUSTFLAGS: ' -C opt-level=1  ', [targetFlags]: '-Copt-level=2', CARGO_BUILD_RUSTFLAGS: '-Copt-level=3' }
  const flags = (vars: NodeJS.ProcessEnv) => packageBuildFlags(windows, home, vars).CARGO_ENCODED_RUSTFLAGS.split(encoded)
  expect(flags({ ...env, CARGO_ENCODED_RUSTFLAGS: '' })[0]).toBe(`--remap-path-prefix=${home}=/build`)
  expect(flags(env).slice(0, 2)).toEqual(['-C', 'opt-level=1'])
  expect(flags({ [targetFlags]: env[targetFlags], CARGO_BUILD_RUSTFLAGS: env.CARGO_BUILD_RUSTFLAGS })[0]).toBe('-Copt-level=2')
  expect(flags({ CARGO_BUILD_RUSTFLAGS: env.CARGO_BUILD_RUSTFLAGS })[0]).toBe('-Copt-level=3')
})

test.each(['aarch64-apple-darwin', 'x86_64-unknown-linux-gnu'])('packaging on %s keeps the Unix build settings', target => {
  expect(packageBuildFlags(target, '/home/builder', { RUSTFLAGS: '-C opt-level=2', _CL_: '/guard:cf' })).toEqual({
    CARGO_ENCODED_RUSTFLAGS: ['-C', 'opt-level=2', '--remap-path-prefix=/home/builder=/build'].join(encoded),
    ...(target.includes('-linux-') ? { CFLAGS_x86_64_unknown_linux_gnu: '-ffile-prefix-map=/home/builder=/build' } : {}),
  })
  expect(containsBuilderHome(Buffer.from('/home/builder/test'), '/home/builder')).toBe(true)
})

test('Linux packaging remaps QuickJS C sources without losing target flags or splitting the home', () => {
  const env = packageBuildFlags('aarch64-unknown-linux-gnu', '/srv/Build User', {
    CFLAGS: '-fPIC',
    CFLAGS_aarch64_unknown_linux_gnu: '-g0',
  })
  expect(env.CC_SHELL_ESCAPED_FLAGS).toBe('1')
  expect(env.CFLAGS_aarch64_unknown_linux_gnu).toBe('-g0 "-ffile-prefix-map=/srv/Build User=/build"')
  expect(env.CFLAGS).toBeUndefined()
})

test('the Windows gate detects the home in narrow and wide strings with either separator', () => {
  const pattern = windowsHomePattern(home)
  const privateBytes = [
    Buffer.from(home),
    Buffer.from(forwardHome.toUpperCase()),
    Buffer.from(home, 'utf16le'),
    Buffer.concat([Buffer.of(0xff), Buffer.from(forwardHome, 'utf16le')]),
  ]
  for (const bytes of privateBytes) expect(containsBuilderHome(bytes, home, pattern)).toBe(true)
  expect(containsBuilderHome(Buffer.from('/build/dependency.c'), home, pattern)).toBe(false)
  expect(pattern.test(JSON.stringify(home))).toBe(true)
})
