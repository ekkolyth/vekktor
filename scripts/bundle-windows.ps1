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

& $iscc /Q "/DVersion=$Version" "/DRelease=$release" "/DOutput=$output" (Join-Path $PSScriptRoot 'vekktor.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

$setup
