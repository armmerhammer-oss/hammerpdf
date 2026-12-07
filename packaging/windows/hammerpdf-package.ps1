<#
.SYNOPSIS
  Build, verify, sign, and package HammerPDF for Windows x64 (MSI + Portable ZIP + SignPath prep).

.DESCRIPTION
  Produces, in -Dist (or $env:DIST, default dist\release):
    HammerPDF-<version>-windows-x64.msi           dual-scope installer (WiX v5, per-user default or per-machine)
    HammerPDF-<version>-windows-x64-portable.zip  standalone HammerPDF-win-x64 portable bundle
    SHA256SUMS.txt                                SHA-256 checksums of release artifacts

  Supports:
    - Local unsigned test builds (warning + exit 0 when no signing secrets exist)
    - .pfx code signing via WINDOWS_CERTIFICATE
    - Azure Trusted Signing via AZURE_* variables
    - SignPath Foundation CI artifact staging via -SignPathStagingDir

  Compatible with Windows PowerShell 5.1 and PowerShell 7+.

.EXAMPLE
  powershell -File packaging/windows/hammerpdf-package.ps1 -Arch x64
  powershell -File packaging/windows/hammerpdf-package.ps1 -Arch x64 -SkipBuild -Dist dist\release
#>
param(
  [ValidateSet('x64')]
  [string] $Arch = 'x64',
  [switch] $SkipBuild,
  [string] $Dist,
  [switch] $SignRequired,
  [string] $SignPathStagingDir,
  [int] $Jobs = 2,
  [switch] $SkipModelsFetch,
  [switch] $SkipMsiTest
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($Jobs -lt 1) {
  throw '-Jobs must be at least 1'
}

$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$SignScript = Join-Path $PSScriptRoot 'hammerpdf-sign.ps1'

function Invoke-Native([string] $What, [scriptblock] $Block) {
  Write-Output "==> $What"
  & $Block
  if ($LASTEXITCODE -ne 0) {
    throw "$What failed with exit code $LASTEXITCODE"
  }
}

function Get-WorkspaceVersion([string] $CargoTomlPath) {
  if ($env:HAMMERPDF_VERSION) { return $env:HAMMERPDF_VERSION }
  if ($env:PDFCRAFT_VERSION) { return $env:PDFCRAFT_VERSION }
  $inPkg = $false
  foreach ($line in Get-Content -LiteralPath $CargoTomlPath) {
    if ($line -match '^\s*\[') {
      $inPkg = ($line.Trim() -eq '[workspace.package]')
      continue
    }
    if ($inPkg -and $line -match '^\s*version\s*=\s*"([^"]+)"') {
      return $Matches[1]
    }
  }
  throw "Could not read [workspace.package] version from $CargoTomlPath"
}

function Get-PeHeader([string] $Path) {
  $bytes = [System.IO.File]::ReadAllBytes($Path)
  if ($bytes.Length -lt 0x40 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
    throw "$Path is not a valid MZ/PE executable"
  }
  $pe = [BitConverter]::ToInt32($bytes, 0x3C)
  if ($pe -lt 0 -or ($pe + 0x5E) -gt $bytes.Length) {
    throw "$Path has a truncated PE header"
  }
  return @{
    Machine   = [BitConverter]::ToUInt16($bytes, $pe + 4)
    Subsystem = [BitConverter]::ToUInt16($bytes, $pe + 0x5C)
  }
}

function Assert-PeBinary([string] $Path, [int] $ExpectedMachine, [int] $ExpectedSubsystem) {
  if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
    throw "Missing required executable: $Path"
  }
  $h = Get-PeHeader $Path
  if ($h.Machine -ne $ExpectedMachine) {
    throw "$Path has COFF machine 0x$('{0:X4}' -f $h.Machine), expected 0x$('{0:X4}' -f $ExpectedMachine)"
  }
  if ($h.Subsystem -ne $ExpectedSubsystem) {
    throw "$Path has PE subsystem $($h.Subsystem), expected $ExpectedSubsystem"
  }
  Write-Output "ok $(Split-Path -Leaf $Path): machine=0x$('{0:X4}' -f $h.Machine), subsystem=$($h.Subsystem)"
}

