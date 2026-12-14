# Builds the Windows release into target/dist/:
#   AIODownloadManager-<version>-setup.exe     the installer (tools/installer/aio-download-manager.iss)
#   AIODownloadManager-<version>-portable.zip  the same programs with a `data` folder (portable
#                                                 mode: settings beside the exe, no registry)
#   AIODownloadManager-<version>-x64.zip       the same programs, data in %APPDATA% as installed
#   SHA256SUMS.txt
# Needs Inno Setup 6 (ISCC.exe on PATH, in $env:ISCC, or in its default folders).
# Code signing: set $env:AIO_SIGN_COMMAND to a signtool command line with $f for the file, e.g.
#   signtool sign /fd sha256 /tr http://timestamp.digicert.com /td sha256 /a $f
# Inno Setup then signs the programs (in place, so the zip carries them signed too), the
# installer and its uninstaller.
param([switch]$NoBuild, [string]$SignCommand = $env:AIO_SIGN_COMMAND)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$dist = Join-Path $root "target\dist"
$bin = Join-Path $root "target\release"

$cargo = Get-Content (Join-Path $root "Cargo.toml") -Raw
$version = [regex]::Match($cargo, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $version) { throw "no version in Cargo.toml" }

if (-not $NoBuild) {
  # The build machine's paths out of the programs (#25): panic locations and debug info say
  # "cargo\..." for cargo's folder and "aio\..." for this checkout (shorter, and no user name).
  # Encoded flags, as those paths may hold spaces.
  $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
  $env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$cargoHome=cargo" + [char]0x1f + "--remap-path-prefix=$root=aio"
  try {
    & cargo build --release -p aio-app -p aio-nmhost -p aio-cli -p aio-mcp
    if ($LASTEXITCODE) { throw "cargo build failed" }
  } finally {
    Remove-Item Env:CARGO_ENCODED_RUSTFLAGS
  }
}
& (Join-Path $root "tools\extension\pack.ps1") | Out-Null

# The installer's languages (tools/installer/languages.py writes them; committed, so no key needed).
if (-not (Test-Path (Join-Path $PSScriptRoot "languages.iss"))) { throw "run python tools/installer/languages.py first" }

$iscc = @($env:ISCC, (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source,
  "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
  "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe") |
  Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $iscc) { throw "Inno Setup 6 (ISCC.exe) not found" }

# tdln (Add Telegram's separate program) ships beside the app; its binary is not in git.
if (-not (Test-Path (Join-Path $root "tools\tdln\tdln.exe"))) { throw "tools\tdln\tdln.exe not found: copy tdln there first (its LICENSE/NOTICE in that folder ship with it)" }

New-Item -ItemType Directory -Force $dist | Out-Null
$isccArgs = @("/Qp", "/DAppVersion=$version")
if ($SignCommand) { $isccArgs += @("/DSign", "/Saiosign=$SignCommand") }
& $iscc @isccArgs (Join-Path $PSScriptRoot "aio-download-manager.iss")
if ($LASTEXITCODE) { throw "ISCC failed" }

# The zips: the same programs; the portable one adds a `data` folder next to the exe, which
# switches the app to portable mode. The plain zip keeps its data in %APPDATA% as installed.
function New-Zip([string]$name, [bool]$portable) {
  $stage = Join-Path $dist "stage\$name"
  if (Test-Path $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
  New-Item -ItemType Directory -Force $stage | Out-Null
  foreach ($exe in "aio-download-manager.exe", "aio-download-manager-nmhost.exe", "aio-download-manager-cli.exe", "aio-download-manager-mcp.exe") {
    Copy-Item (Join-Path $bin $exe) $stage
  }
  # Cargo's program, shipped under the app's name (the installer installs it under this name too).
  Move-Item (Join-Path $stage "aio-download-manager.exe") (Join-Path $stage "AIO Download Manager.exe")
  New-Item -ItemType Directory -Force (Join-Path $stage "extension") | Out-Null
  Copy-Item (Join-Path $root "target\extension\chromium") (Join-Path $stage "extension\chromium") -Recurse
  Copy-Item (Join-Path $root "target\extension\aio-firefox.xpi") (Join-Path $stage "extension")
  Copy-Item (Join-Path $root "LICENSE") (Join-Path $stage "LICENSE.txt")
  Copy-Item (Join-Path $root "ATTRIBUTION.md") (Join-Path $stage "ATTRIBUTION.txt")
  Copy-Item (Join-Path $root "tools\tdln\tdln.exe") $stage
  Copy-Item (Join-Path $root "tools\tdln\LICENSE") (Join-Path $stage "tdln-LICENSE.txt")
  Copy-Item (Join-Path $root "tools\tdln\NOTICE") (Join-Path $stage "tdln-NOTICE.txt")
  if ($portable) {
    New-Item -ItemType Directory -Force (Join-Path $stage "data") | Out-Null
    Set-Content -Encoding utf8 (Join-Path $stage "data\README.txt") @"
This folder makes AIO Download Manager portable: the download list and settings are kept
here instead of in your profile, and nothing is written to the registry. Delete the folder to
use the profile instead. Browser integration needs the installer.
"@
  }
  $zip = Join-Path $dist "$name.zip"
  if (Test-Path $zip) { Remove-Item -LiteralPath $zip -Force }
  # Freshly copied programs can be held for a moment by an antivirus scan: retry.
  foreach ($try in 1..10) {
    try {
      # Entries under the folder's name, with "/" as zip requires (Windows PowerShell's
      # CreateFromDirectory writes "\", which other systems' tools take as part of the name).
      $base = Split-Path -Parent $stage
      $archive = [System.IO.Compression.ZipFile]::Open($zip, [System.IO.Compression.ZipArchiveMode]::Create)
      try {
        foreach ($f in Get-ChildItem -LiteralPath $stage -Recurse -File | Sort-Object FullName) {
          $entry = $f.FullName.Substring($base.Length).TrimStart('\', '/').Replace('\', '/')
          [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $f.FullName,
            $entry, [System.IO.Compression.CompressionLevel]::Optimal)
        }
      } finally { $archive.Dispose() }
      break
    } catch {
      if (Test-Path $zip) { Remove-Item -LiteralPath $zip -Force }
      if ($try -eq 10) { throw }
      Start-Sleep -Seconds 2
    }
  }
}
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
New-Zip "AIODownloadManager-$version-portable" $true
New-Zip "AIODownloadManager-$version-x64" $false
Remove-Item -LiteralPath (Join-Path $dist "stage") -Recurse -Force

$files = Get-ChildItem $dist -File | Where-Object { $_.Name -like "AIODownloadManager-$version-*" }
$files | ForEach-Object { "{0}  {1}" -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name } |
  Set-Content -Encoding ascii (Join-Path $dist "SHA256SUMS.txt")
$files | ForEach-Object { "{0}  {1:N1} MB" -f $_.Name, ($_.Length / 1MB) }
