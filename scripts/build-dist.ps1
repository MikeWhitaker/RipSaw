$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    $cargoDir = Join-Path $env:USERPROFILE '.cargo\bin'
    if (Test-Path (Join-Path $cargoDir 'cargo.exe')) {
        $env:Path = "$cargoDir;$env:Path"
        $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    }
}
if (-not $cargo) {
    throw 'cargo was not found. Install the Rust MSVC toolchain first.'
}

Push-Location $root
try {
    # Cargo writes progress to stderr. Do not let Windows PowerShell turn that
    # into a terminating error when the script's output is redirected.
    $previousErrorAction = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    & cargo build --release --manifest-path (Join-Path $root 'Cargo.toml')
    $buildExit = $LASTEXITCODE
    $ErrorActionPreference = $previousErrorAction
    if ($buildExit -ne 0) {
        throw "cargo build failed with exit code $buildExit"
    }

    $dist = Join-Path $root 'dist'
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    Copy-Item (Join-Path $root 'target\release\rg_tc.dll') (Join-Path $dist 'rg_tc.wdx64') -Force
    Copy-Item (Join-Path $root 'target\release\UltimateSearch.exe') (Join-Path $dist 'UltimateSearch.exe') -Force
    Copy-Item (Join-Path $root 'crates\ultimate_search\assets\themes\THIRD_PARTY_NOTICES.md') (Join-Path $dist 'THIRD-PARTY-NOTICES.md') -Force

    foreach ($name in 'rg_tc.ini', 'UltimateSearch.ini', 'usercmd-ultimate-search.ini') {
        $target = Join-Path $dist $name
        if (-not (Test-Path $target)) {
            Copy-Item (Join-Path $root "samples\$name") $target
        }
    }

    Write-Host ''
    Write-Host 'Built:'
    Write-Host "  Total Commander plugin: $(Join-Path $dist 'rg_tc.wdx64')"
    Write-Host "  Standalone app:        $(Join-Path $dist 'UltimateSearch.exe')"
    Write-Host "  Theme notices:         $(Join-Path $dist 'THIRD-PARTY-NOTICES.md')"
    Write-Host ''
    Write-Host 'Add the plugin in 64-bit Total Commander:'
    Write-Host '  Configuration -> Options -> Plugins -> Content plugins (.WDX) -> Add'
    Write-Host "  $(Join-Path $dist 'rg_tc.wdx64')"
} finally {
    Pop-Location
}