function Test-HammerPdfMsi([string] $MsiPath) {
  $installer = $null
  $database = $null
  try {
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $installer.UILevel = 2
    $resolvedMsi = (Resolve-Path -LiteralPath $MsiPath).Path
    $database = $installer.OpenDatabase($resolvedMsi, 0)

    $readScalar = {
      param([string] $Sql)
      $view = $database.OpenView($Sql)
      try {
        [void]$view.Execute()
        $rec = $view.Fetch()
        if (-not $rec) { return $null }
        try { return $rec.StringData(1) }
        finally { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($rec) }
      }
      finally {
        [void]$view.Close()
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($view)
      }
    }

    $productName = & $readScalar 'SELECT `Value` FROM `Property` WHERE `Property` = ''ProductName'''
    if ($productName -cne 'HammerPDF') { throw "Unexpected MSI ProductName: '$productName'" }

    $manufacturer = & $readScalar 'SELECT `Value` FROM `Property` WHERE `Property` = ''Manufacturer'''
    if ($manufacturer -cne 'armmerhammer-oss') { throw "Unexpected MSI Manufacturer: '$manufacturer'" }

    $upgradeCode = (& $readScalar 'SELECT `Value` FROM `Property` WHERE `Property` = ''UpgradeCode''').Trim('{}')
    if ($upgradeCode -eq 'EA00C367-7270-4C50-9D8B-A7A5C88AD27F') {
      throw 'MSI UpgradeCode must not reuse upstream PdfCraft UpgradeCode'
    }

    $allUsers = & $readScalar 'SELECT `Value` FROM `Property` WHERE `Property` = ''ALLUSERS'''
    $perUser = & $readScalar 'SELECT `Value` FROM `Property` WHERE `Property` = ''MSIINSTALLPERUSER'''
    if ($allUsers -ne '2' -or $perUser -ne '1') {
      throw "Expected perUserOrMachine dual-scope properties (ALLUSERS=2, MSIINSTALLPERUSER=1), got ALLUSERS='$allUsers' MSIINSTALLPERUSER='$perUser'"
    }

    $fileNames = New-Object System.Collections.Generic.HashSet[string] ([System.StringComparer]::OrdinalIgnoreCase)
    $fileView = $database.OpenView('SELECT `FileName` FROM `File`')
    try {
      [void]$fileView.Execute()
      while ($null -ne ($rec = $fileView.Fetch())) {
        try {
          $rawName = $rec.StringData(1)
          $longName = ($rawName -split '\|')[-1]
          [void]$fileNames.Add($longName)
        }
        finally {
          [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($rec)
        }
      }
    }
    finally {
      [void]$fileView.Close()
      [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($fileView)
    }

    foreach ($reqFile in @(
      'HammerPDF.exe',
      'hammerpdf-cli.exe',
      'hammerpdf-twain32.exe',
      'paddle-text-detection.onnx',
      'paddle-thai-recognition.onnx',
      'paddle-thai-dict.txt',
      'manifest.txt',
      'LICENSE-MIT',
      'LICENSE-APACHE',
      'NOTICE',
      'ATTRIBUTION.toml',
      'ATTRIBUTION.md',
      'PRIVACY.md'
    )) {
      if (-not $fileNames.Contains($reqFile)) {
        throw "MSI File table is missing required payload '$reqFile'"
      }
    }

    $defaultPdf = & $readScalar 'SELECT `Registry` FROM `Registry` WHERE `Key` = ''Software\Classes\.pdf'' AND `Name` IS NULL'
    if ($defaultPdf) {
      throw 'MSI must not overwrite the existing default handler for .pdf'
    }

    Write-Output "ok MSI verified: HammerPDF (UpgradeCode=$upgradeCode, dual-scope, $($fileNames.Count) files)"
  }
  finally {
    if ($null -ne $database) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($database) }
    if ($null -ne $installer) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer) }
  }
}

$Version = Get-WorkspaceVersion (Join-Path $Root 'Cargo.toml')
$MsiVersion = ($Version -split '-')[0]
if ($MsiVersion -notmatch '^\d+\.\d+\.\d+(\.\d+)?$') {
  throw "MSI ProductVersion '$MsiVersion' (from '$Version') is not numeric major.minor.build"
}

$DistDir = if ($Dist) { $Dist } elseif ($env:DIST) { $env:DIST } else { Join-Path $Root 'dist\release' }
if (-not [System.IO.Path]::IsPathRooted($DistDir)) {
  $DistDir = Join-Path $Root $DistDir
}
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root 'target' }
$BundleDir = Join-Path $Root 'dist\HammerPDF-win-x64'

if (-not $env:PDFCRAFT_BUILD_SHA) {
  $sha = git -C $Root rev-parse HEAD 2>$null
  if ($LASTEXITCODE -eq 0 -and $sha) { $env:PDFCRAFT_BUILD_SHA = "$sha".Trim() }
}
if (-not $env:PDFCRAFT_BUILD_DATE) {
  $env:PDFCRAFT_BUILD_DATE = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd')
}

