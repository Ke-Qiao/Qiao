[CmdletBinding()]
param([switch]$Test)
$ErrorActionPreference = 'Stop'
$workspace = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$localSdk = Join-Path $workspace '.qiao\dotnet\dotnet.exe'
$dotnet = if (Test-Path -LiteralPath $localSdk) { $localSdk } else { (Get-Command dotnet.exe).Source }
$oldHome = $env:DOTNET_CLI_HOME
$oldTools = $env:DOTNET_ADD_GLOBAL_TOOLS_TO_PATH
$oldTelemetry = $env:DOTNET_CLI_TELEMETRY_OPTOUT
$env:DOTNET_CLI_HOME = Join-Path $workspace '.qiao\dotnet-home'
$env:DOTNET_ADD_GLOBAL_TOOLS_TO_PATH = '0'
$env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
try {
    $publish = Join-Path $PSScriptRoot 'dist\Preview'
    $config = Join-Path $PSScriptRoot 'NuGet.Config'
    $properties = @('-c', 'Release', "-p:RestoreConfigFile=$config", '-p:PreviewOnly=true')
    & $dotnet publish (Join-Path $PSScriptRoot 'Qiao.Desktop.csproj') @properties --output $publish
    if ($LASTEXITCODE -ne 0) { throw 'Preview build failed.' }
    if (Test-Path -LiteralPath (Join-Path $publish 'qiao.exe')) { throw 'Preview must not include a backend.' }
    if ($Test) {
        & $dotnet build (Join-Path $PSScriptRoot 'Tests\Qiao.Tests.csproj') @properties
        if ($LASTEXITCODE -ne 0) { throw 'UI test build failed.' }
        & $dotnet (Join-Path $PSScriptRoot 'Tests\bin\Release\net8.0-windows\Qiao.Tests.dll') (Join-Path $PSScriptRoot 'dist\Screenshots')
        if ($LASTEXITCODE -ne 0) { throw 'UI verification failed.' }
    }
    Write-Output (Join-Path $publish 'Qiao.Preview.exe')
}
finally {
    $env:DOTNET_CLI_HOME = $oldHome
    $env:DOTNET_ADD_GLOBAL_TOOLS_TO_PATH = $oldTools
    $env:DOTNET_CLI_TELEMETRY_OPTOUT = $oldTelemetry
}
