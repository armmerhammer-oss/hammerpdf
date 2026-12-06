<#
.SYNOPSIS
  Authenticode-sign HammerPDF Windows binaries and MSI installers, or prepare SignPath artifacts.

.DESCRIPTION
  Supports four modes in Windows PowerShell 5.1 and PowerShell 7:
    1. Code-signing certificate (.pfx): WINDOWS_CERTIFICATE (base64 .pfx), WINDOWS_CERTIFICATE_PASSWORD
    2. Azure Trusted Signing:           AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET,
                                        AZURE_SIGNING_ENDPOINT, AZURE_SIGNING_ACCOUNT, AZURE_CERT_PROFILE
    3. SignPath Foundation CI prep:     -SignPathStagingDir <dir> (or SIGNPATH_API_TOKEN present in CI)
                                        stages artifacts and SHA256SUMS.txt for SignPath submission.
    4. Local unsigned test build:       When no signing secrets are set and -Required is not passed,
                                        prints a notice/warning and exits 0 leaving files unsigned.

  Use -CheckBuildEnvironment before compilation to guarantee signing secrets never leak into Cargo builds.
  Use -CheckOnly to validate signing configuration without signing files.

.EXAMPLE
  powershell -File packaging/windows/hammerpdf-sign.ps1 dist\release\HammerPDF.exe dist\release\HammerPDF-0.23.2-windows-x64.msi
