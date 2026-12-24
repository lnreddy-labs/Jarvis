<#
.SYNOPSIS
Installs jarvisd as a 24/7 Windows Service (JarvisDaemon).
Run from an elevated (Administrator) PowerShell prompt after `cargo build --release -p jarvisd`.

.DESCRIPTION
By default, installs JarvisDaemon under your current Windows user account (`$env:USERDOMAIN\$env:USERNAME`)
so the daemon can unlock your user-scoped Windows Credential Manager / DPAPI Encrypted Secrets Vault.
Pass `-UseLocalSystem` only for legacy fallback (note: LocalSystem cannot read your user-scoped vault).

Windows Service Control Manager (SCM) launches services with `C:\Windows\System32` as the initial working
directory. When this script seeds a fresh `jarvis.toml` from `jarvis.toml.example`, it rewrites relative
`./data/...`, `./agents`, and `./sidecars/...` paths to absolute paths under `-RepoRoot` and sets
`default_working_directory` so `jarvisd.exe service --config "<abs>\jarvis.toml"` resolves every file
cleanly. If you already have an existing `jarvis.toml` containing relative `./` paths, the script emits a
warning listing the paths to make absolute (or pass `-ResolveRelativePaths` to update them automatically).

.PARAMETER ServiceName
Windows Service name (default: JarvisDaemon).

.PARAMETER RepoRoot
Path to the Jarvis repository root containing `target\release\jarvisd.exe` and `jarvis.toml`.

.PARAMETER ConfigPath
Optional explicit path to `jarvis.toml` (default: `<RepoRoot>\jarvis.toml`).

.PARAMETER ServiceAccount
Windows account to run the service under (default: `"$env:USERDOMAIN\$env:USERNAME"`).

.PARAMETER Credential
Optional PSCredential for `-ServiceAccount`. If omitted (and `-UseLocalSystem` is not specified),
the script prompts securely via `Get-Credential`.

.PARAMETER UseLocalSystem
Install under the legacy `LocalSystem` account instead of a Windows user account.

.PARAMETER ResolveRelativePaths
Rewrite relative `./` daemon/sidecar paths inside an existing `jarvis.toml` to absolute paths under `-RepoRoot`.
#>
param(
    [string]$ServiceName = "JarvisDaemon",
    [string]$RepoRoot = (Resolve-Path "$PSScriptRoot\..").Path,
    [string]$ConfigPath = "",
    [string]$ServiceAccount = "$env:USERDOMAIN\$env:USERNAME",
    [System.Management.Automation.PSCredential]$Credential = $null,
    [switch]$UseLocalSystem,
    [switch]$ResolveRelativePaths
)

$ErrorActionPreference = "Stop"

function Test-IsAdministrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Test-IsAdministrator)) {
    throw "This script must be run from an elevated (Administrator) PowerShell prompt."
}

$RepoRoot = (Resolve-Path $RepoRoot).Path
if ([string]::IsNullOrWhiteSpace($ConfigPath)) {
    $ConfigPath = Join-Path $RepoRoot "jarvis.toml"
} elseif (-not [System.IO.Path]::IsPathRooted($ConfigPath)) {
    $ConfigPath = Join-Path $RepoRoot $ConfigPath
}

