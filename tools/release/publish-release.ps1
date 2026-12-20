# Builds bluearchive-rio in release mode, stages the Windows release executable and its SHA-256
# file, and idempotently creates or updates the corresponding Forgejo Release with both assets.
#
# Uses local $env:FORGEJO_TOKEN when set; otherwise transfers staged assets to RemoteHost (dev)
# via scp/ssh (BatchMode), reads FORGEJO_TOKEN from ~/.config/.secrets on the remote host
# without printing secrets, and deletes both remote /tmp and local %TEMP% staging directories
# immediately on completion or failure.
param(
  [string]$Tag = '',
  [string]$RepositoryUrl = 'https://git.sis.jp/miyabisun/bluearchive-rio',
  [string]$RemoteHost = 'dev',
  [switch]$SkipBuild,
  [string]$Name = '',
  [string]$Body = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

$manifest = [IO.File]::ReadAllText((Join-Path $root 'Cargo.toml'))
$verMatch = [regex]::Match($manifest, '\[package\]\r?\nname = "bluearchive-rio"\r?\nversion = "([0-9.]+)"')
if (-not $verMatch.Success) { throw "Cargo.toml names no version of bluearchive-rio" }
$version = $verMatch.Groups[1].Value

if ([string]::IsNullOrWhiteSpace($Tag)) {
  $Tag = "v$version"
}
if ($Tag -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+$') {
  throw "Invalid release tag format (expected vX.Y.Z): $Tag"
}
if ([string]::IsNullOrWhiteSpace($Name)) {
  $Name = $Tag
}

$repoClean = $RepositoryUrl.Trim().TrimEnd('/')
$repoMatch = [regex]::Match($repoClean, '^(https?://[^/]+)/([^/]+)/([^/]+)$')
if (-not $repoMatch.Success) {
  throw "RepositoryUrl must be https://<host>/<owner>/<repo>: $RepositoryUrl"
}
$forgejoBase = $repoMatch.Groups[1].Value
$owner = $repoMatch.Groups[2].Value
$repoName = $repoMatch.Groups[3].Value
$apiBase = "$forgejoBase/api/v1/repos/$owner/$repoName"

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

$exeAsset = 'bluearchive-rio-x86_64-pc-windows-msvc.exe'
$shaAsset = "$exeAsset.sha256"
$runId = [Guid]::NewGuid().ToString('N')
$stageDir = Join-Path $env:TEMP ("bluearchive-rio-release-$runId")
$remoteDir = "/tmp/bluearchive-rio-release-$runId"
$remoteCreated = $false
$utf8NoBom = New-Object Text.UTF8Encoding $false

function Format-CurlConfigHeader([string]$token) {
  $escaped = $token.Replace('\', '\\').Replace('"', '\"')
  return "header = `"Authorization: token $escaped`"`n"
}

function Invoke-LocalCurl([string]$authCfg, [string[]]$curlArgs, [string]$outFile) {
  $allArgs = @('-sS', '-K', $authCfg, '-o', $outFile, '-w', '%{http_code}') + $curlArgs
  $code = & curl.exe @allArgs
  if ($LASTEXITCODE -ne 0) {
    throw "curl.exe failed with exit code $LASTEXITCODE"
  }
  return ($code | Out-String).Trim()
}

try {
  New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

  $exeStage = Join-Path $stageDir $exeAsset
  $shaStage = Join-Path $stageDir $shaAsset
  Copy-Item -LiteralPath $built -Destination $exeStage -Force

  $sha256 = (Get-FileHash -LiteralPath $exeStage -Algorithm SHA256).Hash.ToLowerInvariant()
  # Matches src/update.rs verified() and standard sha256sum format.
  [IO.File]::WriteAllText($shaStage, "$sha256  $exeAsset`n", $utf8NoBom)

  $localToken = $env:FORGEJO_TOKEN
  $releaseUrl = "$repoClean/releases/tag/$Tag"

  if (-not [string]::IsNullOrWhiteSpace($localToken)) {
    $authCfg = Join-Path $stageDir 'auth.cfg'
    $respFile = Join-Path $stageDir 'resp.json'
    [IO.File]::WriteAllText($authCfg, (Format-CurlConfigHeader $localToken), $utf8NoBom)

    $status = Invoke-LocalCurl $authCfg @("$apiBase/releases/tags/$Tag") $respFile
    if ($status -eq '404') {
      $payloadFile = Join-Path $stageDir 'create.json'
      $payload = @{
        tag_name   = $Tag
        name       = $Name
        body       = $Body
        draft      = $false
        prerelease = $false
      } | ConvertTo-Json -Compress
      [IO.File]::WriteAllText($payloadFile, $payload, $utf8NoBom)
      $status = Invoke-LocalCurl $authCfg @(
        '-X', 'POST',
        '-H', 'Content-Type: application/json',
        '--data-binary', "@$payloadFile",
        "$apiBase/releases"
      ) $respFile
      if ($status -ne '201' -and $status -ne '200') {
        $errText = [IO.File]::ReadAllText($respFile)
        throw "Failed to create Forgejo release $Tag (HTTP $status): $errText"
      }
    } elseif ($status -ne '200') {
      $errText = [IO.File]::ReadAllText($respFile)
      throw "Failed to query Forgejo release $Tag (HTTP $status): $errText"
    }

    $release = [IO.File]::ReadAllText($respFile) | ConvertFrom-Json
    $releaseId = $release.id
    if (-not $releaseId) { throw "Forgejo release response missing id" }
    if ($release.html_url) { $releaseUrl = $release.html_url }

    $status = Invoke-LocalCurl $authCfg @("$apiBase/releases/$releaseId/assets") $respFile
    if ($status -ne '200') {
      $errText = [IO.File]::ReadAllText($respFile)
      throw "Failed to list release assets (HTTP $status): $errText"
    }
    $assets = @([IO.File]::ReadAllText($respFile) | ConvertFrom-Json)
    foreach ($asset in $assets) {
      if ($asset -and ($asset.name -eq $exeAsset -or $asset.name -eq $shaAsset)) {
        $delStatus = Invoke-LocalCurl $authCfg @('-X', 'DELETE', "$apiBase/releases/$releaseId/assets/$($asset.id)") $respFile
        if ($delStatus -ne '204' -and $delStatus -ne '200') {
          $errText = [IO.File]::ReadAllText($respFile)
          throw "Failed to delete existing asset $($asset.name) (HTTP $delStatus): $errText"
        }
      }
    }

    foreach ($pair in @(@($exeAsset, $exeStage), @($shaAsset, $shaStage))) {
      $assetName, $assetPath = $pair
      $encodedName = [Uri]::EscapeDataString($assetName)
      $upStatus = Invoke-LocalCurl $authCfg @(
        '-X', 'POST',
        '-F', "attachment=@$assetPath",
        "$apiBase/releases/$releaseId/assets?name=$encodedName"
      ) $respFile
      if ($upStatus -ne '201' -and $upStatus -ne '200') {
        $errText = [IO.File]::ReadAllText($respFile)
        throw "Failed to upload asset $assetName (HTTP $upStatus): $errText"
      }
    }
  } else {
    $bodyFile = Join-Path $stageDir 'body.txt'
    $nameFile = Join-Path $stageDir 'name.txt'
    $scriptFile = Join-Path $stageDir 'publish.sh'
    [IO.File]::WriteAllText($bodyFile, $Body, $utf8NoBom)
    [IO.File]::WriteAllText($nameFile, $Name, $utf8NoBom)

    $remoteScript = @'
#!/usr/bin/env bash
set -euo pipefail

REMOTE_DIR="$1"
API_BASE="$2"
TAG="$3"
EXE_ASSET="$4"
SHA_ASSET="$5"

cleanup() {
  rm -rf -- "$REMOTE_DIR"
}
trap cleanup EXIT

if [ -f "$HOME/.config/.secrets" ]; then
  # shellcheck disable=SC1091
  source "$HOME/.config/.secrets"
fi
if [ -z "${FORGEJO_TOKEN:-}" ]; then
  echo "FORGEJO_TOKEN is not set in ~/.config/.secrets" >&2
  exit 1
fi

AUTH_CFG="$REMOTE_DIR/auth.cfg"
umask 077
python3 - "$AUTH_CFG" <<'PY'
import os, sys
token = os.environ["FORGEJO_TOKEN"]
escaped = token.replace("\\", "\\\\").replace('"', '\\"')
with open(sys.argv[1], "w", encoding="utf-8") as f:
    f.write(f'header = "Authorization: token {escaped}"\n')
PY

RESP="$REMOTE_DIR/resp.json"
STATUS=$(curl -sS -K "$AUTH_CFG" -o "$RESP" -w '%{http_code}' "$API_BASE/releases/tags/$TAG")
if [ "$STATUS" = "404" ]; then
  PAYLOAD="$REMOTE_DIR/create.json"
  jq -n \
    --arg tag "$TAG" \
    --rawfile name "$REMOTE_DIR/name.txt" \
    --rawfile body "$REMOTE_DIR/body.txt" \
    '{tag_name: $tag, name: $name, body: $body, draft: false, prerelease: false}' > "$PAYLOAD"
  STATUS=$(curl -sS -K "$AUTH_CFG" -X POST \
    -H 'Content-Type: application/json' \
    --data-binary "@$PAYLOAD" \
    -o "$RESP" -w '%{http_code}' \
    "$API_BASE/releases")
  if [ "$STATUS" != "201" ] && [ "$STATUS" != "200" ]; then
    echo "Failed to create release $TAG (HTTP $STATUS)" >&2
    cat "$RESP" >&2
    exit 1
  fi
elif [ "$STATUS" != "200" ]; then
  echo "Failed to query release $TAG (HTTP $STATUS)" >&2
  cat "$RESP" >&2
  exit 1
fi

RELEASE_ID=$(jq -r '.id // empty' "$RESP")
HTML_URL=$(jq -r '.html_url // empty' "$RESP")
if [ -z "$RELEASE_ID" ]; then
  echo "Forgejo release response missing id" >&2
  exit 1
fi

STATUS=$(curl -sS -K "$AUTH_CFG" -o "$RESP" -w '%{http_code}' "$API_BASE/releases/$RELEASE_ID/assets")
if [ "$STATUS" != "200" ]; then
  echo "Failed to list release assets (HTTP $STATUS)" >&2
  cat "$RESP" >&2
  exit 1
fi

while IFS= read -r asset_id; do
  [ -z "$asset_id" ] && continue
  DEL_STATUS=$(curl -sS -K "$AUTH_CFG" -X DELETE -o "$RESP" -w '%{http_code}' "$API_BASE/releases/$RELEASE_ID/assets/$asset_id")
  if [ "$DEL_STATUS" != "204" ] && [ "$DEL_STATUS" != "200" ]; then
    echo "Failed to delete existing asset $asset_id (HTTP $DEL_STATUS)" >&2
    cat "$RESP" >&2
    exit 1
  fi
done < <(jq -r --arg a "$EXE_ASSET" --arg b "$SHA_ASSET" '.[] | select(.name == $a or .name == $b) | .id' "$RESP")

for asset in "$EXE_ASSET" "$SHA_ASSET"; do
  UP_STATUS=$(curl -sS -K "$AUTH_CFG" -X POST \
    -F "attachment=@$REMOTE_DIR/$asset" \
    -o "$RESP" -w '%{http_code}' \
    "$API_BASE/releases/$RELEASE_ID/assets?name=$asset")
  if [ "$UP_STATUS" != "201" ] && [ "$UP_STATUS" != "200" ]; then
    echo "Failed to upload asset $asset (HTTP $UP_STATUS)" >&2
    cat "$RESP" >&2
    exit 1
  fi
done

printf '%s\n' "$HTML_URL"
'@
    $remoteScriptLf = $remoteScript.Replace("`r`n", "`n")
    [IO.File]::WriteAllText($scriptFile, $remoteScriptLf, $utf8NoBom)

    & ssh -n -o BatchMode=yes $RemoteHost "mkdir -p -m 700 '$remoteDir'"
    if ($LASTEXITCODE -ne 0) { throw "Failed to create remote staging dir on $RemoteHost" }
    $remoteCreated = $true

    & scp -q -o BatchMode=yes $exeStage $shaStage $bodyFile $nameFile $scriptFile "${RemoteHost}:${remoteDir}/"
    if ($LASTEXITCODE -ne 0) { throw "Failed to copy release assets to $RemoteHost" }

    $remoteOut = & ssh -n -o BatchMode=yes $RemoteHost "bash '$remoteDir/publish.sh' '$remoteDir' '$apiBase' '$Tag' '$exeAsset' '$shaAsset'"
    if ($LASTEXITCODE -ne 0) { throw "Remote Forgejo release publication failed on $RemoteHost (exit $LASTEXITCODE)" }
    $remoteCreated = $false

    $remoteUrl = ($remoteOut | Out-String).Trim()
    if (-not [string]::IsNullOrWhiteSpace($remoteUrl)) {
      $releaseUrl = $remoteUrl
    }
  }

  Write-Output ("published bluearchive-rio {0} -> {1} (sha256: {2})" -f $Tag, $releaseUrl, $sha256)
} finally {
  if ($remoteCreated) {
    try {
      & ssh -n -o BatchMode=yes $RemoteHost "rm -rf -- '$remoteDir'" 2>$null
    } catch {}
  }
  if (Test-Path -LiteralPath $stageDir) {
    Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
  }
}