#>
param(
  [Parameter(Position = 0, ValueFromRemainingArguments = $true)]
  [string[]] $Files,
  [switch] $Required,
  [switch] $CheckOnly,
  [switch] $CheckBuildEnvironment,
  [string] $SignPathStagingDir,
  [string] $Description = 'HammerPDF',
  [string] $DescriptionUrl = 'https://github.com/armmerhammer-oss/hammerpdf'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Write-Warn([string] $Message) {
  if ($env:GITHUB_ACTIONS) {
    Write-Output "::warning::$Message"
  } else {
    Write-Warning $Message
  }
}

function Write-Info([string] $Message) {
  Write-Output "==> $Message"
}

function Assert-AuthenticodeSignature($Signature, [string] $Path) {
  if (-not $Signature -or [string]$Signature.Status -cne 'Valid' -or -not $Signature.SignerCertificate) {
    throw "Required signing failed to produce a valid Authenticode signature for $Path"
  }
}

function Find-SignTool {
  if ($env:SIGNTOOL) {
    if (-not (Test-Path -LiteralPath $env:SIGNTOOL)) {
      throw "SIGNTOOL path does not exist: $($env:SIGNTOOL)"
    }
    return $env:SIGNTOOL
  }
  $onPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
  if ($onPath) { return $onPath.Source }

  $roots = @()
  if (${env:ProgramFiles(x86)}) {
    $roots += (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin')
  }
  if ($env:ProgramFiles) {
    $roots += (Join-Path $env:ProgramFiles 'Windows Kits\10\bin')
  }

  foreach ($kits in $roots) {
    if (-not (Test-Path -LiteralPath $kits)) { continue }
    $found = Get-ChildItem -Path $kits -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
      Where-Object { $_.FullName -match '\\x64\\signtool\.exe$' } |
      Sort-Object FullName -Descending |
      Select-Object -First 1
    if ($found) { return $found.FullName }
  }
  throw 'signtool.exe not found (install the Windows 10/11 SDK or set SIGNTOOL)'
}

function Invoke-SignTool([string] $SignToolPath, [string[]] $Arguments) {
  & $SignToolPath @Arguments
  if ($LASTEXITCODE -ne 0) {
    throw "signtool $($Arguments[0]) failed with exit code $LASTEXITCODE"
  }
}

function Stage-SignPathArtifacts([string[]] $ResolvedFiles, [string] $StagingDir) {
  New-Item -ItemType Directory -Force -Path $StagingDir | Out-Null
  $hashLines = New-Object System.Collections.Generic.List[string]
  foreach ($file in $ResolvedFiles) {
    $leaf = Split-Path -Path $file -Leaf
    $dest = Join-Path $StagingDir $leaf
    if ($file -ne $dest) {
      Copy-Item -LiteralPath $file -Destination $dest -Force
    }
    $hash = (Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash.ToLowerInvariant()
    $hashLines.Add("$hash  $leaf")
  }
  $manifestPath = Join-Path $StagingDir 'SHA256SUMS.txt'
  [System.IO.File]::WriteAllLines($manifestPath, $hashLines.ToArray(), [System.Text.UTF8Encoding]::new($false))
  Write-Info "Staged $($ResolvedFiles.Count) SignPath artifact(s) in $StagingDir"
}

$azureVars = @(
  'AZURE_TENANT_ID',
  'AZURE_CLIENT_ID',
  'AZURE_CLIENT_SECRET',
  'AZURE_SIGNING_ENDPOINT',
  'AZURE_SIGNING_ACCOUNT',
  'AZURE_CERT_PROFILE'
)
$signPathVars = @('SIGNPATH_API_TOKEN', 'SIGNPATH_ORGANIZATION_ID', 'SIGNPATH_PROJECT_SLUG')

if ($CheckBuildEnvironment) {
  if ($Required -or $CheckOnly -or $Files -or $SignPathStagingDir) {
    throw '-CheckBuildEnvironment must be invoked standalone before compilation'
  }
  $secretNames = @('WINDOWS_CERTIFICATE', 'WINDOWS_CERTIFICATE_PASSWORD') + $azureVars + @('SIGNPATH_API_TOKEN')
  $leaked = @($secretNames | Where-Object { [Environment]::GetEnvironmentVariable($_) })
  if ($leaked.Count -gt 0) {
    throw "Compilation must not receive signing credentials ($($leaked -join ', ')); keep signing isolated in a post-build step"
  }
  exit 0
}

$haveCert = [bool]$env:WINDOWS_CERTIFICATE
$haveAzure = -not ($azureVars | Where-Object { -not [Environment]::GetEnvironmentVariable($_) })
$haveSignPath = [bool]$env:SIGNPATH_API_TOKEN

if ($Required -and -not $haveCert -and -not $haveAzure -and -not $haveSignPath) {
  throw 'Signing is required: configure WINDOWS_CERTIFICATE, complete AZURE_* variables, or SIGNPATH_API_TOKEN'
}

if ($CheckOnly) {
  if ($Files) { throw '-CheckOnly does not sign files' }
  if ($haveCert) { Write-Info 'Signing method configured: WINDOWS_CERTIFICATE (.pfx)' }
  elseif ($haveAzure) { Write-Info 'Signing method configured: Azure Trusted Signing' }
  elseif ($haveSignPath) { Write-Info 'Signing method configured: SignPath Foundation CI' }
  else { Write-Warn 'No signing credentials configured; builds will remain unsigned' }
  exit 0
}

if (-not $Files -or $Files.Count -eq 0) {
  throw 'At least one file path is required for signing or staging'
}

$resolvedFiles = @($Files | ForEach-Object { (Resolve-Path -LiteralPath $_).Path })

if ($SignPathStagingDir) {
  Stage-SignPathArtifacts -ResolvedFiles $resolvedFiles -StagingDir $SignPathStagingDir
}

if (-not $haveCert -and -not $haveAzure) {
  if ($haveSignPath) {
    Write-Info "SignPath Foundation mode active: local signtool skipped; submit staged artifacts via SignPath CI action ($($resolvedFiles -join ', '))"
    exit 0
  }
  Write-Warn "Windows signing secrets not set (WINDOWS_CERTIFICATE, AZURE_*, or SIGNPATH_API_TOKEN): leaving unsigned: $($resolvedFiles -join ', ')"
  exit 0
}

$signToolPath = Find-SignTool
$commonArgs = @('sign', '/v', '/fd', 'SHA256', '/td', 'SHA256', '/d', $Description, '/du', $DescriptionUrl)
$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) "hammerpdf-sign-$PID"
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

try {
  if ($haveCert) {
    Write-Info "Signing with WINDOWS_CERTIFICATE: $($resolvedFiles -join ', ')"
    $pfxPath = Join-Path $tmpDir 'cert.pfx'
    [System.IO.File]::WriteAllBytes($pfxPath, [Convert]::FromBase64String($env:WINDOWS_CERTIFICATE))
    $tsUrl = if ($env:WINDOWS_TIMESTAMP_URL) { $env:WINDOWS_TIMESTAMP_URL } else { 'http://timestamp.digicert.com' }
    $signArgs = $commonArgs + @('/tr', $tsUrl, '/f', $pfxPath)
    if ($env:WINDOWS_CERTIFICATE_PASSWORD) {
      $signArgs += @('/p', $env:WINDOWS_CERTIFICATE_PASSWORD)
    }
    Invoke-SignTool -SignToolPath $signToolPath -Arguments ($signArgs + $resolvedFiles)
  } else {
    Write-Info "Signing with Azure Trusted Signing ($($env:AZURE_SIGNING_ACCOUNT) / $($env:AZURE_CERT_PROFILE)): $($resolvedFiles -join ', ')"
    $pkgPath = Join-Path $tmpDir 'trusted-signing.zip'
    Invoke-WebRequest -Uri 'https://www.nuget.org/api/v2/package/Microsoft.Trusted.Signing.Client' -OutFile $pkgPath
    $clientDir = Join-Path $tmpDir 'client'
    Expand-Archive -Path $pkgPath -DestinationPath $clientDir -Force
    $dlib = Get-ChildItem -Path $clientDir -Recurse -Filter Azure.CodeSigning.Dlib.dll |
      Where-Object { $_.FullName -match '\\x64\\' } |
      Select-Object -First 1
    if (-not $dlib) {
      throw 'Azure.CodeSigning.Dlib.dll (x64) not found in Microsoft.Trusted.Signing.Client'
    }
    $metadataPath = Join-Path $tmpDir 'metadata.json'
    @{
      Endpoint               = $env:AZURE_SIGNING_ENDPOINT
      CodeSigningAccountName = $env:AZURE_SIGNING_ACCOUNT
      CertificateProfileName = $env:AZURE_CERT_PROFILE
    } | ConvertTo-Json | Set-Content -Path $metadataPath -Encoding utf8
    $tsUrl = if ($env:WINDOWS_TIMESTAMP_URL) { $env:WINDOWS_TIMESTAMP_URL } else { 'http://timestamp.acs.microsoft.com' }
    Invoke-SignTool -SignToolPath $signToolPath -Arguments ($commonArgs + @('/tr', $tsUrl, '/dlib', $dlib.FullName, '/dmdf', $metadataPath) + $resolvedFiles)
  }

  Invoke-SignTool -SignToolPath $signToolPath -Arguments (@('verify', '/pa', '/v') + $resolvedFiles)
  foreach ($file in $resolvedFiles) {
    $sig = Get-AuthenticodeSignature -LiteralPath $file
    Assert-AuthenticodeSignature -Signature $sig -Path $file
  }
}
finally {
  Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
}

exit 0
