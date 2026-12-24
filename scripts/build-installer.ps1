<#
.SYNOPSIS
Builds the Jarvis Windows installers (MSI + NSIS) and stages the jarvisd daemon and runtime payload next to the Tauri release executable.

.DESCRIPTION
1. Imports the Visual Studio MSVC build environment (`Import-MsvcBuildEnv` via `vswhere.exe` / `vcvars64.bat`)
   so native C/C++ build scripts (`ring`, `libsqlite3-sys`) and `tauri build` succeed even when
   `coreutils\link.exe` is earlier on PATH (`.cargo/config.toml` also pins `rust-lld` for fast MSVC linking).
2. Ensures npm workspace dependencies are installed and builds the Copilot SDK sidecar (`sidecars/copilot-bridge/dist/index.js`).
3. Builds `jarvisd.exe` in release mode (`cargo build --release -p jarvisd`).
4. Stages the runtime payload into `apps\jarvis-ui\src-tauri\target\release\`:
   - `jarvisd.exe`
   - `sidecars\copilot-bridge\dist\index.js` (+ `sidecars\copilot-bridge\package.json`)
   - `agents\`
   - `jarvis.toml.example` (and `.env.example` if present)
5. Runs `npm --prefix apps/jarvis-ui run tauri -- build` to produce the `.msi` and NSIS `.exe` installers.
6. Prints the exact installer output paths.

NOTE: At runtime, release `Jarvis.exe` / `jarvis-ui.exe` checks `127.0.0.1:4789` and, if nothing is listening,
spawns `jarvisd.exe run` (found next to the executable or under `resources\`) with its working directory set
to the executable folder. Because `apps/jarvis-ui/src-tauri/tauri.conf.json` currently packages only the
desktop shell executable into the MSI/NSIS bundle, either copy the staged payload (`jarvisd.exe`,
`sidecars\copilot-bridge\dist\index.js` + `node_modules`, `agents\`, `jarvis.toml`) into the install folder
OR install `jarvisd.exe` as a 24/7 Windows Service via `scripts\install-windows-service.ps1`.

.PARAMETER SkipTauriBuild
Stage `jarvisd.exe`, sidecar, `agents/`, and `jarvis.toml.example` without invoking `tauri build`.
#>
param(
    [switch]$SkipTauriBuild
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path "$PSScriptRoot\..").Path
Set-Location $RepoRoot

function Assert-LastExit([string]$step) {
    if ($LASTEXITCODE -ne 0) {
        throw "Step failed: $step (exit code $LASTEXITCODE)"
    }
}

function Import-MsvcBuildEnv {
    if ($env:LIB -and (Get-Command "cl.exe" -ErrorAction SilentlyContinue)) {
        Write-Host "MSVC build environment already active."
        return
    }

    $candidates = New-Object System.Collections.Generic.List[string]
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $installPath = (& $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null | Select-Object -First 1)
        if ($installPath) {
            $candidates.Add((Join-Path $installPath "VC\Auxiliary\Build\vcvars64.bat"))
        }
    }
    foreach ($root in @("${env:ProgramFiles(x86)}\Microsoft Visual Studio", "${env:ProgramFiles}\Microsoft Visual Studio")) {
        foreach ($year in @("2022", "2019")) {
            foreach ($edition in @("BuildTools", "Community", "Professional", "Enterprise")) {
                $candidates.Add((Join-Path $root "$year\$edition\VC\Auxiliary\Build\vcvars64.bat"))
            }
        }
    }

    $vcvars = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $vcvars) {
        Write-Warning "Visual Studio vcvars64.bat not found. Ensure MSVC Build Tools (Desktop development with C++) are installed; .cargo/config.toml will still use rust-lld for Rust linking."
        return
    }

    $envLines = & cmd.exe /d /c "call `"$vcvars`" >nul 2>&1 && set"
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Failed to import MSVC environment from '$vcvars' (exit code $LASTEXITCODE)."
        return
    }

    $keysToImport = @(
        "PATH", "LIB", "LIBPATH", "INCLUDE",
        "VCINSTALLDIR", "VCToolsInstallDir", "VCToolsVersion",
        "WindowsSdkDir", "WindowsSDKVersion", "UniversalCRTSdkDir", "UCRTVersion", "VSCMD_VER"
    )
    foreach ($line in $envLines) {
        $eq = $line.IndexOf('=')
        if ($eq -le 0) { continue }
        $name = $line.Substring(0, $eq)
        if ($keysToImport -contains $name) {
            $val = $line.Substring($eq + 1)
            [Environment]::SetEnvironmentVariable($name, $val, "Process")
        }
    }
    Write-Host "Imported MSVC build environment from $vcvars (linker: rust-lld via .cargo/config.toml)."
}