function Convert-RelativeConfigPaths {
    param(
        [string]$Path,
        [string]$RootDir
    )
    $rootForward = $RootDir.Replace("\", "/").TrimEnd("/")
    $raw = Get-Content -Path $Path -Raw
    $updated = $raw
    $updated = $updated -replace '"\./data/', "`"$rootForward/data/"
    $updated = $updated -replace '"\./agents"', "`"$rootForward/agents`""
    $updated = $updated -replace '"\./sidecars/', "`"$rootForward/sidecars/"
    if ($updated -notmatch '(?m)^\s*default_working_directory\s*=') {
        $updated = $updated -replace '(?m)^(#\s*default_working_directory\s*=.*)$', "default_working_directory = `"$rootForward`""
    }
    Set-Content -Path $Path -Value $updated -Encoding UTF8
}

function Ensure-ServiceLogonRight {
    param([string]$AccountName)

    try {
        $ntAccount = New-Object System.Security.Principal.NTAccount($AccountName)
        $sid = $ntAccount.Translate([System.Security.Principal.SecurityIdentifier]).Value
    } catch {
        Write-Warning "Could not resolve SID for '$AccountName': $_"
        Write-Host "If service startup fails with error 1069 (logon failure), grant 'Log on as a service' via secpol.msc -> Local Policies -> User Rights Assignment." -ForegroundColor Yellow
        return
    }

    $tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("jarvis-secpol-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
    $exportInf = Join-Path $tempDir "secpol.inf"
    $importInf = Join-Path $tempDir "import.inf"
    $sdbPath = Join-Path $tempDir "secedit.sdb"

    try {
        & secedit.exe /export /cfg $exportInf /areas USER_RIGHTS | Out-Null
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path $exportInf)) {
            throw "secedit /export exited with code $LASTEXITCODE"
        }

        $lines = Get-Content -Path $exportInf
        $rightLine = $lines | Where-Object { $_ -match '^\s*SeServiceLogonRight\s*=' } | Select-Object -First 1
        $sidToken = "*$sid"

        if ($rightLine -and ($rightLine -split '=')[1].Split(',') | ForEach-Object { $_.Trim() } | Where-Object { $_ -eq $sidToken -or $_ -ieq $AccountName }) {
            Write-Host "Verified '$AccountName' already has SeServiceLogonRight." -ForegroundColor Green
            return
        }

        $existingEntries = @()
        if ($rightLine) {
            $existingEntries = (($rightLine -split '=', 2)[1]).Split(',') | ForEach-Object { $_.Trim() } | Where-Object { $_ }
        }
        $updatedEntries = ($existingEntries + $sidToken) -join ","

        @(
            "[Unicode]"
            "Unicode=yes"
            "[Version]"
            'signature="$CHICAGO$"'
            "Revision=1"
            "[Privilege Rights]"
            "SeServiceLogonRight = $updatedEntries"
        ) | Set-Content -Path $importInf -Encoding Unicode

        & secedit.exe /configure /db $sdbPath /cfg $importInf /areas USER_RIGHTS | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "secedit /configure exited with code $LASTEXITCODE"
        }
        Write-Host "Granted SeServiceLogonRight ('Log on as a service') to '$AccountName'." -ForegroundColor Green
    } catch {
        Write-Warning "Unable to automatically grant SeServiceLogonRight to '$AccountName': $_"
        Write-Host "Manual helper: Open 'secpol.msc' -> Local Policies -> User Rights Assignment -> 'Log on as a service' -> Add '$AccountName'." -ForegroundColor Yellow
    } finally {
        Remove-Item -Path $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$BinaryPath = Join-Path $RepoRoot "target\release\jarvisd.exe"
$ExampleConfigPath = Join-Path $RepoRoot "jarvis.toml.example"
$SidecarEntry = Join-Path $RepoRoot "sidecars\copilot-bridge\dist\index.js"
$AgentsDir = Join-Path $RepoRoot "agents"

if (-not (Test-Path $BinaryPath)) {
    throw "jarvisd.exe not found at $BinaryPath. Run 'cargo build --release -p jarvisd' first."
}
if (-not (Test-Path $SidecarEntry)) {
    Write-Warning "Copilot SDK sidecar not found at $SidecarEntry. Run 'npm run sidecar:build' before starting Copilot harness sessions."
}
if (-not (Test-Path $AgentsDir)) {
    Write-Warning "agents/ directory not found at $AgentsDir."
}

$seededConfig = $false
if (-not (Test-Path $ConfigPath)) {
    if (-not (Test-Path $ExampleConfigPath)) {
        throw "Config file '$ConfigPath' not found and '$ExampleConfigPath' is missing."
    }
    Copy-Item $ExampleConfigPath $ConfigPath
    Convert-RelativeConfigPaths -Path $ConfigPath -RootDir $RepoRoot
    $seededConfig = $true
    Write-Host "Created $ConfigPath from jarvis.toml.example with absolute Windows Service paths under $RepoRoot."
}

if (-not $seededConfig) {
    $existingCfgRaw = Get-Content -Path $ConfigPath -Raw
    if ($existingCfgRaw -match '"\./(data/|agents"|sidecars/)') {
        if ($ResolveRelativePaths) {
            Convert-RelativeConfigPaths -Path $ConfigPath -RootDir $RepoRoot
            Write-Host "Updated relative './' paths in $ConfigPath to absolute paths under $RepoRoot." -ForegroundColor Green
        } else {
            Write-Warning ("Windows SCM starts services with C:\Windows\System32 as working directory, but '$ConfigPath' still contains relative './' paths (db_path / agents_dir / mcp_config_path / knowledge_dir / sidecars). " +
                "Re-run with -ResolveRelativePaths or update those entries to absolute paths under '$RepoRoot' so the service locates data, agents, and the Copilot sidecar.")
        }
    }
}

# Remove existing service registration cleanly if already installed
$existingService = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($existingService) {
    Write-Host "Existing service '$ServiceName' found (Status: $($existingService.Status)); stopping and replacing..."
    if ($existingService.Status -ne "Stopped") {
        Stop-Service -Name $ServiceName -Force
        $existingService.WaitForStatus("Stopped", [TimeSpan]::FromSeconds(15))
    }
    & sc.exe delete $ServiceName | Out-Null
    if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 1072) {
        throw "sc.exe delete failed with exit code $LASTEXITCODE"
    }
    for ($i = 0; $i -lt 10; $i++) {
        if (-not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) {
            break
        }
        Start-Sleep -Seconds 1
    }
}

# Escape embedded quotes for Windows PowerShell 5.1 -> sc.exe argument forwarding so spaces in paths survive intact
$BinCmd = '\"' + $BinaryPath + '\" service --config \"' + $ConfigPath + '\"'

if ($UseLocalSystem) {
    Write-Warning "Installing '$ServiceName' under LocalSystem (-UseLocalSystem). User-scoped Windows Credential Manager / DPAPI secrets will NOT be accessible."
    & sc.exe create $ServiceName binPath= $BinCmd start= auto DisplayName= "Jarvis Personal AI Harness Daemon" | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "sc.exe create failed with exit code $LASTEXITCODE"
    }
} else {
    if (-not $Credential) {
        Write-Host "Prompting for credentials for '$ServiceAccount' so '$ServiceName' can access your Windows Credential Manager / DPAPI secrets vault..."
        $Credential = Get-Credential -UserName $ServiceAccount -Message "Enter Windows password for $ServiceAccount to run $ServiceName with Encrypted Secrets Vault access."
        if (-not $Credential) {
            throw "Service installation canceled: credentials are required unless -UseLocalSystem is specified."
        }
    }

    $resolvedUser = $Credential.UserName
    if (-not $resolvedUser.Contains("\") -and -not $resolvedUser.Contains("@")) {
        $resolvedUser = ".\$resolvedUser"
    }

    Ensure-ServiceLogonRight -AccountName $resolvedUser

    $bstr = [System.Runtime.InteropServices.Marshal]::SecureStringToBSTR($Credential.Password)
    try {
        $plainPassword = [System.Runtime.InteropServices.Marshal]::PtrToStringAuto($bstr)
        Write-Host "Registering Windows Service '$ServiceName' under account '$resolvedUser'..."
        & sc.exe create $ServiceName binPath= $BinCmd start= auto DisplayName= "Jarvis Personal AI Harness Daemon" obj= $resolvedUser password= $plainPassword | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "sc.exe create failed with exit code $LASTEXITCODE"
        }
    } finally {
        $plainPassword = $null
        if ($bstr -ne [IntPtr]::Zero) {
            [System.Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
        }
    }
}

& sc.exe description $ServiceName "Always-on local daemon for Jarvis personal AI missions, workforce, scheduler, encrypted secrets vault, remote approval relays, and event bus." | Out-Null
if ($LASTEXITCODE -ne 0) {
    Write-Warning "sc.exe description exited with code $LASTEXITCODE"
}

& sc.exe failure $ServiceName reset= 86400 actions= restart/5000/restart/15000/restart/60000 | Out-Null
if ($LASTEXITCODE -ne 0) {
    Write-Warning "sc.exe failure exited with code $LASTEXITCODE"
}

& sc.exe failureflag $ServiceName 1 | Out-Null
if ($LASTEXITCODE -ne 0) {
    Write-Warning "sc.exe failureflag exited with code $LASTEXITCODE"
}

Start-Service -Name $ServiceName
$svc = Get-Service -Name $ServiceName
$svc.WaitForStatus("Running", [TimeSpan]::FromSeconds(15))
Write-Host "Service '$ServiceName' is running (config: $ConfigPath, endpoint: http://127.0.0.1:4789)" -ForegroundColor Green
