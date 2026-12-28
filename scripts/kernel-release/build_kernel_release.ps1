<#
.SYNOPSIS
    Reproducible kernel release packager & Ed25519 signer for tinbox external GPL-2.0-only kernels.
.DESCRIPTION
    Reads prebuilt vmlinux-engine.elf (WHPX) and vmlinux-openvmm.elf (OpenVMM), verifies ELF64 x86_64
    headers and SHA-256 digests, emits SHA256SUMS, kernels-manifest.json, kernels-manifest.json.sig,
    and release-public-key.hex using sign_release.py (pure-stdlib RFC 8032 Ed25519).
    Windows PowerShell 5.1 compatible.
#>
[CmdletBinding()]
param(
    [string]$ReleaseTag = "kernels-v6.12.123-r1",
    [string]$BaseUrl = "https://github.com/jaon13/tinbox-kernels/releases/download/kernels-v6.12.123-r1",
    [string]$OutDir = "",
    [string]$WhpxElf = "",
    [string]$WhpxConfig = "",
    [string]$OpenVmmElf = "",
    [string]$OpenVmmConfig = "",
    [string]$KernelInfo = "",
    [string]$PrivateKeyPath = "",
    [switch]$GenerateDevKey,
    [switch]$CopyElfs,
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = $PSScriptRoot
$RepoRoot = (Resolve-Path (Join-Path $ScriptDir "..\..")).Path
$SignScript = Join-Path $ScriptDir "sign_release.py"

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $RepoRoot "dist\kernels-v6.12.123-r1"
}
if ([string]::IsNullOrWhiteSpace($WhpxElf)) {
    $WhpxElf = Join-Path $RepoRoot "artifacts\vmlinux-engine-v1.elf"
}
if ([string]::IsNullOrWhiteSpace($WhpxConfig)) {
    $WhpxConfig = Join-Path $RepoRoot "artifacts\engine-v1.config"
}
if ([string]::IsNullOrWhiteSpace($OpenVmmElf)) {
    $OpenVmmElf = Join-Path $RepoRoot "artifacts\vmlinux-openvmm-v1.elf"
}
if ([string]::IsNullOrWhiteSpace($OpenVmmConfig)) {
    $OpenVmmConfig = Join-Path $RepoRoot "artifacts\openvmm-v1.config"
}
if ([string]::IsNullOrWhiteSpace($KernelInfo)) {
    $KernelInfo = Join-Path $RepoRoot "artifacts\kernel_v1_info.json"
}

