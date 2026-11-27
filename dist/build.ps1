[CmdletBinding()]
param(
    [switch]$DebugBuild,
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'

# Paths
$root = Split-Path $PSScriptRoot -Parent
$target = Join-Path $root 'target'
$manifest = Join-Path $root 'Cargo.toml'

# Build configuration
$build = @(
    'build'
    '--locked'
    '--manifest-path', $manifest
    '--target-dir', $target
    '-p', 'vpci-cli'
    '-p', 'vpci-gui'
)

if (-not $DebugBuild) {
    $build += '--release'
}

if ($Offline) {
    $build += '--offline'
}

# Build
& cargo @build

if ($LASTEXITCODE -ne 0) {
    throw "vPCI build failed ($LASTEXITCODE)."
}

# Deploy
if ($DebugBuild) {
    $out = Join-Path $target 'debug'
    $template = Join-Path $out 'profiles/template'
    $src = Join-Path $PSScriptRoot 'profiles/template/device.toml'
    $dst = Join-Path $template 'device.toml'

    New-Item -ItemType Directory -Path $template -Force | Out-Null

    # Preserve existing device configuration
    if (-not (Test-Path -LiteralPath $dst)) {
        Copy-Item -LiteralPath $src -Destination $dst
    }
} else {
    $out = $PSScriptRoot
    $release = Join-Path $target 'release'

    foreach ($file in 'vpci.exe', 'vpci-gui.exe') {
        $src = Join-Path $release $file

        Copy-Item -LiteralPath $src -Destination $out -Force
    }
}

Write-Output $out