Import-MsvcBuildEnv

if (-not (Test-Path "$RepoRoot\node_modules")) {
    Write-Host "[0/4] Installing npm workspace dependencies..."
    npm install
    Assert-LastExit "npm install"
}

Write-Host "[1/4] Building Copilot SDK sidecar..."
npm run sidecar:build
Assert-LastExit "npm run sidecar:build"

$sidecarEntry = Join-Path $RepoRoot "sidecars\copilot-bridge\dist\index.js"
if (-not (Test-Path $sidecarEntry)) {
    throw "Copilot SDK sidecar output not found at $sidecarEntry"
}

Write-Host "[2/4] Building jarvisd (release)..."
cargo build --release -p jarvisd
Assert-LastExit "cargo build --release -p jarvisd"

$daemonExe = Join-Path $RepoRoot "target\release\jarvisd.exe"
if (-not (Test-Path $daemonExe)) {
    throw "jarvisd.exe not found at $daemonExe"
}

Write-Host "[3/4] Staging jarvisd.exe and runtime payload into Tauri release folder..."
$uiRelease = Join-Path $RepoRoot "apps\jarvis-ui\src-tauri\target\release"
New-Item -ItemType Directory -Force -Path $uiRelease | Out-Null

Copy-Item -Force $daemonExe (Join-Path $uiRelease "jarvisd.exe")
Write-Host "  Staged jarvisd.exe -> $uiRelease\jarvisd.exe"

# Stage Copilot SDK sidecar compiled dist + package.json
$stagedSidecarDir = Join-Path $uiRelease "sidecars\copilot-bridge"
$stagedSidecarDist = Join-Path $stagedSidecarDir "dist"
if (Test-Path $stagedSidecarDist) {
    Remove-Item -Recurse -Force $stagedSidecarDist
}
New-Item -ItemType Directory -Force -Path $stagedSidecarDist | Out-Null
Copy-Item -Recurse -Force (Join-Path $RepoRoot "sidecars\copilot-bridge\dist\*") $stagedSidecarDist
$sidecarPkg = Join-Path $RepoRoot "sidecars\copilot-bridge\package.json"
if (Test-Path $sidecarPkg) {
    Copy-Item -Force $sidecarPkg (Join-Path $stagedSidecarDir "package.json")
}
Write-Host "  Staged sidecar -> $stagedSidecarDist\index.js"

# Stage built-in AGENT.md definitions
$agentsSrc = Join-Path $RepoRoot "agents"
$agentsDest = Join-Path $uiRelease "agents"
if (Test-Path $agentsSrc) {
    if (Test-Path $agentsDest) {
        Remove-Item -Recurse -Force $agentsDest
    }
    Copy-Item -Recurse -Force $agentsSrc $agentsDest
    Write-Host "  Staged agents/ -> $agentsDest"
} else {
    Write-Warning "agents/ directory not found at $agentsSrc"
}

# Stage jarvis.toml.example (and .env.example if present) without overwriting any user jarvis.toml
$tomlExample = Join-Path $RepoRoot "jarvis.toml.example"
if (Test-Path $tomlExample) {
    Copy-Item -Force $tomlExample (Join-Path $uiRelease "jarvis.toml.example")
    Write-Host "  Staged jarvis.toml.example -> $uiRelease\jarvis.toml.example"
} else {
    throw "jarvis.toml.example not found at $tomlExample"
}
$envExample = Join-Path $RepoRoot ".env.example"
if (Test-Path $envExample) {
    Copy-Item -Force $envExample (Join-Path $uiRelease ".env.example")
}

if ($SkipTauriBuild) {
    Write-Host "[4/4] Skipped Tauri installer build (-SkipTauriBuild)."
    return
}

Write-Host "[4/4] Building Tauri installers (MSI + NSIS)..."
npm --prefix apps/jarvis-ui run tauri -- build
Assert-LastExit "tauri build"

$bundleRoots = @(
    (Join-Path $RepoRoot "apps\jarvis-ui\src-tauri\target\release\bundle"),
    (Join-Path $RepoRoot "target\release\bundle")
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

Write-Host ""
Write-Host "Deployment note:"
Write-Host "  - For portable execution directly from $uiRelease, ensure node_modules is accessible or run from the repo."
Write-Host "  - For 24/7 background operation alongside the installed desktop app, run .\scripts\install-windows-service.ps1 as Administrator."
