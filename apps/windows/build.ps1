[CmdletBinding()]
param(
    [switch]$Offline,
    [switch]$Test,
    [switch]$Acceptance
)
$ErrorActionPreference = 'Stop'
$workspace = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$local = Join-Path $workspace '.qiao'
$saved = @{}
foreach ($key in 'Path','CARGO_HOME','DOTNET_ROOT','DOTNET_CLI_HOME','DOTNET_ADD_GLOBAL_TOOLS_TO_PATH','DOTNET_CLI_TELEMETRY_OPTOUT') {
    $saved[$key] = [Environment]::GetEnvironmentVariable($key,'Process')
}
Push-Location -LiteralPath $workspace
try {
    $rust = Join-Path $local 'toolchain'
    if (Test-Path -LiteralPath "$rust\bin\cargo.exe") {
        $env:Path = "$rust\bin;$rust\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained;" + $env:Path
        $env:CARGO_HOME = Join-Path $local 'cargo'
    }
    if (Test-Path -LiteralPath "$local\dotnet\dotnet.exe") {
        $env:DOTNET_ROOT = Join-Path $local 'dotnet'
        $env:Path = "$env:DOTNET_ROOT;" + $env:Path
    }
    $env:DOTNET_CLI_HOME = Join-Path $local 'dotnet-home'
    $env:DOTNET_ADD_GLOBAL_TOOLS_TO_PATH = '0'
    $env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
    $cargo = (Get-Command cargo.exe).Source
    $dotnet = (Get-Command dotnet.exe).Source
    $target = Join-Path $workspace 'target'
    $cargoArgs = @('--locked','--target-dir',$target)
    if ($Offline) { $cargoArgs += '--offline' }
    & $cargo build @cargoArgs --release -p qiao
    if ($LASTEXITCODE -ne 0) { throw 'Failed to build the Windows CLI.' }

    $publish = if ($Acceptance) { Join-Path $PSScriptRoot 'dist\Acceptance' } else { Join-Path $PSScriptRoot 'dist\Desktop' }
    $archive = if ($Acceptance) { 'dist\Qiao-Windows-x64-Acceptance.zip' } else { 'dist\Qiao-Windows-x64.zip' }
    $config = Join-Path $PSScriptRoot 'NuGet.Config'
    $properties = @('-c','Release',"-p:RestoreConfigFile=$config",'-p:PreviewOnly=false')
    & $dotnet publish (Join-Path $PSScriptRoot 'Qiao.Desktop.csproj') @properties --output $publish
    if ($LASTEXITCODE -ne 0) { throw 'Desktop publish failed.' }
    $cli = Join-Path $publish 'qiao.exe'
    if ((Get-FileHash -LiteralPath $cli).Hash -ne (Get-FileHash -LiteralPath "$target\release\qiao.exe").Hash) {
        throw 'The packaged CLI is out of date.'
    }
    $inventory = '{"op":"inventory"}' | & $cli desktop | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$inventory.result.version) { throw 'Desktop bridge unavailable.' }
    Write-Output "Verified qiao.exe $($inventory.result.version)"
    if ($Test) {
        & $cargo test @cargoArgs --lib -p qiao -p qiao-agents -p qiao-protocol -p qiao-sys --no-fail-fast
        if ($LASTEXITCODE -ne 0) { throw 'Rust component tests failed.' }
        & $dotnet build (Join-Path $PSScriptRoot 'Tests\Qiao.Tests.csproj') @properties
        if ($LASTEXITCODE -ne 0) { throw 'Desktop tests failed to build.' }
        $tests = Join-Path $PSScriptRoot 'Tests\bin\Release\net8.0-windows\Qiao.Tests.dll'
        & $dotnet $tests --integration
        if ($LASTEXITCODE -ne 0) { throw 'Desktop integration tests failed.' }
        & $dotnet $tests (Join-Path $PSScriptRoot 'dist\Screenshots')
        if ($LASTEXITCODE -ne 0) { throw 'UI checks failed.' }
    }
    Copy-Item -LiteralPath (Join-Path $workspace 'docs\desktop-agents.md') -Destination (Join-Path $publish 'Desktop-Agents.md') -Force
    $files = @('Qiao.Desktop.exe','Qiao.Desktop.dll','Qiao.Desktop.deps.json','Qiao.Desktop.runtimeconfig.json','qiao.exe','Desktop-Agents.md') |
        ForEach-Object { Join-Path $publish $_ }
    Compress-Archive -LiteralPath $files -DestinationPath (Join-Path $PSScriptRoot $archive) -Force
    Write-Output (Join-Path $publish 'Qiao.Desktop.exe')
}
finally {
    Pop-Location
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key,$saved[$key],'Process') }
}
