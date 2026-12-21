<#
.SYNOPSIS
  Builds orcli and the orcharness-kernel daemon from local checkouts and installs both, so that
  `orcli` starts the app from any terminal.

.DESCRIPTION
  Installs, under the orcli folder (%LOCALAPPDATA%\orcli unless ORCLI_HOME or -OrcliHome):
    bin\orcli.exe                         the app
    harness\<version>+<commit>-local\       a harness package: harness.json and bin\orcharness-kerneld.exe
    harness\current                         the name of that package
  and adds bin\ to the user's PATH. Run it again after a change to rebuild and replace.

.PARAMETER Harness
  The orcharness checkout to build the daemon from. Default: the workspace containing orcli.
.PARAMETER DebugBuild
  Build both in the dev profile: faster to compile, slower to run.
.PARAMETER SkipHarness
  Only rebuild and install orcli; keep the installed harness (refused if its RPC protocol differs).
.PARAMETER NoPath
  Do not touch the user's PATH.
#>
param(
    [string]$Harness,
    [string]$OrcliHome,
    [switch]$DebugBuild,
    [switch]$SkipHarness,
    [switch]$NoPath,
    [Alias("h")] [switch]$Help
)

$ErrorActionPreference = 'Stop'
$utf8 = New-Object System.Text.UTF8Encoding $false

function T([string]$english, [string]$french) {
    if ($env:ORCLI_LANG -ceq 'fr') { return $french }
    return $english
}

if ($Help) {
    $english = @'
Install orcli and its harness from local checkouts on Windows.
  install.cmd [-Harness <folder>] [-OrcliHome <folder>] [-DebugBuild] [-SkipHarness] [-NoPath]
  -Harness <folder>     Checkout of orcharness (default: ../..).
  -OrcliHome <folder>   Installation folder (also ORCLI_HOME).
  -DebugBuild           Use debug binaries.
  -SkipHarness          Keep the active harness and check its RPC protocol.
  -NoPath               Keep the user and terminal PATH.
'@
    $french = @'
Installe orcli et son harness à partir de dépôts locaux sous Windows.
  install.cmd [-Harness <dossier>] [-OrcliHome <dossier>] [-DebugBuild] [-SkipHarness] [-NoPath]
  -Harness <dossier>    Dépôt orcharness (par défaut : ../..).
  -OrcliHome <dossier>  Dossier d’installation (aussi ORCLI_HOME).
  -DebugBuild           Utilise les binaires de débogage.
  -SkipHarness          Garde le harness actif et vérifie son protocole RPC.
  -NoPath               Conserve le PATH de l’utilisateur et du terminal.
'@
    Write-Output (T $english $french)
    return
}

function Add-PathEntry([string]$path, [string]$entry) {
    $entries = @($path.Split(';') | Where-Object { $_ })
    if ($entries -contains $entry) { return $path }
    return ($entries + $entry) -join ';'
}

function Write-Step([string]$text) {
    Write-Host "==> $text" -ForegroundColor Yellow
}

# Use the artifact Cargo actually produced, including a custom target directory.
function Build-Program([string]$dir, [string]$package, [string]$name) {
    $previousEncoding = [Console]::OutputEncoding
    Push-Location -LiteralPath $dir
    try {
        # Cargo writes UTF-8 paths, even when Windows PowerShell uses an OEM code page.
        [Console]::OutputEncoding = $utf8
        $paths = @(& cargo @buildArgs -p $package --bin $name --message-format=json-render-diagnostics |
            ForEach-Object {
                if ($_ -cmatch '"executable"\s*:\s*"') {
                    $record = $_ | ConvertFrom-Json
                    if ($record.reason -ceq 'compiler-artifact' -and $record.target.name -ceq $name) {
                        $record.executable
                    }
                }
            })
        if ($LASTEXITCODE -ne 0) { throw (T "cargo build failed for $name in $dir" "La compilation de $name a échoué dans $dir") }
        if ($paths.Count -ne 1 -or -not [IO.Path]::IsPathRooted($paths[0]) -or
            [IO.Path]::GetFileName($paths[0]) -cne "$name.exe" -or -not (Test-Path -LiteralPath $paths[0] -PathType Leaf)) {
            throw (T "Cargo did not report one executable for $name" "Cargo n’a pas indiqué un exécutable unique pour $name")
        }
        return $paths[0]
    } finally {
        [Console]::OutputEncoding = $previousEncoding
        Pop-Location
    }
}

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
if (-not $OrcliHome) {
    if ($env:ORCLI_HOME) { $OrcliHome = $env:ORCLI_HOME } else { $OrcliHome = Join-Path $env:LOCALAPPDATA 'orcli' }
}
$binDir = Join-Path $OrcliHome 'bin'
$flavor = 'release'
$buildArgs = @('build', '--locked', '--release')
if ($DebugBuild) {
    $flavor = 'debug'
    $buildArgs = @('build', '--locked')
}
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw (T 'cargo was not found. Install Rust (https://rustup.rs) and rerun the installer.' 'cargo est introuvable. Installe Rust (https://rustup.rs) puis relance ce script.')
}

