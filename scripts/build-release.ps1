<#
.SYNOPSIS
    Packages tinbox and tinbox-ui release binaries into a portable Windows ZIP with SHA256SUMS.
.DESCRIPTION
    Windows PowerShell 5.1 compatible. Never includes GPL-2.0-only vmlinux ELF kernels or
    external openvmm.exe binaries in the archive.
#>
[CmdletBinding()]
param(
    [string]$Version = "v0.1.0",
    [switch]$SkipBuild,
    [string]$OutDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = $PSScriptRoot
$RepoRoot = (Resolve-Path (Join-Path $ScriptDir "..")).Path
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RepoRoot "dist"
}

function Write-Utf8NoBomLf {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Content
    )
    $normalized = $Content -replace "`r`n", "`n"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $normalized, $utf8NoBom)
}

function Get-LowerSha256 {
    param([Parameter(Mandatory = $true)][string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

if (-not $SkipBuild) {
    Push-Location -LiteralPath $RepoRoot
    try {
        & cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release --workspace failed (exit $LASTEXITCODE)"
        }
    }
    finally {
        Pop-Location
    }
}

$TinboxExe = Join-Path $RepoRoot "target\release\tinbox.exe"
$TinboxUiExe = Join-Path $RepoRoot "target\release\tinbox-ui.exe"
$GuestInit = Join-Path $RepoRoot "artifacts\whpx-ctr-init"
$SetupScript = Join-Path $RepoRoot "scripts\setup-runtime.ps1"
$DocFiles = @("LICENSE", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md", "README.md")

$required = @($TinboxExe, $TinboxUiExe, $GuestInit, $SetupScript)
foreach ($d in $DocFiles) {
    $required += (Join-Path $RepoRoot $d)
}
foreach ($p in $required) {
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) {
        throw "Required release input missing: $p"
    }
}

if (-not (Test-Path -LiteralPath $OutDir)) {
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
}
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path

$PackageName = "tinbox-$Version-x86_64-pc-windows-msvc"
$StageDir = Join-Path $OutDir $PackageName
$ZipPath = Join-Path $OutDir ($PackageName + ".zip")

if (Test-Path -LiteralPath $StageDir) {
    Remove-Item -LiteralPath $StageDir -Recurse -Force
}
if (Test-Path -LiteralPath $ZipPath) {
    Remove-Item -LiteralPath $ZipPath -Force
}

New-Item -ItemType Directory -Path $StageDir, (Join-Path $StageDir "artifacts"), (Join-Path $StageDir "scripts") -Force | Out-Null

Copy-Item -LiteralPath $TinboxExe -Destination (Join-Path $StageDir "tinbox.exe") -Force
Copy-Item -LiteralPath $TinboxUiExe -Destination (Join-Path $StageDir "tinbox-ui.exe") -Force
Copy-Item -LiteralPath $GuestInit -Destination (Join-Path $StageDir "artifacts\whpx-ctr-init") -Force
Copy-Item -LiteralPath $SetupScript -Destination (Join-Path $StageDir "scripts\setup-runtime.ps1") -Force
foreach ($d in $DocFiles) {
    Copy-Item -LiteralPath (Join-Path $RepoRoot $d) -Destination (Join-Path $StageDir $d) -Force
}

Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -CompressionLevel Optimal -Force

$zipSha = Get-LowerSha256 -Path $ZipPath
$cliSha = Get-LowerSha256 -Path $TinboxExe
$uiSha = Get-LowerSha256 -Path $TinboxUiExe
$initSha = Get-LowerSha256 -Path $GuestInit

$sumsLines = @(
    ("$zipSha  " + (Split-Path $ZipPath -Leaf)),
    ("$cliSha  tinbox.exe"),
    ("$uiSha  tinbox-ui.exe"),
    ("$initSha  artifacts/whpx-ctr-init")
)
$SumsPath = Join-Path $OutDir "SHA256SUMS"
Write-Utf8NoBomLf -Path $SumsPath -Content (($sumsLines -join "`n") + "`n")

$zipBytes = (Get-Item -LiteralPath $ZipPath).Length
Write-Host ""
Write-Host "=== Tinbox Release Package Ready ==="
Write-Host ("  ZIP:        {0} ({1} bytes)" -f $ZipPath, $zipBytes)
Write-Host ("  ZIP SHA256: {0}" -f $zipSha)
Write-Host ("  CLI SHA256: {0}" -f $cliSha)
Write-Host ("  GUI SHA256: {0}" -f $uiSha)
Write-Host ("  INIT SHA256:{0}" -f $initSha)
Write-Host ("  SHA256SUMS: {0}" -f $SumsPath)
