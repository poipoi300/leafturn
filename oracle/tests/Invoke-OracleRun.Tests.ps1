# Run with PowerShell from the checkout. The launch and observations are simulated.
$ErrorActionPreference = 'Stop'
$oracleRoot = Split-Path -Parent $PSScriptRoot
$scriptPath = Join-Path $oracleRoot 'capture/Invoke-OracleRun.ps1'
$utf8 = New-Object System.Text.UTF8Encoding $false
$testDir = Join-Path ([IO.Path]::GetTempPath()) ('leafturn-oracle-' + [guid]::NewGuid())

function Get-Sha256([string] $Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }
function Get-Sha256Bytes([byte[]] $Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant()) }
    finally { $sha.Dispose() }
}
function Compute-TreeSha256([string[]] $EntryLines) {
    $lines = New-Object 'System.Collections.Generic.List[string]'
    foreach ($entryLine in $EntryLines) {
        $lines.Add("$entryLine`n")
    }
    $lines.Sort([StringComparer]::Ordinal)
    return Get-Sha256Bytes ($utf8.GetBytes($lines -join ''))
}

$mockState = @{ Mode = 'missing-shot'; StartProcessCalls = 0 }

function Get-Process {
    [CmdletBinding()]
    param([string] $Name)
}

function Get-CimInstance([string] $ClassName) {
    [pscustomobject]@{ Caption = 'Synthetic'; Version = 'fixture'; CurrentHorizontalResolution = 1920; CurrentVerticalResolution = 1080; CurrentRefreshRate = 60 }
}

function Start-Process([string] $FilePath, [string] $WorkingDirectory, [string[]] $ArgumentList, [switch] $PassThru) {
    $mockState.StartProcessCalls++
    $work = Split-Path -Parent $env:NEEVIEW_PROFILE
    $run = (Get-Content -LiteralPath (Join-Path $work 'driver/run.js') -Raw).Trim().Substring('var LT_RUN = '.Length).TrimEnd(';') | ConvertFrom-Json
    $traceDir = $run.out
    $shotsDir = $run.shots
    $lines = foreach ($phase in 'setup', 'steps', 'finish') {
        $n = 0
        foreach ($inputStep in $run.$phase) {
            $n++
            $record = [ordered]@{ phase = $phase; n = $n; input = $inputStep; executed = $true; error = $null; observe = $null; shot = $null }
            if ($phase -eq 'steps') {
                if ($mockState.Mode -eq 'missing-shot') {
                    # Model PowerShell 5.1's single view object with no collection count.
                    $record.observe = @{ view = @{ index = 0; Count = $null } }
                    $record.shot = 's0001_1_p001.png'
                } else {
                    $shotName = ('s{0:D4}_1_p001.png' -f $n)
                    $bookPath = if ($inputStep.args) { $inputStep.args[0] } else { "$($run.out)\book.zip" }
                    $record.observe = [ordered]@{
                        book = $bookPath
                        page_count = 12
                        view = @([ordered]@{ index = 0; path = "$($run.out)\page.png"; raw_path = "$($run.out)\page.png"; width = 800; height = 1200 })
                        setting = [ordered]@{ ViewPageSize = 1 }
                    }
                    $record.shot = $shotName
                    [IO.File]::WriteAllText((Join-Path $shotsDir $shotName), "mock-png-$n", $utf8)
                }
            }
            $record | ConvertTo-Json -Depth 32 -Compress
        }
    }
    if ($mockState.Mode -eq 'seed') {
        [IO.File]::WriteAllText((Join-Path $env:NEEVIEW_PROFILE 'History.json'), '{"Format":"NeeView/46.3.0","Items":[{"Path":"C:\\oracle\\fixtures\\zip\\wide-insert-12.zip","Page":"005.png","Props":"IsDivide"}]}', $utf8)
    }
    [IO.File]::WriteAllLines((Join-Path $traceDir 'observations.jsonl'), [string[]]$lines, $utf8)
    [IO.File]::WriteAllText((Join-Path $traceDir 'done.flag'), 'done', $utf8)
    [IO.File]::WriteAllText((Join-Path $traceDir 'backup.nvzip'), 'mock backup', $utf8)
    [pscustomobject]@{ HasExited = $true }
}

