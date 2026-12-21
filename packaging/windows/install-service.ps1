<#
.SYNOPSIS
    Installs, updates, or removes the Yukon Host Windows Service (YukonHost).
.EXAMPLE
    .\install-service.ps1 -BinaryPath "C:\Program Files\Yukon\yukon-host.exe"
.EXAMPLE
    .\install-service.ps1 -Uninstall
#>
[CmdletBinding()]
param(
    [string]$BinaryPath = "C:\Program Files\Yukon\yukon-host.exe",
    [string]$ConfigDir  = "$env:ProgramData\Yukon",
    [string]$ServiceName = "YukonHost",
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Please run this script from an elevated Administrator PowerShell prompt."
}

if ($Uninstall) {
    Write-Host "Stopping and removing service '$ServiceName'..."
    sc.exe stop $ServiceName | Out-Null
    Start-Sleep -Seconds 2
    sc.exe delete $ServiceName | Out-Null
    Write-Host "Service '$ServiceName' removed."
    exit 0
}

if (-not (Test-Path -LiteralPath $BinaryPath)) {
    throw "yukon-host binary not found at '$BinaryPath'. Copy yukon-host.exe there or pass -BinaryPath."
}

New-Item -ItemType Directory -Force -Path $ConfigDir | Out-Null
$ConfigPath = Join-Path $ConfigDir "host.conf"

if (-not (Test-Path -LiteralPath $ConfigPath)) {
    $ExampleConfig = Join-Path $PSScriptRoot "host.conf.example"
    if (Test-Path -LiteralPath $ExampleConfig) {
        Copy-Item -LiteralPath $ExampleConfig -Destination $ConfigPath
        Write-Host "Created starter config at '$ConfigPath'. Edit passwords (use 'yukon-host.exe --hash-password') before production use."
    } else {
        throw "Config file '$ConfigPath' does not exist and host.conf.example was not found."
    }
}

$BinCmd = "`"$BinaryPath`" --config `"$ConfigPath`" --managed --service"

$existing = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($existing) {
    Write-Host "Updating existing service '$ServiceName'..."
    sc.exe stop $ServiceName | Out-Null
    Start-Sleep -Seconds 2
    sc.exe config $ServiceName binPath= $BinCmd start= auto obj= LocalSystem | Out-Null
} else {
    Write-Host "Creating Windows Service '$ServiceName'..."
    sc.exe create $ServiceName binPath= $BinCmd start= auto obj= LocalSystem DisplayName= "Yukon Remote Desktop Host" | Out-Null
}

sc.exe description $ServiceName "Yukon lightweight remote desktop host agent (managed mode)" | Out-Null
sc.exe failure $ServiceName reset= 86400 actions= restart/3000/restart/3000/restart/5000 | Out-Null
sc.exe start $ServiceName | Out-Null

Write-Host "Service '$ServiceName' installed and started. Local Control Panel: http://127.0.0.1:4051"
