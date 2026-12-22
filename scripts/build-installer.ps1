<#
.SYNOPSIS
Builds the Jarvis Windows installers (MSI + NSIS) with the jarvisd daemon bundled next to the UI executable.

.DESCRIPTION
1. Builds the Copilot SDK sidecar (sidecars/copilot-bridge).
2. Builds jarvisd in release mode.
3. Copies jarvisd.exe next to the Tauri release executable
   (apps\jarvis-ui\src-tauri\target\release\) and into the repo-level target\release folder.
4. Runs `tauri build` to produce the .msi and NSIS .exe installers.
5. Prints the exact installer output paths.

At runtime the release Jarvis.exe checks 127.0.0.1:4789 and, if nothing is listening, spawns
jarvisd.exe (found next to Jarvis.exe or under resources\) hidden. Place jarvis.toml, .env and
sidecars\copilot-bridge\dist next to jarvisd.exe in the install folder so the daemon finds them
(its working directory is the install folder).
#>
$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path "$PSScriptRoot\..").Path
Set-Location $RepoRoot

function Assert-LastExit([string]$step) {
    if ($LASTEXITCODE -ne 0) {
        throw "Step failed: $step (exit code $LASTEXITCODE)"
    }
}

if (-not (Test-Path "$RepoRoot\node_modules")) {
    Write-Host "[0/4] Installing npm dependencies..."
    npm install
    Assert-LastExit "npm install"
}

Write-Host "[1/4] Building Copilot SDK sidecar..."
npm run sidecar:build
Assert-LastExit "npm run sidecar:build"

Write-Host "[2/4] Building jarvisd (release)..."
cargo build --release -p jarvisd
Assert-LastExit "cargo build --release -p jarvisd"

$daemonExe = "$RepoRoot\target\release\jarvisd.exe"
if (-not (Test-Path $daemonExe)) {
    throw "jarvisd.exe not found at $daemonExe"
}

Write-Host "[3/4] Staging jarvisd.exe next to the Tauri release executable..."
$uiRelease = "$RepoRoot\apps\jarvis-ui\src-tauri\target\release"
New-Item -ItemType Directory -Force -Path $uiRelease | Out-Null
Copy-Item -Force $daemonExe "$uiRelease\jarvisd.exe"
Write-Host "  Copied to $uiRelease\jarvisd.exe"

Write-Host "[4/4] Building Tauri installers (MSI + NSIS)..."
npm --prefix apps/jarvis-ui run tauri build
Assert-LastExit "tauri build"

$bundleRoots = @(
    "$RepoRoot\apps\jarvis-ui\src-tauri\target\release\bundle",
    "$RepoRoot\target\release\bundle"
)
Write-Host ""
Write-Host "Installers:"
$found = $false
foreach ($root in $bundleRoots) {
    if (Test-Path $root) {
        $files = Get-ChildItem -Path $root -Recurse -Include *.msi, *.exe -File |
            Where-Object { $_.FullName -match "\\(msi|nsis)\\" }
        foreach ($f in $files) {
            Write-Host "  $($f.FullName)"
            $found = $true
        }
    }
}
if (-not $found) {
    Write-Warning "No installer files found under the expected bundle folders."
}
