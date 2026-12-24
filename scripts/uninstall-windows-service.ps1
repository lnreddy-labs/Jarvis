<#
.SYNOPSIS
Stops and removes the JarvisDaemon Windows Service cleanly.
Run from an elevated (Administrator) PowerShell prompt.

.DESCRIPTION
Stops the specified Windows Service if running, deletes its SCM registration via `sc.exe delete`,
and waits briefly for SCM to clear the entry so an immediate reinstall succeeds cleanly.
Local data (`data/`, `jarvis.toml`, `.env`, and Windows Credential Manager secrets) are preserved.

.PARAMETER ServiceName
Windows Service name to remove (default: JarvisDaemon).
#>
param(
    [string]$ServiceName = "JarvisDaemon"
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

$svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if (-not $svc) {
    Write-Host "Service '$ServiceName' is not installed."
    return
}

if ($svc.Status -ne "Stopped") {
    Write-Host "Stopping Windows Service '$ServiceName' (current status: $($svc.Status))..."
    Stop-Service -Name $ServiceName -Force
    try {
        $svc.WaitForStatus("Stopped", [TimeSpan]::FromSeconds(15))
    } catch {
        Write-Warning "Timed out waiting for '$ServiceName' to reach Stopped state; proceeding with sc.exe delete."
    }
}

& sc.exe delete $ServiceName | Out-Null
if ($LASTEXITCODE -eq 1072) {
    Write-Warning "Service '$ServiceName' has been marked for deletion. Close Services.msc or any open service handles to complete removal."
} elseif ($LASTEXITCODE -ne 0) {
    throw "sc.exe delete failed for '$ServiceName' with exit code $LASTEXITCODE"
} else {
    for ($i = 0; $i -lt 10; $i++) {
        if (-not (Get-Service -Name $ServiceName -ErrorAction SilentlyContinue)) {
            break
        }
        Start-Sleep -Seconds 1
    }
    Write-Host "Removed Windows Service '$ServiceName'. Local data (data/, jarvis.toml, .env, and secrets vault) were preserved." -ForegroundColor Green
}
