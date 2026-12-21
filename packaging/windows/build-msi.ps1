<#
.SYNOPSIS
  Builds target\wix\ZeroCukru-Setup-<version>.msi, signed if a certificate is configured.

.DESCRIPTION
  Requires the WiX CLI (winget install WiXToolset.WiXCLI).

  Signing is optional. Unsigned builds work but Windows SmartScreen warns
  people who download them. To sign, set ONE of:
    $env:ZC_SIGN_THUMBPRINT  SHA-1 thumbprint of a code-signing certificate
                             in your Windows certificate store.
    $env:ZC_SIGN_PFX         Path to a .pfx file; its password is read from
                             $env:ZC_SIGN_PFX_PASSWORD.
  Both the exe and the msi get signed, with an RFC 3161 timestamp so the
  signature stays valid after the certificate expires.

.EXAMPLE
  .\packaging\windows\build-msi.ps1
#>
[CmdletBinding()]
param(
    [string]$TimestampUrl = 'http://timestamp.digicert.com'
)

$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
Set-Location $root

# Windows PowerShell 5.1 turns a native tool's stderr into errors when output
# is redirected, so run tools with 'Continue' and judge them by exit code.
function Invoke-Native([string]$what, [scriptblock]$command) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $command 2>&1 | ForEach-Object { "$_" } | Out-Host } finally { $ErrorActionPreference = $previous }
    if ($LASTEXITCODE -ne 0) { throw "$what failed (exit code $LASTEXITCODE)" }
}

function Find-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $found = Get-ChildItem $kits -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
        Where-Object { $_.Directory.Name -eq 'x64' } |
        Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $found) { throw 'signtool.exe not found. Install the Windows SDK.' }
    return $found.FullName
}

function Invoke-Sign([string]$file) {
    $signArgs = @('sign', '/fd', 'sha256', '/tr', $TimestampUrl, '/td', 'sha256')
    if ($env:ZC_SIGN_THUMBPRINT) {
        $signArgs += @('/sha1', $env:ZC_SIGN_THUMBPRINT)
    } elseif ($env:ZC_SIGN_PFX) {
        $signArgs += @('/f', $env:ZC_SIGN_PFX, '/p', $env:ZC_SIGN_PFX_PASSWORD)
    } else {
        return $false
    }
    $signtool = Find-SignTool
    Invoke-Native "signing $file" { & $signtool @signArgs $file }
    return $true
}

# Terminals opened before WiX was installed don't have it on PATH yet.
$wix = (Get-Command wix -ErrorAction SilentlyContinue).Source
if (-not $wix) {
    $wix = Get-ChildItem "$env:ProgramFiles\WiX Toolset v*\bin\wix.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
}
if (-not $wix) {
    throw 'WiX CLI not found. Install it with: winget install WiXToolset.WiXCLI'
}

Write-Host 'Building release binary...'
# OpenH264 needs NASM for its fast assembly; without it screen sharing
# encodes about six times slower, so refuse to build a release without it.
if (-not (Get-Command nasm -ErrorAction SilentlyContinue)) {
    $nasmDirs = @("$env:LOCALAPPDATA\bin\NASM", "$env:ProgramFiles\NASM")
    $found = $nasmDirs | Where-Object { Test-Path (Join-Path $_ 'nasm.exe') } | Select-Object -First 1
    if (-not $found) { throw 'NASM not found: winget install NASM.NASM' }
    $env:PATH = "$env:PATH;$found"
}
Invoke-Native 'cargo build' { cargo build --release -p zerocukru }

$meta = cargo metadata --format-version 1 --no-deps | ConvertFrom-Json
$version = ($meta.packages | Where-Object { $_.name -eq 'zerocukru' }).version
# Windows Installer reads only plain numbers; "1.0.11-beta" became 129.0.0
# and blocked every later upgrade. Keep "-beta" for tags and file names.
if ($version -notmatch '^\d+\.\d+\.\d+$') {
    throw "The crate version must be plain numbers (like 1.1.0) for the MSI, not '$version'."
}
$exe = Join-Path $root 'target\release\zerocukru.exe'
$cliExe = Join-Path $root 'target\release\zerocukru-cli.exe'

$signed = Invoke-Sign $exe
if ($signed) { Invoke-Sign $cliExe | Out-Null }

$outDir = Join-Path $root 'target\wix'
New-Item -ItemType Directory -Force $outDir | Out-Null
$msi = Join-Path $outDir "ZeroCukru-Setup-$version.msi"

Write-Host "Packaging $msi ..."
$wxs = Join-Path $PSScriptRoot 'ZeroCukru.wxs'
$license = Join-Path $root 'LICENSE'
$icon = Join-Path $root 'app\assets\icon.ico'
$dialogBmp = Join-Path $PSScriptRoot 'setup-dialog.bmp'
$bannerBmp = Join-Path $PSScriptRoot 'setup-banner.bmp'
foreach ($ext in 'WixToolset.UI.wixext', 'WixToolset.Util.wixext') {
    if (-not (& $wix extension list -g | Select-String -SimpleMatch $ext)) {
        Invoke-Native "adding $ext" { & $wix extension add -g $ext }
    }
}
Invoke-Native 'wix build' {
    & $wix build $wxs -arch x64 -ext WixToolset.UI.wixext -ext WixToolset.Util.wixext `
        -d "Version=$version" -d "ExePath=$exe" -d "CliExePath=$cliExe" -d "LicensePath=$license" `
        -d "IconPath=$icon" -d "DialogBmp=$dialogBmp" -d "BannerBmp=$bannerBmp" -o $msi
}

if ($signed) {
    Invoke-Sign $msi | Out-Null
    Write-Host "Signed and built: $msi"
} else {
    Write-Warning 'Built UNSIGNED. SmartScreen will warn users. See the script header to sign.'
    Write-Host "Built: $msi"
}
