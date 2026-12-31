# Packs the built binaries into Vekktor's Windows installer.
#
#   scripts/bundle-windows.ps1 <release-dir> <version> <output-dir>
#
# <release-dir> holds vekktor.exe, vktr.exe and vekktord.exe. All three are installed side by
# side: the app runs the vktr and vekktord beside it, so a local runner needs nothing else
# installed. Needs Inno Setup 6 (ISCC.exe), which the windows-latest runner image has.
param(
    [Parameter(Mandatory)] [string] $Release,
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $Output
)
$ErrorActionPreference = 'Stop'

foreach ($program in 'vekktor', 'vktr', 'vekktord') {
    if (-not (Test-Path -PathType Leaf (Join-Path $Release "$program.exe"))) {
        throw "$Release has no $program.exe"
    }
}

$iscc = Get-Command ISCC.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $iscc) {
    $iscc = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc) { throw 'Inno Setup 6 (ISCC.exe) is not installed' }

New-Item -ItemType Directory -Force $Output | Out-Null
$release = (Resolve-Path $Release).Path
$output = (Resolve-Path $Output).Path
$setup = Join-Path $output "Vekktor-$Version-x86_64-setup.exe"
Remove-Item -Force -ErrorAction SilentlyContinue $setup

# Keep a separate version for isolation. Updating the Codex provider must not change the sandbox.
$archive = Join-Path $output "codex-sandbox.tar.gz"
$runtime = Join-Path $output "windows-sandbox"
$expected = 'b723674d7caf26a3f55121a02d6cad8f3ac8ddf5860747a6edde1c904cf593af'
Invoke-WebRequest -Uri 'https://github.com/openai/codex/releases/download/rust-v0.172.0/codex-package-x86_64-pc-windows-msvc.tar.gz' -OutFile $archive
if ((Get-FileHash -Algorithm SHA256 -Path $archive).Hash -ne $expected) { throw 'Sandbox checksum mismatch' }
if (Test-Path $runtime) { Remove-Item -Recurse -Force $runtime }
New-Item -ItemType Directory -Path $runtime | Out-Null
& tar.exe -xzf $archive -C $runtime
if ($LASTEXITCODE -ne 0) { throw 'Could not extract sandbox' }
foreach ($file in 'bin/codex.exe', 'codex-resources/codex-command-runner.exe', 'codex-resources/codex-windows-sandbox-setup.exe') {
    if (-not (Test-Path -PathType Leaf (Join-Path $runtime $file))) { throw "Missing sandbox file $file" }
}
Copy-Item (Join-Path $PSScriptRoot '../crates/sandbox/LICENSE-APACHE-CODEX') (Join-Path $runtime 'LICENSE')
Remove-Item $archive

function Set-VekktorSignature([string] $Path) {
    $signed = Set-AuthenticodeSignature -FilePath $Path -Certificate $certificate -HashAlgorithm SHA256 -TimestampServer 'http://timestamp.digicert.com'
    if ($signed.Status -ne 'Valid') { throw "Signature verification failed for $Path" }
}

if ($env:WINDOWS_PFX) {
    $bytes = [Convert]::FromBase64String($env:WINDOWS_PFX)
    $certificate = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($bytes, $env:WINDOWS_PFX_PASSWORD)
    foreach ($program in 'vekktor', 'vktr', 'vekktord') {
        Set-VekktorSignature (Join-Path $release "$program.exe")
    }
}

& $iscc /Q "/DVersion=$Version" "/DRelease=$release" "/DOutput=$output" (Join-Path $PSScriptRoot 'vekktor.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

if ($env:WINDOWS_PFX) { Set-VekktorSignature $setup }
$setup