Write-Step (T "Compiling orcli ($flavor)" "Compilation de orcli ($flavor)")
# Put in place last: the new orcli first checks the harness it will run, and a refusal
# keeps the installed pair as it was.
$cli = Build-Program $root 'orcli' 'orcli'

$candidate = & $cli --version
if ($LASTEXITCODE -ne 0) { throw (T 'Could not read the orcli version.' 'Version de orcli illisible.') }

if (-not $SkipHarness) {
    if (-not $Harness) { $Harness = $root }
    if (-not (Test-Path (Join-Path $Harness 'Cargo.toml'))) {
        throw (T "Orcharness checkout not found in $Harness. Give -Harness <folder>." "Dépôt orcharness introuvable dans $Harness. Donne -Harness <dossier>.")
    }
    $Harness = (Resolve-Path $Harness).Path

    # The package says what it is: the workspace version, the commit, and the RPC protocol of the source.
    $manifestToml = Get-Content -Raw (Join-Path $Harness 'Cargo.toml')
    if ($manifestToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') { throw (T 'Could not read the Orcharness workspace version' 'Version du workspace orcharness illisible') }
    $version = $Matches[1]
    if ($candidate -cne "orcli $version") {
        throw (T "The harness checkout must match $candidate." "Le dépôt du harness doit correspondre à $candidate.")
    }
    $rpcSource = Get-Content -Raw (Join-Path $Harness 'rpc\src\lib.rs')
    if ($rpcSource -notmatch 'PROTOCOL_VERSION:\s*u32\s*=\s*(\d+)') { throw (T 'Could not read the Orcharness RPC protocol' 'Protocole RPC de orcharness illisible') }
    $protocol = [int]$Matches[1]
    $commit = (& git -C $Harness rev-parse --verify HEAD)
    if ($LASTEXITCODE -ne 0 -or $commit -cnotmatch '^[0-9a-f]{40}$') {
        $commit = 'inconnu'
    } else {
        $commit = $commit.Substring(0, 7)
        $changes = (& git -C $Harness status --porcelain --untracked-files=normal)
        if ($LASTEXITCODE -ne 0) { throw (T "Cannot check the workspace" "Impossible de vérifier le dépôt") }
        if ($changes) { $commit = "$commit.dirty" }
    }
    $build = "$version+$commit"
    # Baked into the daemon, so that it reports the build its manifest names.
    $env:ORCHARNESS_KERNEL_BUILD_ID = $build

    Write-Step (T "Compiling orcharness-kerneld ($flavor) from $Harness" "Compilation de orcharness-kerneld ($flavor) depuis $Harness")
    $daemon = Build-Program $Harness 'orcharness-kernel-host' 'orcharness-kerneld'

    # Staged beside the packages, checked by the new orcli, then put in place.
    $staging = Join-Path $OrcliHome "harness\.staging.$([Guid]::NewGuid())"
    try {
        New-Item -ItemType Directory -Force (Join-Path $staging 'bin') | Out-Null
        Copy-Item -LiteralPath $daemon -Destination (Join-Path $staging 'bin\orcharness-kerneld.exe')

        # The Claude engine needs its bridge beside the daemon; it is built apart, with Bun.
        $sdkManifest = Join-Path $Harness 'kernel\claude-sdk\dist\manifest.json'
        if (Test-Path -LiteralPath $sdkManifest) {
            $sdk = Get-Content -LiteralPath $sdkManifest -Raw | ConvertFrom-Json
            $target = (& rustc -vV | Select-String '^host: (.+)$').Matches.Groups[1].Value
            if (-not $target -or $sdk.target -cne $target -or $sdk.harnessVersion -cne $version -or
                $sdk.executable -cne 'orcharness-kernel-claude-sdk.exe') {
                throw (T "Claude SDK manifest does not match $version on $target. Run bun run build in kernel/claude-sdk." "Le manifeste du pont Claude SDK ne correspond pas à $version sur $target. Relance bun run build dans kernel/claude-sdk.")
            }
            Copy-Item -LiteralPath (Join-Path $Harness 'kernel\claude-sdk\dist\orcharness-kernel-claude-sdk.exe') -Destination (Join-Path $staging 'bin\orcharness-kernel-claude-sdk.exe')
            # The daemon takes a bridge only with its bridge.json beside it, naming it and its sha256.
            Copy-Item -LiteralPath (Join-Path $Harness 'kernel\claude-sdk\dist\bridge.json') -Destination (Join-Path $staging 'bin\bridge.json')
            $bridge = Get-Content -Raw (Join-Path $staging 'bin\bridge.json') | ConvertFrom-Json
            $digest = (Get-FileHash -Algorithm SHA256 (Join-Path $staging 'bin\orcharness-kernel-claude-sdk.exe')).Hash.ToLowerInvariant()
            if ($sdk.sha256 -cne $digest -or $bridge.executable -cne 'orcharness-kernel-claude-sdk.exe' -or $bridge.sha256 -cne $digest) {
                throw (T "bridge.json in $Harness\kernel\claude-sdk\dist does not match the bridge. Run bun run build in claude-sdk." "Le bridge.json de $Harness\kernel\claude-sdk\dist ne correspond pas au pont. Relance bun run build dans claude-sdk.")
            }
        } else {
            Write-Host (T "    Claude SDK bridge missing. Claude cannot start. In $Harness\kernel\claude-sdk, run bun install, then bun run build. Rerun this script." "    Pont Claude SDK absent. Claude ne pourra pas démarrer. Dans $Harness\kernel\claude-sdk, lance bun install, puis bun run build. Relance ce script.") -ForegroundColor DarkGray
        }

        $manifest = [ordered]@{
            format      = 1
            id          = 'orcharness'
            name        = 'Orcharness'
            version     = $build
            launch      = [ordered]@{ protocol = 1; program = 'bin/orcharness-kerneld.exe'; args = @('--stdio') }
            rpcProtocol = $protocol
        }
        # Without a byte order mark: orcli reads these two files as plain UTF-8.
        [System.IO.File]::WriteAllText((Join-Path $staging 'harness.json'), ($manifest | ConvertTo-Json -Depth 4) + "`n", $utf8)

        Write-Step (T "Checking and installing harness $build" "Vérification et installation du harness $build")
        & $cli __install-local $OrcliHome kernel $staging
        if ($LASTEXITCODE -ne 0) {
            throw (T "Could not replace the installed pair. The previous installation remains in place." "Le candidat harness est refusé par ce orcli. L’installation précédente reste en place.")
        }
    } finally {
        if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
    }
} else {
    & $cli __install-local $OrcliHome cli
    if ($LASTEXITCODE -ne 0) {
        throw (T "Could not replace orcli. The previous installation remains in place." "Le harness installé est refusé par ce orcli. L’installation précédente reste en place.")
    }
}

if (-not $NoPath) {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $updatedPath = Add-PathEntry $userPath $binDir
    if ($updatedPath -ne $userPath) {
        Write-Step (T "Adding $binDir to the user's PATH" "Ajout de $binDir au PATH de l’utilisateur")
        [Environment]::SetEnvironmentVariable('Path', $updatedPath, 'User')
    }
    # This terminal too, without waiting for a new one.
    $env:Path = Add-PathEntry $env:Path $binDir
}

$installed = & (Join-Path $binDir 'orcli.exe') --version
Write-Host ''
Write-Host (T "$installed installed in $binDir" "$installed installé dans $binDir") -ForegroundColor Green
if ($NoPath) {
    Write-Host (T "Run it with $(Join-Path $binDir 'orcli.exe')" "Lance-le avec $(Join-Path $binDir 'orcli.exe')")
} else {
    Write-Host (T 'Run orcli in a new terminal if this one cannot find it yet.' 'Lance orcli dans un nouveau terminal si la commande est encore inconnue ici.')
}
