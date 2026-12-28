<#
.SYNOPSIS
    Fetches or checks external runtime dependencies for tinbox (GPL-2.0-only kernels & optional OpenVMM).
.DESCRIPTION
    Windows PowerShell 5.1 compatible helper included in portable tinbox releases.
    Linux guest kernels are NOT bundled inside tinbox and are fetched via `tinbox kernel fetch`
    with Ed25519 signature and SHA-256 verification.
#>
[CmdletBinding()]
param(
    [string]$ManifestUrl = "https://github.com/jaon13/tinbox-kernels/releases/download/kernels-v6.12.123-r1/kernels-manifest.json",
    [string]$PubKey = "",
    [string[]]$Profiles = @("whpx", "openvmm"),
    [switch]$CheckOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = $PSScriptRoot
$ParentDir = Split-Path $ScriptDir -Parent

function Find-TinboxExe {
    $candidates = @(
        (Join-Path $ScriptDir "tinbox.exe"),
        (Join-Path $ParentDir "tinbox.exe"),
        (Join-Path $ParentDir "target\release\tinbox.exe")
    )
    foreach ($c in $candidates) {
        if (Test-Path -LiteralPath $c -PathType Leaf) {
            return (Resolve-Path -LiteralPath $c).Path
        }
    }
    $fromPath = Get-Command "tinbox.exe" -ErrorAction SilentlyContinue
    if ($fromPath) {
        return $fromPath.Source
    }
    throw "Could not locate tinbox.exe (checked script dir, parent dir, target\release, and PATH)."
}

function Find-OpenVmmExe {
    $root = if (Test-Path -LiteralPath (Join-Path $ParentDir "tinbox.exe")) { $ParentDir } else { $ScriptDir }
    $local = Join-Path $root "bin\openvmm.exe"
    if (Test-Path -LiteralPath $local -PathType Leaf) {
        return $local
    }
    $fromPath = Get-Command "openvmm.exe" -ErrorAction SilentlyContinue
    if ($fromPath) {
        return $fromPath.Source
    }
    return $null
}

$TinboxExe = Find-TinboxExe
Write-Host ("Using tinbox: {0}" -f $TinboxExe)

if (-not $CheckOnly) {
    foreach ($profile in $Profiles) {
        if ($profile -notin @("whpx", "openvmm")) {
            throw "Invalid profile '$profile'. Expected 'whpx' or 'openvmm'."
        }
        Write-Host ""
        Write-Host ("=== Fetching external kernel profile: {0} ===" -f $profile)
        $fetchArgs = @("kernel", "fetch", "--manifest", $ManifestUrl, "--profile", $profile)
        if (-not [string]::IsNullOrWhiteSpace($PubKey)) {
            $fetchArgs += @("--pubkey", $PubKey)
        }
        & $TinboxExe @fetchArgs
        if ($LASTEXITCODE -ne 0) {
            throw "tinbox kernel fetch failed for profile '$profile' (exit $LASTEXITCODE)"
        }
    }
}

Write-Host ""
Write-Host "=== External Kernel Status ==="
& $TinboxExe kernel status

Write-Host ""
Write-Host "=== Optional OpenVMM Backend Check ==="
$ovmm = Find-OpenVmmExe
if ($ovmm) {
    Write-Host ("  [OK] openvmm.exe found: {0}" -f $ovmm)
}
else {
    Write-Host "  [OPTIONAL] openvmm.exe not found."
    Write-Host "  To enable '--backend openvmm' (SMP, ttrpc snapshots, VMBus disk), place Microsoft OpenVMM v0.6.0 (MIT)"
    Write-Host "  at 'bin\openvmm.exe' or add it to PATH: https://github.com/microsoft/openvmm/releases"
}
