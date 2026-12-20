# Builds bluearchive-rio locally in release mode and safely replaces the installed Windows
# executable (%LOCALAPPDATA%\Programs\bluearchive-rio\bluearchive-rio.exe by default).
# If an instance from that exact install path is running, asks its window to close first so
# SQLite and settings flush cleanly, replaces the binary via .new/.old staging with rollback
# on failure, and starts it again from its install folder (windows-link detects the new
# window automatically via SHELLHOOK).
param(
  [string]$InstallPath = (Join-Path $env:LOCALAPPDATA 'Programs\bluearchive-rio\bluearchive-rio.exe'),
  [switch]$SkipBuild,
  [switch]$NoStart,
  [switch]$AlwaysStart
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

$manifest = [IO.File]::ReadAllText((Join-Path $root 'Cargo.toml'))
$verMatch = [regex]::Match($manifest, '\[package\]\r?\nname = "bluearchive-rio"\r?\nversion = "([0-9.]+)"')
if (-not $verMatch.Success) { throw "Cargo.toml names no version of bluearchive-rio" }
$version = $verMatch.Groups[1].Value

if (-not $SkipBuild) {
  Push-Location $root
  try {
    & cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release --locked failed (exit $LASTEXITCODE)" }
  } finally {
    Pop-Location
  }
}

$built = Join-Path $root 'target\release\bluearchive-rio.exe'
if (-not (Test-Path -LiteralPath $built)) {
  throw "Release binary not found: $built"
}

$installFull = [IO.Path]::GetFullPath($InstallPath)
$installDir = Split-Path -Parent $installFull
if (-not (Test-Path -LiteralPath $installDir)) {
  New-Item -ItemType Directory -Path $installDir -Force | Out-Null
}

function Get-InstalledRioProcesses([string]$targetFull) {
  @(Get-CimInstance Win32_Process -Filter "Name = 'bluearchive-rio.exe'" | Where-Object {
    $_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath) -ieq $targetFull)
  })
}

$running = @(Get-InstalledRioProcesses $installFull)
$wasRunning = ($running.Count -gt 0)

if ($wasRunning) {
  foreach ($procInfo in $running) {
    $proc = Get-Process -Id $procInfo.ProcessId -ErrorAction SilentlyContinue
    if ($proc) {
      $null = $proc.CloseMainWindow()
    }
  }
  $deadline = (Get-Date).AddSeconds(5)
  while ((Get-Date) -lt $deadline) {
    if (@(Get-InstalledRioProcesses $installFull).Count -eq 0) { break }
    Start-Sleep -Milliseconds 200
  }
  $remaining = @(Get-InstalledRioProcesses $installFull)
  foreach ($procInfo in $remaining) {
    Stop-Process -Id $procInfo.ProcessId -Force -ErrorAction SilentlyContinue
  }
  $deadline = (Get-Date).AddSeconds(5)
  while ((Get-Date) -lt $deadline) {
    if (@(Get-InstalledRioProcesses $installFull).Count -eq 0) { break }
    Start-Sleep -Milliseconds 200
  }
  if (@(Get-InstalledRioProcesses $installFull).Count -gt 0) {
    throw "Could not stop running bluearchive-rio.exe at $installFull"
  }
}

$staged = [IO.Path]::ChangeExtension($installFull, '.new')
$backup = [IO.Path]::ChangeExtension($installFull, '.old')

Copy-Item -LiteralPath $built -Destination $staged -Force
if (Test-Path -LiteralPath $backup) {
  try { Remove-Item -LiteralPath $backup -Force } catch {}
}

$movedOld = $false
if (Test-Path -LiteralPath $installFull) {
  Move-Item -LiteralPath $installFull -Destination $backup -Force
  $movedOld = $true
}

try {
  Move-Item -LiteralPath $staged -Destination $installFull -Force
} catch {
  if ($movedOld -and (Test-Path -LiteralPath $backup) -and (-not (Test-Path -LiteralPath $installFull))) {
    try { Move-Item -LiteralPath $backup -Destination $installFull -Force } catch {}
  }
  throw
}

if (Test-Path -LiteralPath $backup) {
  try { Remove-Item -LiteralPath $backup -Force } catch {}
}

$started = $false
if ((-not $NoStart) -and ($wasRunning -or $AlwaysStart)) {
  Start-Process -FilePath $installFull -WorkingDirectory $installDir
  $started = $true
}

$hash = (Get-FileHash -LiteralPath $installFull -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Output ("deployed bluearchive-rio v{0} -> {1} (sha256: {2}, restarted: {3})" -f $version, $installFull, $hash, $started)