Write-Output "HammerPDF $Version for Windows $Arch"

if (-not $SkipBuild) {
  Invoke-Native 'check build environment' { & $SignScript -CheckBuildEnvironment }

  if (-not $env:CRAFT_FONTS_DIR) {
    $env:CRAFT_FONTS_DIR = 'fonts'
  }
  if (-not $env:CRAFT_I18N_DIR) {
    $siblingI18n = Join-Path (Split-Path -Parent $Root) 'craft-i18n'
    if (Test-Path -LiteralPath (Join-Path $siblingI18n 'locales')) {
      $env:CRAFT_I18N_DIR = $siblingI18n
    }
  }

  $thaiModelCheck = Join-Path $Root 'models\paddle-thai-recognition.onnx'
  if (-not $SkipModelsFetch -and -not (Test-Path -LiteralPath $thaiModelCheck)) {
    Push-Location $Root
    try {
      Invoke-Native 'cargo xtask models-thai' { cargo xtask models-thai }
    }
    finally {
      Pop-Location
    }
  }

  Push-Location $Root
  try {
    Invoke-Native 'cargo xtask package-win' { cargo xtask package-win --jobs $Jobs --out $BundleDir }
  }
  finally {
    Pop-Location
  }
} else {
  $hasStagedBundle = (Test-Path -LiteralPath (Join-Path $BundleDir 'HammerPDF.exe')) -and
                     (Test-Path -LiteralPath (Join-Path $BundleDir 'hammerpdf-cli.exe')) -and
                     (Test-Path -LiteralPath (Join-Path $BundleDir 'hammerpdf-twain32.exe'))
  if (-not $hasStagedBundle) {
    Push-Location $Root
    try {
      Invoke-Native 'cargo xtask package-win --skip-build' { cargo xtask package-win --skip-build --out $BundleDir }
    }
    finally {
      Pop-Location
    }
  }
}

# Verify PE headers of all three bundled executables
Assert-PeBinary -Path (Join-Path $BundleDir 'HammerPDF.exe') -ExpectedMachine 0x8664 -ExpectedSubsystem 2
Assert-PeBinary -Path (Join-Path $BundleDir 'hammerpdf-cli.exe') -ExpectedMachine 0x8664 -ExpectedSubsystem 3
Assert-PeBinary -Path (Join-Path $BundleDir 'hammerpdf-twain32.exe') -ExpectedMachine 0x014C -ExpectedSubsystem 3

# Ensure PRIVACY.md is carried in both the portable bundle and MSI staging directory
$privacySrc = Join-Path $Root 'PRIVACY.md'
if (-not (Test-Path -LiteralPath $privacySrc -PathType Leaf)) {
  throw "Missing required compliance file: $privacySrc"
}
Copy-Item -LiteralPath $privacySrc -Destination (Join-Path $BundleDir 'PRIVACY.md') -Force

# Stage clean MSI inputs (exclude portable.txt so an installed MSI uses standard %APPDATA% profile storage)
$MsiStageRoot = Join-Path $TargetDir "windows-package\hammerpdf-$Arch-msi"
if (Test-Path -LiteralPath $MsiStageRoot) {
  Remove-Item -LiteralPath $MsiStageRoot -Recurse -Force
}
$MsiBinStage = Join-Path $MsiStageRoot 'bin'
$MsiModelsStage = Join-Path $MsiStageRoot 'models'
$MsiFontsStage = Join-Path $MsiStageRoot 'fonts'
New-Item -ItemType Directory -Force -Path $MsiBinStage | Out-Null

foreach ($item in @(
  'HammerPDF.exe',
  'hammerpdf-cli.exe',
  'hammerpdf-twain32.exe',
  'LICENSE-MIT',
  'LICENSE-APACHE',
  'LICENSE-document.txt',
  'NOTICE',
  'ATTRIBUTION.toml',
  'ATTRIBUTION.md',
  'PRIVACY.md'
)) {
  $srcPath = Join-Path $BundleDir $item
  if (-not (Test-Path -LiteralPath $srcPath -PathType Leaf)) {
    throw "Missing required staged file for MSI: $srcPath"
  }
  Copy-Item -LiteralPath $srcPath -Destination (Join-Path $MsiBinStage $item) -Force
}

