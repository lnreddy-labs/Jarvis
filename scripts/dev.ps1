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

if (-not (Test-Path "$RepoRoot\node_modules")) {
    npm install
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
