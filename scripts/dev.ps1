<#
.SYNOPSIS
Starts jarvisd in foreground mode and launches the jarvis-ui Tauri desktop app for local Windows development.
#>
$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path "$PSScriptRoot\..").Path
Set-Location $RepoRoot

if (-not (Test-Path ".env")) {
    Copy-Item ".env.example" ".env"
    Write-Host "Created .env from .env.example - remember to add your API keys."
}
if (-not (Test-Path "jarvis.toml")) {
    Copy-Item "jarvis.toml.example" "jarvis.toml"
}

$depsStamp = "$RepoRoot\node_modules\.jarvis-deps.stamp"
$depManifests = @(
    "$RepoRoot\package.json",
    "$RepoRoot\package-lock.json",
    "$RepoRoot\apps\jarvis-ui\package.json",
    "$RepoRoot\apps\jarvis-ui\package-lock.json",
    "$RepoRoot\sidecars\copilot-bridge\package.json"
)
$needsNpmInstall = (-not (Test-Path "$RepoRoot\node_modules")) -or (-not (Test-Path $depsStamp))
if (-not $needsNpmInstall) {
    $stampTime = (Get-Item $depsStamp).LastWriteTimeUtc
    foreach ($manifest in $depManifests) {
        if ((Test-Path $manifest) -and ((Get-Item $manifest).LastWriteTimeUtc -gt $stampTime)) {
            $needsNpmInstall = $true
            break
        }
    }
}
if ($needsNpmInstall) {
    Write-Host "Syncing npm dependencies..."
    npm install
    if ($LASTEXITCODE -ne 0) {
        throw "npm install failed with exit code $LASTEXITCODE"
    }
    if ((Test-Path "$RepoRoot\apps\jarvis-ui\package-lock.json") -and (-not (Test-Path "$RepoRoot\node_modules\mermaid")) -and (-not (Test-Path "$RepoRoot\apps\jarvis-ui\node_modules\mermaid"))) {
        npm --prefix apps\jarvis-ui install
        if ($LASTEXITCODE -ne 0) {
            throw "npm --prefix apps\jarvis-ui install failed with exit code $LASTEXITCODE"
        }
    }
    $stampDir = Split-Path -Parent $depsStamp
    if (-not (Test-Path $stampDir)) {
        New-Item -ItemType Directory -Path $stampDir -Force | Out-Null
    }
    Set-Content -Path $depsStamp -Value ([DateTime]::UtcNow.ToString("o")) -Encoding Ascii
}
$sidecarSrc = "$RepoRoot\sidecars\copilot-bridge\src\index.ts"
$sidecarDist = "$RepoRoot\sidecars\copilot-bridge\dist\index.js"
if ((-not (Test-Path $sidecarDist)) -or ((Get-Item $sidecarSrc).LastWriteTimeUtc -gt (Get-Item $sidecarDist).LastWriteTimeUtc)) {
    Write-Host "Building Copilot SDK sidecar..."
    npm run sidecar:build
}

Write-Host "Starting jarvisd daemon..."
$daemon = Start-Process -FilePath "cargo" -ArgumentList "run -p jarvisd -- run --config jarvis.toml" -PassThru -NoNewWindow

try {
    Start-Sleep -Seconds 2
    Write-Host "Launching jarvis-ui (Tauri v2 + React)..."
    Push-Location "apps\jarvis-ui"
    npm run tauri -- dev
    Pop-Location
} finally {
    if ($daemon -and -not $daemon.HasExited) {
        Write-Host "Stopping jarvisd..."
        Stop-Process -Id $daemon.Id -Force -ErrorAction SilentlyContinue
    }
}