function Assert-Elf64X8664 {
    param([Parameter(Mandatory = $true)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Kernel file not found: $Path"
    }
    $fs = [System.IO.File]::OpenRead($Path)
    try {
        if ($fs.Length -lt 64) {
            throw "File too small ($($fs.Length) bytes) to be ELF64: $Path"
        }
        $hdr = New-Object byte[] 64
        $read = $fs.Read($hdr, 0, 64)
        if ($read -lt 64) {
            throw "Short read while reading ELF header: $Path"
        }
    }
    finally {
        $fs.Dispose()
    }
    $isElf = ($hdr[0] -eq 0x7F -and $hdr[1] -eq 0x45 -and $hdr[2] -eq 0x4C -and $hdr[3] -eq 0x46)
    $isClass64 = ($hdr[4] -eq 2)
    $isLittleEndian = ($hdr[5] -eq 1)
    $eType = [System.BitConverter]::ToUInt16($hdr, 16)
    $eMachine = [System.BitConverter]::ToUInt16($hdr, 18)
    if (-not ($isElf -and $isClass64 -and $isLittleEndian -and $eMachine -eq 62)) {
        throw "Invalid ELF64 LE x86_64 header in $Path (class=$($hdr[4]), data=$($hdr[5]), e_type=$eType, e_machine=$eMachine)"
    }
    Write-Host ("[ELF OK] {0} (ELF64 LE EM_X86_64, e_type={1})" -f (Split-Path $Path -Leaf), $eType)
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

# 1. Verify required files & ELF headers
foreach ($p in @($SignScript, $WhpxElf, $WhpxConfig, $OpenVmmElf, $OpenVmmConfig, $KernelInfo)) {
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) {
        throw "Required file missing: $p"
    }
}

Assert-Elf64X8664 -Path $WhpxElf
Assert-Elf64X8664 -Path $OpenVmmElf

$py = Get-Command python -ErrorAction SilentlyContinue
if (-not $py) {
    throw "python executable not found in PATH"
}

# 2. Ensure output directory
if (-not (Test-Path -LiteralPath $OutDir)) {
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
}
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path

# 3. Compute SHA-256 sums and cross-check against kernel_info.json
$whpxSha = Get-LowerSha256 -Path $WhpxElf
$whpxCfgSha = Get-LowerSha256 -Path $WhpxConfig
$ovmmSha = Get-LowerSha256 -Path $OpenVmmElf
$ovmmCfgSha = Get-LowerSha256 -Path $OpenVmmConfig

$info = Get-Content -LiteralPath $KernelInfo -Raw -Encoding UTF8 | ConvertFrom-Json
if ($null -ne $info.PSObject.Properties["artifacts"]) {
    if ($whpxSha -ne $info.artifacts.whpx.sha256.ToLowerInvariant()) {
        throw "vmlinux-engine-v1.elf SHA-256 mismatch vs kernel_v1_info.json: $whpxSha != $($info.artifacts.whpx.sha256)"
    }
    if ($whpxCfgSha -ne $info.artifacts.whpx.config_sha256.ToLowerInvariant()) {
        throw "engine-v1.config SHA-256 mismatch vs kernel_v1_info.json: $whpxCfgSha != $($info.artifacts.whpx.config_sha256)"
    }
    if ($ovmmSha -ne $info.artifacts.openvmm.sha256.ToLowerInvariant()) {
        throw "vmlinux-openvmm-v1.elf SHA-256 mismatch vs kernel_v1_info.json: $ovmmSha != $($info.artifacts.openvmm.sha256)"
    }
    if ($ovmmCfgSha -ne $info.artifacts.openvmm.config_sha256.ToLowerInvariant()) {
        throw "openvmm-v1.config SHA-256 mismatch vs kernel_v1_info.json: $ovmmCfgSha != $($info.artifacts.openvmm.config_sha256)"
    }
}
else {
    if ($ovmmSha -ne $info.vmlinux_sha256.ToLowerInvariant()) {
        throw "vmlinux-openvmm.elf SHA-256 mismatch vs kernel_info.json: $ovmmSha != $($info.vmlinux_sha256)"
    }
    if ($ovmmCfgSha -ne $info.config_sha256.ToLowerInvariant()) {
        throw "openvmm.config SHA-256 mismatch vs kernel_info.json: $ovmmCfgSha != $($info.config_sha256)"
    }
    if ($whpxCfgSha -ne $info.base_config_sha256.ToLowerInvariant()) {
        throw "engine.config SHA-256 mismatch vs kernel_info.json base_config_sha256: $whpxCfgSha != $($info.base_config_sha256)"
    }
}

$sumsLines = @(
    ("$whpxSha  " + (Split-Path $WhpxElf -Leaf)),
    ("$whpxCfgSha  " + (Split-Path $WhpxConfig -Leaf)),
    ("$ovmmSha  " + (Split-Path $OpenVmmElf -Leaf)),
    ("$ovmmCfgSha  " + (Split-Path $OpenVmmConfig -Leaf))
)
$sumsPath = Join-Path $OutDir "SHA256SUMS"
Write-Utf8NoBomLf -Path $sumsPath -Content (($sumsLines -join "`n") + "`n")
Write-Host "[SHA256SUMS OK] $sumsPath"

if ($CopyElfs) {
    Copy-Item -LiteralPath $WhpxElf -Destination (Join-Path $OutDir (Split-Path $WhpxElf -Leaf)) -Force
    Copy-Item -LiteralPath $OpenVmmElf -Destination (Join-Path $OutDir (Split-Path $OpenVmmElf -Leaf)) -Force
    Copy-Item -LiteralPath $WhpxConfig -Destination (Join-Path $OutDir (Split-Path $WhpxConfig -Leaf)) -Force
    Copy-Item -LiteralPath $OpenVmmConfig -Destination (Join-Path $OutDir (Split-Path $OpenVmmConfig -Leaf)) -Force
    Write-Host "[COPY OK] Copied ELFs and configs into $OutDir"
}

# 4. Build canonical kernels-manifest.json
$manifestPath = Join-Path $OutDir "kernels-manifest.json"
& python $SignScript `
    --build-manifest `
    --release-tag $ReleaseTag `
    --base-url $BaseUrl `
    --whpx-elf $WhpxElf `
    --whpx-config $WhpxConfig `
    --openvmm-elf $OpenVmmElf `
    --openvmm-config $OpenVmmConfig `
    --kernel-info $KernelInfo `
    --out $manifestPath
if ($LASTEXITCODE -ne 0) {
    throw "sign_release.py --build-manifest failed (exit $LASTEXITCODE)"
}

# 5. Resolve signing key & public key
$pubPath = Join-Path $OutDir "release-public-key.hex"
$sigPath = Join-Path $OutDir "kernels-manifest.json.sig"
$useEnv = $false

if (-not [string]::IsNullOrWhiteSpace($PrivateKeyPath)) {
    if (-not (Test-Path -LiteralPath $PrivateKeyPath -PathType Leaf)) {
        throw "Private key file not found: $PrivateKeyPath"
    }
    $resolvedPriv = (Resolve-Path -LiteralPath $PrivateKeyPath).Path
    & python $SignScript --derive-pub --priv $resolvedPriv --pub-out $pubPath | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "sign_release.py --derive-pub failed (exit $LASTEXITCODE)"
    }
}
elseif ($GenerateDevKey) {
    $resolvedPriv = Join-Path $OutDir "dev-only-key.priv"
    if ((-not (Test-Path -LiteralPath $resolvedPriv)) -or $Force) {
        $keygenArgs = @("--keygen", "--priv-out", $resolvedPriv, "--pub-out", $pubPath, "--dev-key-warning")
        if ($Force) {
            $keygenArgs += "--force"
        }
        & python $SignScript @keygenArgs
        if ($LASTEXITCODE -ne 0) {
            throw "sign_release.py --keygen failed (exit $LASTEXITCODE)"
        }
    }
    else {
        Write-Host "[KEY REUSE] Reusing existing dev key: $resolvedPriv"
        & python $SignScript --derive-pub --priv $resolvedPriv --pub-out $pubPath | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "sign_release.py --derive-pub failed (exit $LASTEXITCODE)"
        }
    }
    Write-Warning "dev-only-key.priv is for LOCAL DEV/TEST ONLY. DO NOT USE IN PROD."
}
elseif (-not [string]::IsNullOrWhiteSpace($env:KERNEL_SIGNING_PRIVATE_KEY)) {
    $useEnv = $true
    & python $SignScript --derive-pub --priv-env "KERNEL_SIGNING_PRIVATE_KEY" --pub-out $pubPath | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "sign_release.py --derive-pub from env failed (exit $LASTEXITCODE)"
    }
}
else {
    throw "No signing key provided. Pass -PrivateKeyPath <path>, set KERNEL_SIGNING_PRIVATE_KEY, or pass -GenerateDevKey for local testing."
}

# 6. Sign & verify kernels-manifest.json
if ($useEnv) {
    & python $SignScript --sign --priv-env "KERNEL_SIGNING_PRIVATE_KEY" --in $manifestPath --out $sigPath
}
else {
    & python $SignScript --sign --priv $resolvedPriv --in $manifestPath --out $sigPath
}
if ($LASTEXITCODE -ne 0) {
    throw "sign_release.py --sign failed (exit $LASTEXITCODE)"
}

& python $SignScript --verify --pub $pubPath --in $manifestPath --sig $sigPath
if ($LASTEXITCODE -ne 0) {
    throw "sign_release.py --verify failed (exit $LASTEXITCODE)"
}

# 7. Summary
$manifestSha = Get-LowerSha256 -Path $manifestPath
$pubHex = (Get-Content -LiteralPath $pubPath -Raw -Encoding UTF8).Trim()
Write-Host ""
Write-Host "=== Kernel Release Package Ready ==="
Write-Host "  OutDir:          $OutDir"
Write-Host "  ReleaseTag:      $ReleaseTag"
Write-Host "  Manifest SHA256: $manifestSha"
Write-Host "  Public Key Hex:  $pubHex"
Write-Host "  Files:"
Get-ChildItem -LiteralPath $OutDir -File | Sort-Object Name | ForEach-Object {
    Write-Host ("    - {0} ({1} bytes)" -f $_.Name, $_.Length)
}
