<#
.SYNOPSIS
  Package HammerPDF Windows x64 binaries into a Microsoft Store Win32 MSIX (runFullTrust).

.DESCRIPTION
  Produces, in -OutDir (default dist\release):
    HammerPDF-<version>-windows-x64.msix

  Stages HammerPDF.exe, hammerpdf-cli.exe, hammerpdf-twain32.exe, models\, fonts\,
  compliance notices (including PRIVACY.md), generated Store tile PNGs (from
  apps\pdfcraft\assets\hammerpdf.ico), and AppxManifest.xml, intentionally omitting
  portable.txt so Microsoft Store installs write user state to writable AppData.

  Compatible with both Windows PowerShell 5.1 and PowerShell 7+.

.EXAMPLE
  powershell -File packaging/windows/hammerpdf-msix.ps1 -Version 1.0.2
  pwsh packaging/windows/hammerpdf-msix.ps1 -BundleDir dist/HammerPDF-win-x64 -OutDir dist/release
#>
param(
  [string] $BundleDir,
  [string] $OutDir,
  [string] $Version,
  [string] $IdentityName,
  [string] $Publisher,
  [string] $PublisherDisplayName,
  [switch] $UpdateChecksums
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path

function Resolve-WorkspaceVersion([string] $CargoTomlPath) {
  if ($Version) { return $Version }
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

function ConvertTo-MsixVersion([string] $SemVer) {
  $numeric = ($SemVer -split '-')[0]
  if ($numeric -notmatch '^(\d+)\.(\d+)\.(\d+)(?:\.(\d+))?$') {
    throw "MSIX Version requires numeric Major.Minor.Build (got '$SemVer')"
  }
  $major = [int]$Matches[1]
  $minor = [int]$Matches[2]
  $build = [int]$Matches[3]
  $rev = if ($Matches[4]) { [int]$Matches[4] } else { 0 }
  if ($rev -ne 0) {
    Write-Output "::notice::Normalizing 4th MSIX version segment from $rev to 0 for Microsoft Store Partner Center compatibility."
  }
  return "$major.$minor.$build.0"
}

function Find-MakeAppx {
  if ($env:MAKEAPPX) {
    if (-not (Test-Path -LiteralPath $env:MAKEAPPX -PathType Leaf)) {
      throw "MAKEAPPX path does not exist: $($env:MAKEAPPX)"
    }
    return $env:MAKEAPPX
  }

  $onPath = Get-Command makeappx.exe -ErrorAction SilentlyContinue
  if ($onPath) { return $onPath.Source }

  $roots = @()
  if (${env:ProgramFiles(x86)}) {
    $roots += (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin')
  }
  if ($env:ProgramFiles) {
    $roots += (Join-Path $env:ProgramFiles 'Windows Kits\10\bin')
  }

  foreach ($kits in $roots) {
    if (-not (Test-Path -LiteralPath $kits -PathType Container)) { continue }
    $found = Get-ChildItem -Path $kits -Recurse -Filter makeappx.exe -File -ErrorAction SilentlyContinue |
      Where-Object { $_.FullName -match '\\x64\\makeappx\.exe$' } |
      Sort-Object FullName -Descending |
      Select-Object -First 1
    if ($found) { return $found.FullName }
  }

  throw 'makeappx.exe not found (install the Windows 10/11 SDK or set MAKEAPPX)'
}

function New-StoreAssets([string] $IconPath, [string] $AssetsDir) {
  New-Item -ItemType Directory -Force -Path $AssetsDir | Out-Null

  $iconEsc = $IconPath.Replace("'", "''")
  $assetsEsc = $AssetsDir.Replace("'", "''")

  $renderScript = @"
Add-Type -AssemblyName System.Drawing
`$ErrorActionPreference = 'Stop'
`$iconPath = '$iconEsc'
`$assetsDir = '$assetsEsc'

function Get-BestIconBitmap([string] `$Path) {
  `$bytes = [System.IO.File]::ReadAllBytes(`$Path)
  if (`$bytes.Length -ge 22 -and [BitConverter]::ToUInt16(`$bytes, 0) -eq 0 -and [BitConverter]::ToUInt16(`$bytes, 2) -eq 1) {
    `$count = [BitConverter]::ToUInt16(`$bytes, 4)
    `$bestSize = 0
    `$bestOffset = 0
    `$bestLen = 0
    for (`$i = 0; `$i -lt `$count; `$i++) {
      `$entry = 6 + (`$i * 16)
      if ((`$entry + 16) -gt `$bytes.Length) { break }
      `$w = if (`$bytes[`$entry] -eq 0) { 256 } else { [int]`$bytes[`$entry] }
      `$sizeInBytes = [BitConverter]::ToInt32(`$bytes, `$entry + 8)
      `$offset = [BitConverter]::ToInt32(`$bytes, `$entry + 12)
      if (`$offset -gt 0 -and (`$offset + `$sizeInBytes) -le `$bytes.Length -and `$sizeInBytes -ge 8) {
        # Prefer embedded PNG frames directly (crisp alpha at 256x256)
        `$isPng = (`$bytes[`$offset] -eq 0x89 -and `$bytes[`$offset + 1] -eq 0x50 -and `$bytes[`$offset + 2] -eq 0x4E -and `$bytes[`$offset + 3] -eq 0x47)
        if (`$isPng -and `$w -ge `$bestSize) {
          `$bestSize = `$w
          `$bestOffset = `$offset
          `$bestLen = `$sizeInBytes
        }
      }
    }
    if (`$bestLen -gt 0) {
      `$ms = New-Object System.IO.MemoryStream (, `$bytes[`$bestOffset..(`$bestOffset + `$bestLen - 1)])
      try {
        return New-Object System.Drawing.Bitmap (`$ms)
      }
      catch {
        `$ms.Dispose()
      }
    }
  }

  `$icon = New-Object System.Drawing.Icon (`$Path, 256, 256)
  try {
    return `$icon.ToBitmap()
  }
  finally {
    `$icon.Dispose()
  }
}

function Save-TilePng([System.Drawing.Image] `$Source, [int] `$Width, [int] `$Height, [string] `$OutPath, [double] `$ScaleRatio) {
  `$bmp = New-Object System.Drawing.Bitmap (`$Width, `$Height, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
  try {
    `$g = [System.Drawing.Graphics]::FromImage(`$bmp)
    try {
      `$bg = [System.Drawing.Color]::FromArgb(255, 0x1E, 0x29, 0x3B)
      `$g.Clear(`$bg)
      `$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
      `$g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
      `$g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
      `$targetSide = [Math]::Max(16, [int][Math]::Round([Math]::Min(`$Width, `$Height) * `$ScaleRatio))
      `$x = [int][Math]::Floor((`$Width - `$targetSide) / 2.0)
      `$y = [int][Math]::Floor((`$Height - `$targetSide) / 2.0)
      `$g.DrawImage(`$Source, `$x, `$y, `$targetSide, `$targetSide)
    }
    finally {
      `$g.Dispose()
    }
    `$bmp.Save(`$OutPath, [System.Drawing.Imaging.ImageFormat]::Png)
  }
  finally {
    `$bmp.Dispose()
  }
}

`$srcBmp = Get-BestIconBitmap `$iconPath
try {
  Save-TilePng `$srcBmp 50 50 (Join-Path `$assetsDir 'StoreLogo.png') 0.78
  Save-TilePng `$srcBmp 44 44 (Join-Path `$assetsDir 'Square44x44Logo.png') 0.80
  Save-TilePng `$srcBmp 150 150 (Join-Path `$assetsDir 'Square150x150Logo.png') 0.68
  Save-TilePng `$srcBmp 310 150 (Join-Path `$assetsDir 'Wide310x150Logo.png') 0.68
}
finally {
  `$srcBmp.Dispose()
}
"@

  if ($PSVersionTable.PSEdition -eq 'Desktop') {
    Invoke-Expression $renderScript
  } else {
    $winPs = Get-Command powershell.exe -ErrorAction SilentlyContinue
    if (-not $winPs) {
      throw 'Windows PowerShell (powershell.exe) is required under pwsh to render Store PNG tiles via System.Drawing'
    }
    $tmpScript = Join-Path ([System.IO.Path]::GetTempPath()) "hammerpdf-render-assets-$PID.ps1"
    [System.IO.File]::WriteAllText($tmpScript, $renderScript, [System.Text.UTF8Encoding]::new($false))
    try {
      & $winPs.Source -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $tmpScript
      if ($LASTEXITCODE -ne 0) {
        throw "Store asset rendering exited with code $LASTEXITCODE"
      }
    }
    finally {
      Remove-Item -LiteralPath $tmpScript -Force -ErrorAction SilentlyContinue
    }
  }

  $expectedDims = @{
    'StoreLogo.png'         = @(50, 50)
    'Square44x44Logo.png'   = @(44, 44)
    'Square150x150Logo.png' = @(150, 150)
    'Wide310x150Logo.png'   = @(310, 150)
  }
  foreach ($kv in $expectedDims.GetEnumerator()) {
    $pngPath = Join-Path $AssetsDir $kv.Key
    if (-not (Test-Path -LiteralPath $pngPath -PathType Leaf)) {
      throw "Missing generated Store tile asset: $pngPath"
    }
    $raw = [System.IO.File]::ReadAllBytes($pngPath)
    if ($raw.Length -lt 24 -or $raw[0] -ne 0x89 -or $raw[1] -ne 0x50 -or $raw[2] -ne 0x4E -or $raw[3] -ne 0x47) {
      throw "Generated asset is not a valid PNG: $pngPath"
    }
    # PNG IHDR width/height are big-endian UInt32 at offsets 16 and 20
    $w = ([int]$raw[16] -shl 24) -bor ([int]$raw[17] -shl 16) -bor ([int]$raw[18] -shl 8) -bor [int]$raw[19]
    $h = ([int]$raw[20] -shl 24) -bor ([int]$raw[21] -shl 16) -bor ([int]$raw[22] -shl 8) -bor [int]$raw[23]
    if ($w -ne $kv.Value[0] -or $h -ne $kv.Value[1]) {
      throw "Unexpected PNG dimensions for $($kv.Key): ${w}x${h} (expected $($kv.Value[0])x$($kv.Value[1]))"
    }
    Write-Output "ok $($kv.Key): ${w}x${h}"
  }
}

function Test-MsixPackage([string] $MsixPath) {
  Add-Type -AssemblyName System.IO.Compression.FileSystem
  $zip = [System.IO.Compression.ZipFile]::OpenRead($MsixPath)
  try {
    $entries = New-Object System.Collections.Generic.HashSet[string] ([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $zip.Entries) {
      [void]$entries.Add(($entry.FullName -replace '\\', '/'))
    }
    foreach ($required in @(
      'AppxManifest.xml',
      'HammerPDF.exe',
      'hammerpdf-cli.exe',
      'hammerpdf-twain32.exe',
      'models/paddle-text-detection.onnx',
      'models/paddle-thai-recognition.onnx',
      'models/paddle-thai-dict.txt',
      'fonts/manifest.txt',
      'LICENSE-MIT',
      'LICENSE-APACHE',
      'LICENSE-document.txt',
      'NOTICE',
      'ATTRIBUTION.toml',
      'ATTRIBUTION.md',
      'PRIVACY.md',
      'Assets/StoreLogo.png',
      'Assets/Square44x44Logo.png',
      'Assets/Square150x150Logo.png',
      'Assets/Wide310x150Logo.png'
    )) {
      if (-not $entries.Contains($required)) {
        throw "MSIX archive is missing required entry: $required"
      }
    }
    if ($entries.Contains('portable.txt')) {
      throw 'MSIX archive must NOT include portable.txt (Store installs require writable AppData)'
    }
    Write-Output "ok MSIX verified: $(Split-Path -Leaf $MsixPath) ($($entries.Count) archive entries)"
  }
  finally {
    $zip.Dispose()
  }
}

$ResolvedVersion = Resolve-WorkspaceVersion (Join-Path $Root 'Cargo.toml')
$MsixVersion = ConvertTo-MsixVersion $ResolvedVersion

$ResolvedIdentityName = if ($IdentityName) { $IdentityName } elseif ($env:MSIX_IDENTITY_NAME) { $env:MSIX_IDENTITY_NAME } else { 'armmerhammer-oss.HammerPDF' }
$ResolvedPublisher = if ($Publisher) { $Publisher } elseif ($env:MSIX_PUBLISHER) { $env:MSIX_PUBLISHER } else { 'CN=armmerhammer-oss' }
$ResolvedPublisherDisplay = if ($PublisherDisplayName) { $PublisherDisplayName } elseif ($env:MSIX_PUBLISHER_DISPLAY_NAME) { $env:MSIX_PUBLISHER_DISPLAY_NAME } else { 'armmerhammer-oss' }

if (-not $BundleDir) {
  $BundleDir = Join-Path $Root 'dist\HammerPDF-win-x64'
} elseif (-not [System.IO.Path]::IsPathRooted($BundleDir)) {
  $BundleDir = Join-Path $Root $BundleDir
}
if (-not (Test-Path -LiteralPath $BundleDir -PathType Container)) {
  throw "Bundle directory not found: $BundleDir (run cargo xtask package-win first)"
}

if (-not $OutDir) {
  $OutDir = Join-Path $Root 'dist\release'
} elseif (-not [System.IO.Path]::IsPathRooted($OutDir)) {
  $OutDir = Join-Path $Root $OutDir
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root 'target' }
$StageDir = Join-Path $TargetDir 'windows-package\hammerpdf-x64-msix'
if (Test-Path -LiteralPath $StageDir) {
  Remove-Item -LiteralPath $StageDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

Write-Output "Staging MSIX payload ($ResolvedVersion -> $MsixVersion) from $BundleDir"

foreach ($file in @(
  'HammerPDF.exe',
  'hammerpdf-cli.exe',
  'hammerpdf-twain32.exe',
  'LICENSE-MIT',
  'LICENSE-APACHE',
  'LICENSE-document.txt',
  'NOTICE',
  'ATTRIBUTION.toml',
  'ATTRIBUTION.md'
)) {
  $src = Join-Path $BundleDir $file
  if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
    throw "Missing required MSIX file in bundle: $src"
  }
  Copy-Item -LiteralPath $src -Destination (Join-Path $StageDir $file) -Force
}

$privacyBundle = Join-Path $BundleDir 'PRIVACY.md'
$privacyRoot = Join-Path $Root 'PRIVACY.md'
if (Test-Path -LiteralPath $privacyBundle -PathType Leaf) {
  Copy-Item -LiteralPath $privacyBundle -Destination (Join-Path $StageDir 'PRIVACY.md') -Force
} elseif (Test-Path -LiteralPath $privacyRoot -PathType Leaf) {
  Copy-Item -LiteralPath $privacyRoot -Destination (Join-Path $StageDir 'PRIVACY.md') -Force
} else {
  throw "Missing required compliance file: PRIVACY.md"
}

foreach ($dirName in @('models', 'fonts')) {
  $srcDir = Join-Path $BundleDir $dirName
  if (-not (Test-Path -LiteralPath $srcDir -PathType Container)) {
    throw "Missing required MSIX directory in bundle: $srcDir"
  }
  Copy-Item -LiteralPath $srcDir -Destination (Join-Path $StageDir $dirName) -Recurse -Force
}

if (Test-Path -LiteralPath (Join-Path $StageDir 'portable.txt')) {
  Remove-Item -LiteralPath (Join-Path $StageDir 'portable.txt') -Force
}

$IconPath = Join-Path $Root 'apps\pdfcraft\assets\hammerpdf.ico'
if (-not (Test-Path -LiteralPath $IconPath -PathType Leaf)) {
  throw "Missing application icon: $IconPath"
}
New-StoreAssets -IconPath $IconPath -AssetsDir (Join-Path $StageDir 'Assets')

$TemplatePath = Join-Path $PSScriptRoot 'msix\AppxManifest.xml.template'
if (-not (Test-Path -LiteralPath $TemplatePath -PathType Leaf)) {
  throw "Missing MSIX manifest template: $TemplatePath"
}
$manifestText = [System.IO.File]::ReadAllText($TemplatePath, [System.Text.UTF8Encoding]::new($false))
$manifestText = $manifestText.Replace('__IDENTITY_NAME__', [System.Security.SecurityElement]::Escape($ResolvedIdentityName))
$manifestText = $manifestText.Replace('__PUBLISHER__', [System.Security.SecurityElement]::Escape($ResolvedPublisher))
$manifestText = $manifestText.Replace('__PUBLISHER_DISPLAY_NAME__', [System.Security.SecurityElement]::Escape($ResolvedPublisherDisplay))
$manifestText = $manifestText.Replace('__MSIX_VERSION__', [System.Security.SecurityElement]::Escape($MsixVersion))

$ManifestPath = Join-Path $StageDir 'AppxManifest.xml'
[System.IO.File]::WriteAllText($ManifestPath, $manifestText, [System.Text.UTF8Encoding]::new($false))
[void][xml][System.IO.File]::ReadAllText($ManifestPath)

$MakeAppx = Find-MakeAppx
$MsixOut = Join-Path $OutDir "HammerPDF-$ResolvedVersion-windows-x64.msix"
Remove-Item -LiteralPath $MsixOut -Force -ErrorAction SilentlyContinue

Write-Output "==> makeappx pack ($MakeAppx)"
& $MakeAppx pack /v /o /d $StageDir /p $MsixOut
if ($LASTEXITCODE -ne 0) {
  throw "makeappx pack failed with exit code $LASTEXITCODE"
}

Test-MsixPackage -MsixPath $MsixOut

if ($UpdateChecksums) {
  $checksumPath = Join-Path $OutDir 'SHA256SUMS.txt'
  $entries = [System.Collections.Generic.SortedDictionary[string, string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  if (Test-Path -LiteralPath $checksumPath -PathType Leaf) {
    foreach ($line in Get-Content -LiteralPath $checksumPath) {
      if ($line -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
        $entries[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
      }
    }
  }
  $msixLeaf = Split-Path -Leaf $MsixOut
  $entries[$msixLeaf] = (Get-FileHash -LiteralPath $MsixOut -Algorithm SHA256).Hash.ToLowerInvariant()
  $outLines = New-Object System.Collections.Generic.List[string]
  foreach ($kv in $entries.GetEnumerator()) {
    $outLines.Add("$($kv.Value)  $($kv.Key)")
  }
  [System.IO.File]::WriteAllLines($checksumPath, $outLines.ToArray(), [System.Text.UTF8Encoding]::new($false))
  Write-Output "Updated checksum manifest: $checksumPath"
}

Get-Item -LiteralPath $MsixOut | Format-Table Name, Length
exit 0
