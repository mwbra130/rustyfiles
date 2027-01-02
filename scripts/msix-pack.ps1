# Packs the Microsoft Store edition (MSIX) from a folder of release files (notes/design/2026-12-08-store-edition.md).
#
#   scripts\msix-pack.ps1 -Files publish -Version 1.1.6 -Arch x64 -Out rustyfiles-x64.msix -Open target\release\rustyfiles-open.exe
#
# -Open is the Store edition's launcher (cargo build --release -p rf-launcher --bin rustyfiles-open): the app copies it out of the
# package and gives Windows its path, so an uninstall that runs none of our code still gets undone
# (notes/design/2026-12-16-store-uninstall-safety.md). The package is refused without it.
#
# The package is not signed: the Store signs what is uploaded to it. For a trial on this PC, -Stage leaves the unpacked layout
# for `Add-AppxPackage -Register <stage>\AppxManifest.xml` (needs Windows' Developer Mode), or sign the .msix with a test
# certificate that Windows trusts.
param(
    [Parameter(Mandatory = $true)][string]$Files,
    [Parameter(Mandatory = $true)][string]$Version,
    [ValidateSet('x64', 'arm64')][string]$Arch = 'x64',
    [Parameter(Mandatory = $true)][string]$Out,
    # Partner Center › Product identity (Store ID 9N240DPGLG00, family GelenMedya.rustyfiles_3p6vatfpyx9c6)
    [string]$Name = 'GelenMedya.rustyfiles',
    [string]$Publisher = 'CN=DB74A1A4-2231-4AE9-B7B8-219A71D703EF',
    [string]$PublisherDisplay = 'Gelen Medya',
    [string]$Stage = '',
    [Parameter(Mandatory = $true)][string]$Open
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

# MSIX wants four numbers; a pre-release ("1.1.6-beta.2") keeps its numbers only
$nums = @($Version.Split('-')[0].Split('.') | ForEach-Object { [int]$_ })
while ($nums.Count -lt 3) { $nums += 0 }
$v4 = "$($nums[0]).$($nums[1]).$($nums[2]).0"

if (-not $Stage) { $Stage = Join-Path ([IO.Path]::GetTempPath()) "rustyfiles-msix-$Arch" }
if (-not (Test-Path $Open -PathType Leaf)) { throw "msix-pack: the launcher $Open is missing" }
# the folder is emptied first: only one this script made (it has our manifest and launcher in it) or an empty one, never a folder
# given by mistake
if (Test-Path $Stage) {
    $inside = @(Get-ChildItem $Stage -Force)
    $manifest = Join-Path $Stage 'AppxManifest.xml'
    $ours = (Test-Path (Join-Path $Stage 'rustyfiles-open.exe')) -and (Test-Path $manifest) -and ((Get-Content $manifest -Raw) -match 'rustyfiles')
    $inFiles = (Resolve-Path $Stage).Path.TrimEnd('\') -eq (Resolve-Path $Files).Path.TrimEnd('\')
    if ($inFiles -or ($inside.Count -gt 0 -and -not $ours)) { throw "msix-pack: $Stage is not empty and was not made by this script; give -Stage a new folder" }
    Remove-Item $Stage -Recurse -Force
}
New-Item -ItemType Directory $Stage | Out-Null

# the program files, without what belongs to the Velopack edition only (its launcher)
Get-ChildItem $Files -File | Where-Object { $_.Name -ne 'rustyfiles-launcher.exe' } | Copy-Item -Destination $Stage
Copy-Item $Open -Destination (Join-Path $Stage 'rustyfiles-open.exe')
Copy-Item (Join-Path $root 'packaging/msix/Assets') -Destination (Join-Path $Stage 'Assets') -Recurse

$m = Get-Content (Join-Path $root 'packaging/msix/AppxManifest.xml') -Raw
$m = $m.Replace('{{NAME}}', $Name).Replace('{{PUBLISHER}}', $Publisher).Replace('{{PUBLISHER_DISPLAY}}', $PublisherDisplay)
$m = $m.Replace('{{VERSION}}', $v4).Replace('{{ARCH}}', $Arch)
Set-Content (Join-Path $Stage 'AppxManifest.xml') $m -Encoding utf8

$makeappx = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" | Sort-Object FullName -Descending | Select-Object -First 1
if (-not $makeappx) { throw 'makeappx.exe not found (Windows SDK)' }
& $makeappx.FullName pack /d $Stage /p $Out /o | Out-Host
if ($LASTEXITCODE -ne 0) { throw "makeappx failed ($LASTEXITCODE)" }
Write-Host "msix-pack: $Out ($Name $v4 $Arch)"
