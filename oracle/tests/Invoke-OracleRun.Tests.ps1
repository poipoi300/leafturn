# Run with PowerShell from the checkout. The launch and observations are simulated.
$ErrorActionPreference = 'Stop'
$oracleRoot = Split-Path -Parent $PSScriptRoot
$testDir = Join-Path ([IO.Path]::GetTempPath()) ('leafturn-oracle-' + [guid]::NewGuid())
$outRoot = Join-Path $testDir 'out'
$traceDir = Join-Path $outRoot 'smoke-open-even'
$fixtures = Join-Path $testDir 'fixtures'
$package = Join-Path $testDir 'NeeView46.3.zip'

function Get-Process {
    [CmdletBinding()]
    param([string] $Name)
}

function Start-Process([string] $FilePath, [string] $WorkingDirectory, [string[]] $ArgumentList, [switch] $PassThru) {
    $work = Split-Path -Parent $env:NEEVIEW_PROFILE
    $run = (Get-Content -LiteralPath (Join-Path $work 'driver/run.js') -Raw).Trim().Substring('var LT_RUN = '.Length).TrimEnd(';') | ConvertFrom-Json
    $lines = foreach ($phase in 'setup', 'steps', 'finish') {
        $n = 0
        foreach ($inputStep in $run.$phase) {
            $n++
            $record = @{ phase = $phase; n = $n; input = $inputStep; executed = $true; error = $null; observe = $null; shot = $null }
            if ($phase -eq 'steps') {
                # Model PowerShell 5.1's single view object with no collection count.
                $record.observe = @{ view = @{ index = 0; Count = $null } }
                $record.shot = 's0001_1_p001.png'
            }
            $record | ConvertTo-Json -Depth 32 -Compress
        }
    }
    [IO.File]::WriteAllLines((Join-Path $traceDir 'observations.jsonl'), [string[]]$lines)
    [IO.File]::WriteAllText((Join-Path $traceDir 'done.flag'), 'done')
    [IO.File]::WriteAllText((Join-Path $traceDir 'backup.nvzip'), 'mock backup')
    [pscustomobject]@{ HasExited = $true }
}

function Get-CimInstance([string] $ClassName) {
    [pscustomobject]@{}
}

try {
    New-Item -ItemType Directory -Path $fixtures | Out-Null
    [IO.File]::WriteAllText((Join-Path $fixtures 'manifest.json'), '{}')
    [IO.File]::WriteAllText((Join-Path $testDir 'NeeView.exe'), 'mock executable')
    [IO.File]::WriteAllText((Join-Path $testDir 'NeeView.settings.json'), '{"PackageType":"Zip","UseLocalApplicationData":false}')
    [IO.File]::WriteAllText($package, 'mock package')
    try {
        & (Join-Path $oracleRoot 'capture/Invoke-OracleRun.ps1') `
            -Case (Join-Path $oracleRoot 'cases/smoke-open-even.json') `
            -NeeViewDir $testDir -PackageFile $package -Fixtures $fixtures `
            -OutRoot $outRoot -WorkRoot (Join-Path $testDir 'work')
        throw 'Capture accepted a single visible page without a shot.'
    } catch {
        if ($_.Exception.Message -notlike 'Step 1 has a visible page but no exported shot.*') { throw }
    }
    if ((Test-Path -LiteralPath (Join-Path $traceDir 'trace.json')) -or
        (-not (Test-Path -LiteralPath (Join-Path $traceDir 'observations.jsonl')))) {
        throw 'An incomplete capture must preserve the observations and omit trace.json.'
    }
    Write-Output 'Single visible page without a shot is rejected and its observations are retained.'
} finally {
    if (Test-Path -LiteralPath $testDir) { Remove-Item -LiteralPath $testDir -Recurse -Force }
}