$bundleModels = Join-Path $BundleDir 'models'
$bundleFonts = Join-Path $BundleDir 'fonts'
if (-not (Test-Path -LiteralPath $bundleModels -PathType Container)) {
  throw "Missing models directory in bundle: $bundleModels"
}
if (-not (Test-Path -LiteralPath $bundleFonts -PathType Container)) {
  throw "Missing fonts directory in bundle: $bundleFonts"
}
Copy-Item -LiteralPath $bundleModels -Destination $MsiModelsStage -Recurse -Force
Copy-Item -LiteralPath $bundleFonts -Destination $MsiFontsStage -Recurse -Force

# Sign executables prior to packaging into MSI and portable ZIP
$stagedExes = @(
  (Join-Path $MsiBinStage 'HammerPDF.exe'),
  (Join-Path $MsiBinStage 'hammerpdf-cli.exe'),
  (Join-Path $MsiBinStage 'hammerpdf-twain32.exe')
)
Invoke-Native 'sign executables' {
  & $SignScript -Required:$SignRequired @stagedExes
}

# Sync any newly signed executables back to portable bundle before zipping
foreach ($exeName in @('HammerPDF.exe', 'hammerpdf-cli.exe', 'hammerpdf-twain32.exe')) {
  Copy-Item -LiteralPath (Join-Path $MsiBinStage $exeName) -Destination (Join-Path $BundleDir $exeName) -Force
}

$IconPath = Join-Path $Root 'apps\pdfcraft\assets\hammerpdf.ico'
if (-not (Test-Path -LiteralPath $IconPath -PathType Leaf)) {
  throw "Missing application icon: $IconPath"
}

$wixCmd = Get-Command wix -ErrorAction SilentlyContinue
if (-not $wixCmd) {
  throw 'WiX v5 CLI (wix) not found. Install with: dotnet tool install --global wix --version 5.0.2'
}

$MsiOut = Join-Path $DistDir "HammerPDF-$Version-windows-$Arch.msi"
Remove-Item -LiteralPath $MsiOut -Force -ErrorAction SilentlyContinue

Invoke-Native 'wix build' {
  wix build (Join-Path $PSScriptRoot 'hammerpdf.wxs') (Join-Path $PSScriptRoot 'hammerpdf-installer-ui.wxs') `
    -arch $Arch `
    -d "Version=$MsiVersion" `
    -d "BinDir=$MsiBinStage" `
    -d "ModelsDir=$MsiModelsStage" `
    -d "FontsDir=$MsiFontsStage" `
    -d "IconPath=$IconPath" `
    -o $MsiOut
}
Remove-Item -LiteralPath ([System.IO.Path]::ChangeExtension($MsiOut, '.wixpdb')) -Force -ErrorAction SilentlyContinue

if (-not $SkipMsiTest) {
  Test-HammerPdfMsi -MsiPath $MsiOut
}

Invoke-Native 'sign MSI' {
  & $SignScript -Required:$SignRequired $MsiOut
}

$ZipOut = Join-Path $DistDir "HammerPDF-$Version-windows-$Arch-portable.zip"
Remove-Item -LiteralPath $ZipOut -Force -ErrorAction SilentlyContinue
Write-Output '==> Compress-Archive portable bundle'
Compress-Archive -Path $BundleDir -DestinationPath $ZipOut -CompressionLevel Optimal

# Smoke-test CLI
Invoke-Native 'hammerpdf-cli --version' {
  & (Join-Path $BundleDir 'hammerpdf-cli.exe') --version
}

# Write SHA256SUMS.txt in $DistDir
$checksumLines = New-Object System.Collections.Generic.List[string]
foreach ($artifact in @($MsiOut, $ZipOut)) {
  $hash = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
  $checksumLines.Add("$hash  $(Split-Path -Leaf $artifact)")
}
$checksumPath = Join-Path $DistDir 'SHA256SUMS.txt'
[System.IO.File]::WriteAllLines($checksumPath, $checksumLines.ToArray(), [System.Text.UTF8Encoding]::new($false))

if ($SignPathStagingDir) {
  if (-not [System.IO.Path]::IsPathRooted($SignPathStagingDir)) {
    $SignPathStagingDir = Join-Path $Root $SignPathStagingDir
  }
  $signPathTargets = @($stagedExes) + @($MsiOut)
  Invoke-Native 'stage SignPath artifacts' {
    & $SignScript -SignPathStagingDir $SignPathStagingDir @signPathTargets
  }
}

Get-Item -LiteralPath $MsiOut, $ZipOut, $checksumPath | Format-Table Name, Length
exit 0