# Build case-insensitive-safe mock fixtures (works identically on Linux and Windows NTFS).
function Write-MockFixtures([string] $FixturesDir, [switch] $SimulateLinuxCollision, [string[]] $SortOmitted = @()) {
    $zipDir = Join-Path $FixturesDir 'zip'
    $evenFolder = Join-Path $FixturesDir 'folder/even-10'
    $sortFolder = Join-Path $FixturesDir 'folder/sort-corpus-16'
    $subFolder = Join-Path $FixturesDir 'folder/jp-names-8'
    New-Item -ItemType Directory -Path $zipDir, $evenFolder, $sortFolder, $subFolder -Force | Out-Null

    $evenZip = Join-Path $zipDir 'even-10.zip'
    $wideZip = Join-Path $zipDir 'wide-insert-12.zip'
    $sortZip = Join-Path $zipDir 'sort-corpus-16.zip'
    $jpZip = Join-Path $zipDir 'jp-names-8.zip'
    [IO.File]::WriteAllText($evenZip, 'mock even-10 zip', $utf8)
    [IO.File]::WriteAllText($wideZip, 'mock wide-insert-12 zip', $utf8)
    [IO.File]::WriteAllText($sortZip, 'mock sort-corpus-16 zip', $utf8)
    [IO.File]::WriteAllText($jpZip, 'mock jp-names-8 zip', $utf8)

    $evenP1 = Join-Path $evenFolder '001.png'
    [IO.File]::WriteAllText($evenP1, 'even-001', $utf8)
    $evenTree = Compute-TreeSha256 @("001.png`0$(Get-Sha256 $evenP1)")

    $jpP1 = Join-Path $subFolder '001.png'
    [IO.File]::WriteAllText($jpP1, 'jp-001', $utf8)
    $jpTree = Compute-TreeSha256 @("001.png`0$(Get-Sha256 $jpP1)")

    $a1 = Join-Path $sortFolder 'a1.png'
    if ($SimulateLinuxCollision) {
        # Disk has 1 file (A1.png overwrote a1.png on NTFS), while manifest expects 2 Linux files.
        [IO.File]::WriteAllText($a1, 'upper-A1-bytes', $utf8)
        $lowerHash = Get-Sha256Bytes ($utf8.GetBytes('lower-a1-bytes'))
        $upperHash = Get-Sha256 $a1
        $sortTree = Compute-TreeSha256 @("a1.png`0$lowerHash", "A1.png`0$upperHash")
    } else {
        [IO.File]::WriteAllText($a1, 'lower-a1-bytes', $utf8)
        $sortTree = Compute-TreeSha256 @("a1.png`0$(Get-Sha256 $a1)")
    }

    $sortFolderObj = [ordered]@{ path = 'folder/sort-corpus-16'; tree_sha256 = $sortTree }
    if ($SortOmitted.Count -gt 0) { $sortFolderObj['omitted'] = $SortOmitted }

    $manifestObj = [ordered]@{
        schema = 'leafturn.oracle.fixtures/1'
        generator = 'xtask oracle-fixtures test'
        books = @(
            [ordered]@{
                name = 'even-10'
                forms = [ordered]@{
                    folder = [ordered]@{ path = 'folder/even-10'; tree_sha256 = $evenTree }
                    zip = [ordered]@{ path = 'zip/even-10.zip'; sha256 = (Get-Sha256 $evenZip) }
                }
                pages = @()
            }
            [ordered]@{ name = 'wide-insert-12'; forms = [ordered]@{ zip = [ordered]@{ path = 'zip/wide-insert-12.zip'; sha256 = (Get-Sha256 $wideZip) } }; pages = @() }
            [ordered]@{
                name = 'jp-names-8'
                forms = [ordered]@{
                    folder = [ordered]@{ path = 'folder/jp-names-8'; tree_sha256 = $jpTree }
                    zip = [ordered]@{ path = 'zip/jp-names-8.zip'; sha256 = (Get-Sha256 $jpZip) }
                }
                pages = @()
            }
            [ordered]@{
                name = 'sort-corpus-16'
                forms = [ordered]@{
                    folder = $sortFolderObj
                    zip = [ordered]@{ path = 'zip/sort-corpus-16.zip'; sha256 = (Get-Sha256 $sortZip) }
                }
                pages = @()
            }
        )
    }
    [IO.File]::WriteAllText((Join-Path $FixturesDir 'manifest.json'), ($manifestObj | ConvertTo-Json -Depth 16), $utf8)
}

