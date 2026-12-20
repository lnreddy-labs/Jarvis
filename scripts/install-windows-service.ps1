<#
.SYNOPSIS
Installs jarvisd as a 24/7 Windows Service (JarvisDaemon).
Run from an elevated (Administrator) PowerShell prompt after `cargo build --release -p jarvisd`.

.DESCRIPTION
By default, installs JarvisDaemon under your current Windows user account (`$env:USERDOMAIN\$env:USERNAME`)
so the daemon can unlock your user-scoped Windows Credential Manager / DPAPI Encrypted Secrets Vault.
Pass `-UseLocalSystem` only for legacy fallback (note: LocalSystem cannot read your user-scoped vault).

.PARAMETER ServiceName
Windows Service name (default: JarvisDaemon).

.PARAMETER RepoRoot
Path to the Jarvis repository root containing `target\release\jarvisd.exe` and `jarvis.toml`.

.PARAMETER ServiceAccount
Windows account to run the service under (default: `"$env:USERDOMAIN\$env:USERNAME"`).

.PARAMETER Credential
Optional PSCredential for `-ServiceAccount`. If omitted (and `-UseLocalSystem` is not specified),
the script prompts securely via `Get-Credential`.

.PARAMETER UseLocalSystem
Install under the legacy `LocalSystem` account instead of a Windows user account.
#>
param(
    [string]$ServiceName = "JarvisDaemon",
    [string]$RepoRoot = (Resolve-Path "$PSScriptRoot\..").Path,
    [string]$ServiceAccount = "$env:USERDOMAIN\$env:USERNAME",
    [System.Management.Automation.PSCredential]$Credential = $null,
    [switch]$UseLocalSystem
)

$ErrorActionPreference = "Stop"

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
$ConfigPath = Join-Path $RepoRoot "jarvis.toml"

if (-not (Test-Path $BinaryPath)) {
    throw "jarvisd.exe not found at $BinaryPath. Run `cargo build --release -p jarvisd` first."
}
if (-not (Test-Path $ConfigPath)) {
    Copy-Item (Join-Path $RepoRoot "jarvis.toml.example") $ConfigPath
    Write-Host "Created default $ConfigPath from jarvis.toml.example"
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
    Start-Sleep -Seconds 1
}

$BinCmd = "`"$BinaryPath`" service --config `"$ConfigPath`""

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

& sc.exe description $ServiceName "Always-on local daemon for Jarvis personal AI agents, scheduler, encrypted secrets vault, and event bus." | Out-Null
& sc.exe failure $ServiceName reset= 86400 actions= restart/5000/restart/15000/restart/60000 | Out-Null

Start-Service -Name $ServiceName
Write-Host "Service '$ServiceName' is running on http://127.0.0.1:4789" -ForegroundColor Green