try {
    $fixtures = Join-Path $testDir 'fixtures'
    $neeViewDir = Join-Path $testDir 'neeview'
    $package = Join-Path $testDir 'NeeView46.3.zip'
    New-Item -ItemType Directory -Path $neeViewDir -Force | Out-Null
    Write-MockFixtures $fixtures
    [IO.File]::WriteAllText((Join-Path $neeViewDir 'NeeView.exe'), 'mock executable', $utf8)
    [IO.File]::WriteAllText((Join-Path $neeViewDir 'NeeView.settings.json'), '{"PackageType":"Zip","UseLocalApplicationData":false,"Revision":"mock"}', $utf8)
    [IO.File]::WriteAllText($package, 'mock package', $utf8)

    # 1. Existing regression check: single visible page without a shot is rejected and observations are retained.
    $out1 = Join-Path $testDir 'out1'
    $work1 = Join-Path $testDir 'work1'
    $mockState.Mode = 'missing-shot'
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/smoke-open-even.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $fixtures `
            -OutRoot $out1 -WorkRoot $work1
        throw 'Capture accepted a single visible page without a shot.'
    } catch {
        if ($_.Exception.Message -notlike 'Step 1 has a visible page but no exported shot.*') { throw }
    }
    $trace1 = Join-Path $out1 'smoke-open-even'
    if ((Test-Path -LiteralPath (Join-Path $trace1 'trace.json')) -or
        (-not (Test-Path -LiteralPath (Join-Path $trace1 'observations.jsonl')))) {
        throw 'An incomplete capture must preserve the observations and omit trace.json.'
    }

    # 2. Full round-trip (ZIP + folder book): NEEVIEW_PROFILE restoration, JSON-escaped path redaction, manifest copy, overwrite rejection.
    $out2 = Join-Path $testDir 'out2'
    $work2 = Join-Path $testDir 'work2'
    $mockState.Mode = 'normal'
    $env:NEEVIEW_PROFILE = '/tmp/restoration-marker'
    & $scriptPath -Case (Join-Path $oracleRoot 'cases/sort-jp-names.json') `
        -NeeViewDir "$neeViewDir/" -PackageFile $package -Fixtures "$fixtures/" `
        -OutRoot "$out2/" -WorkRoot "$work2/" | Out-Null
    if ($env:NEEVIEW_PROFILE -ne '/tmp/restoration-marker') { throw 'Did not restore NEEVIEW_PROFILE.' }
    $trace2Dir = Join-Path $out2 'sort-jp-names'
    if (-not (Test-Path -LiteralPath (Join-Path $trace2Dir 'manifest.json') -PathType Leaf)) {
        throw 'Capture did not copy manifest.json into trace directory.'
    }
    $rawTrace2 = [IO.File]::ReadAllText((Join-Path $trace2Dir 'trace.json'), $utf8)
    foreach ($secretPath in $out2, $work2, $fixtures) {
        $escapedSecret = ($secretPath | ConvertTo-Json).Trim('"')
        if ($rawTrace2.Contains($secretPath) -or $rawTrace2.Contains($escapedSecret)) {
            throw "Unredacted path leaked into trace.json: $secretPath"
        }
    }
    $doc2 = $rawTrace2 | ConvertFrom-Json
    if ($doc2.initial.PSObject.Properties['from_trace']) { throw 'Non-paired trace must omit from_trace.' }
    if ($doc2.steps[0].input.args[0] -cne '{fixtures}\zip\jp-names-8.zip') { throw 'Wrong serialized LoadAs path.' }
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/sort-jp-names.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $fixtures `
            -OutRoot $out2 -WorkRoot $work2
        throw 'Overwrote existing trace.'
    } catch {
        if ($_.Exception.Message -notlike '*trace ids are never overwritten.*') { throw }
    }

    # 3. Portable transfer hazard check: Linux manifest (a1.png + A1.png) against a 1-file collided NTFS folder.
    $collidedFixtures = Join-Path $testDir 'fixtures-collided'
    Write-MockFixtures $collidedFixtures -SimulateLinuxCollision
    $out3 = Join-Path $testDir 'out3'
    $work3 = Join-Path $testDir 'work3'
    $callsBefore = $mockState.StartProcessCalls
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/sort-natural-corpus.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $collidedFixtures `
            -OutRoot $out3 -WorkRoot $work3
        throw 'Accepted a collided case-insensitive folder transfer.'
    } catch {
        if ($_.Exception.Message -notlike "*Fixture folder 'folder/sort-corpus-16' tree_sha256 mismatch*") { throw }
    }
    if ($mockState.StartProcessCalls -ne $callsBefore) { throw 'Launched NeeView despite manifest mismatch.' }
    if ((Test-Path -LiteralPath (Join-Path $out3 'sort-natural-corpus')) -or (Test-Path -LiteralPath (Join-Path $work3 'sort-natural-corpus'))) {
        throw 'Pre-flight manifest rejection left stale output/work directories.'
    }

    # 3b. Hidden dotfile pollution in a clean fixture folder must also fail pre-flight tree_sha256 verification.
    $pollutedFixtures = Join-Path $testDir 'fixtures-hidden'
    Write-MockFixtures $pollutedFixtures
    [IO.File]::WriteAllText((Join-Path $pollutedFixtures 'folder/sort-corpus-16/.DS_Store'), 'junk', $utf8)
    $callsBefore = $mockState.StartProcessCalls
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/sort-natural-corpus.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $pollutedFixtures `
            -OutRoot $out3 -WorkRoot $work3
        throw 'Accepted a fixture folder polluted with a hidden dotfile.'
    } catch {
        if ($_.Exception.Message -notlike "*Fixture folder 'folder/sort-corpus-16' tree_sha256 mismatch*") { throw }
    }
    if ($mockState.StartProcessCalls -ne $callsBefore) { throw 'Launched NeeView despite hidden file in fixture folder.' }

    # 3c. Omitted entry present on disk must fail pre-flight check.
    $omittedFixtures = Join-Path $testDir 'fixtures-omitted'
    Write-MockFixtures $omittedFixtures -SortOmitted @('a1.png')
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/sort-natural-corpus.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $omittedFixtures `
            -OutRoot $out3 -WorkRoot $work3
        throw 'Accepted folder containing omitted entry.'
    } catch {
        if ($_.Exception.Message -notlike "*contains omitted entry 'a1.png'*") { throw }
    }

    # 4. Tampered ZIP archive rejection before launch.
    $tamperedZipFixtures = Join-Path $testDir 'fixtures-bad-zip'
    Write-MockFixtures $tamperedZipFixtures
    [IO.File]::WriteAllText((Join-Path $tamperedZipFixtures 'zip/even-10.zip'), 'tampered', $utf8)
    $callsBefore = $mockState.StartProcessCalls
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/smoke-open-even.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $tamperedZipFixtures `
            -OutRoot $out3 -WorkRoot $work3
        throw 'Accepted a tampered fixture archive.'
    } catch {
        if ($_.Exception.Message -notlike "*Fixture archive 'even-10.zip' SHA-256 mismatch*") { throw }
    }
    if ($mockState.StartProcessCalls -ne $callsBefore) { throw 'Launched NeeView despite tampered ZIP.' }

    # 5. Paired restart session chaining (seed -> main), -SeedTraceDir override, and tampered-seed rejection.
    $out5 = Join-Path $testDir 'out5'
    $work5 = Join-Path $testDir 'work5'
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/smoke-open-even.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $fixtures `
            -SeedTraceDir $out5 -OutRoot $out5 -WorkRoot $work5
        throw 'Accepted -SeedTraceDir on a non-paired case.'
    } catch {
        if ($_.Exception.Message -notlike '*-SeedTraceDir is only valid*') { throw }
    }
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/divide-resume-right-half.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $fixtures `
            -OutRoot $out5 -WorkRoot $work5
        throw 'Accepted paired case without seed trace.'
    } catch {
        if ($_.Exception.Message -notlike '*Paired seed trace missing:*') { throw }
    }
    if (Test-Path -LiteralPath (Join-Path $out5 'divide-resume-right-half')) {
        throw 'Missing seed left stale output directory.'
    }

    $mockState.Mode = 'seed'
    & $scriptPath -Case (Join-Path $oracleRoot 'cases/divide-resume-right-half-seed.json') `
        -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $fixtures `
        -OutRoot $out5 -WorkRoot $work5 | Out-Null
    $mockState.Mode = 'normal'
    & $scriptPath -Case (Join-Path $oracleRoot 'cases/divide-resume-right-half.json') `
        -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $fixtures `
        -OutRoot $out5 -WorkRoot $work5 | Out-Null

    $seedDoc = [IO.File]::ReadAllText((Join-Path $out5 'divide-resume-right-half-seed/trace.json'), $utf8) | ConvertFrom-Json
    $mainDoc = [IO.File]::ReadAllText((Join-Path $out5 'divide-resume-right-half/trace.json'), $utf8) | ConvertFrom-Json
    if ($mainDoc.initial.from_trace -cne 'divide-resume-right-half-seed') { throw 'Missing from_trace linkage.' }
    if ($mainDoc.initial.from_trace_sha256 -cne (Get-Sha256 (Join-Path $out5 'divide-resume-right-half-seed/trace.json'))) {
        throw 'from_trace_sha256 mismatch.'
    }
    if ($mainDoc.initial.files.'History.json' -cne $seedDoc.final.files.'History.json') {
        throw 'Paired restart did not carry seed final/History.json verbatim into initial/.'
    }

    # Passing -SeedTraceDir override into a separate OutRoot succeeds.
    $out5Override = Join-Path $testDir 'out5-override'
    $work5Override = Join-Path $testDir 'work5-override'
    & $scriptPath -Case (Join-Path $oracleRoot 'cases/divide-resume-right-half.json') `
        -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $fixtures `
        -SeedTraceDir (Join-Path $out5 'divide-resume-right-half-seed') `
        -OutRoot $out5Override -WorkRoot $work5Override | Out-Null

    # Tampering seed final/History.json must fail pre-flight on a fresh main run.
    [IO.File]::WriteAllText((Join-Path $out5 'divide-resume-right-half-seed/final/History.json'), '{"tampered":true}', $utf8)
    $out5b = Join-Path $testDir 'out5b'
    $work5b = Join-Path $testDir 'work5b'
    try {
        & $scriptPath -Case (Join-Path $oracleRoot 'cases/divide-resume-right-half.json') `
            -NeeViewDir $neeViewDir -PackageFile $package -Fixtures $fixtures `
            -SeedTraceDir (Join-Path $out5 'divide-resume-right-half-seed') `
            -OutRoot $out5b -WorkRoot $work5b
        throw 'Accepted tampered seed final/ profile.'
    } catch {
        if ($_.Exception.Message -notlike "*Paired seed final/ file mismatch for 'History.json'*") { throw }
    }

    Write-Output 'All Invoke-OracleRun.ps1 offline tests passed (missing shot, ZIP+folder round-trip/redaction/no-overwrite, folder collision, hidden dotfile, omitted entry, tampered ZIP, paired restart chaining & -SeedTraceDir).'
} finally {
    if (Test-Path -LiteralPath $testDir) { Remove-Item -LiteralPath $testDir -Recurse -Force }
}
