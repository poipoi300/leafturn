# UNTESTED: written from NeeView 46.3 source, never executed.
#
# Runs one oracle case against NeeView 46.3 in a hermetic profile and assembles
# oracle/traces/<trace-id>/trace.json. Windows PowerShell 5.1 or later.
# Procedure and trace format: docs/oracle/README.md.
param(
    [Parameter(Mandatory)] [string] $Case,          # oracle/cases/<trace-id>.json
    [Parameter(Mandatory)] [string] $NeeViewDir,    # extracted NeeView46.3 zip package
    [Parameter(Mandatory)] [string] $PackageFile,   # the downloaded package, for its hash
    [Parameter(Mandatory)] [string] $Fixtures,      # fixture root containing manifest.json
    [Parameter(Mandatory)] [string] $OutRoot,       # where <trace-id>/ is written
    [string] $WorkRoot = 'C:\oracle\work',
    [string] $RawInput,                             # AutoHotkey v2 script for raw-layer cases
    [string] $AutoHotkey = 'C:\oracle\tools\AutoHotkey64.exe',
    [int] $TimeoutSeconds = 300
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$utf8 = New-Object System.Text.UTF8Encoding $false

function Get-Sha256([string] $Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }
function Get-FileHashes([string] $Dir) {
    $map = [ordered]@{}
    Get-ChildItem -LiteralPath $Dir -Recurse -File | Sort-Object FullName | ForEach-Object {
        $map[$_.FullName.Substring($Dir.Length + 1).Replace('\', '/')] = Get-Sha256 $_.FullName
    }
    $map
}
function Read-Json([string] $Path) { [IO.File]::ReadAllText($Path, $utf8) | ConvertFrom-Json }
function Read-JsonLines([string] $Path) {
    if (Test-Path -LiteralPath $Path) { [IO.File]::ReadAllLines($Path, $utf8) | Where-Object { $_ } | ForEach-Object { $_ | ConvertFrom-Json } }
}

if (Get-Process -Name NeeView -ErrorAction SilentlyContinue) { throw 'NeeView is already running; a second launch would join it.' }

$caseData = Read-Json $Case
$id = $caseData.id
if ($id -cnotmatch '^[a-z0-9]+(-[a-z0-9]+)+$') { throw "Invalid trace id: $id" }
if ($caseData.layer -notin 'command', 'raw') { throw "Invalid trace layer: $($caseData.layer)" }
$exe = Join-Path $NeeViewDir 'NeeView.exe'
$manifest = Join-Path $Fixtures 'manifest.json'
$settingsFile = Join-Path $NeeViewDir 'NeeView.settings.json'
foreach ($file in $exe, $manifest, $settingsFile, $PackageFile) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Required file missing: $file" }
}
$settings = Read-Json $settingsFile
if ($settings.PackageType -ne 'Zip' -or $settings.UseLocalApplicationData) {
    throw 'Use the self-contained NeeView 46.3 zip with UseLocalApplicationData disabled.'
}
$work = Join-Path $WorkRoot $id
$out = Join-Path $OutRoot $id
foreach ($dir in $work, $out) { if (Test-Path -LiteralPath $dir) { throw "$dir exists; trace ids are never overwritten." } }
$profileDir = Join-Path $work 'profile'
$scripts = Join-Path $work 'driver'
$shots = Join-Path $out 'shots'
New-Item -ItemType Directory -Path $profileDir, $scripts, $shots | Out-Null

# Initial state: the committed seed profile plus whatever the case adds.
Copy-Item -Path (Join-Path $here 'seed-profile\*') -Destination $profileDir -Recurse
if ($caseData.initial_profile) { Copy-Item -Path (Join-Path (Split-Path -Parent $Case) "$($caseData.initial_profile)\*") -Destination $profileDir -Recurse -Force }
Copy-Item -LiteralPath $profileDir -Destination (Join-Path $out 'initial') -Recurse

# Resolve placeholders and write run.js beside the driver.
$vars = @{ '{fixtures}' = $Fixtures; '{out}' = $out; '{profile}' = $profileDir }
$common = Read-Json (Join-Path $here 'common-setup.json')
$run = [ordered]@{
    out = $out; shots = $shots; settle_ms = 200; layer = $caseData.layer
    setup = @($common.setup) + @($caseData.setup | Where-Object { $null -ne $_ })
    steps = @($caseData.steps | Where-Object { $null -ne $_ }); finish = @($common.finish)
}
$runJson = $run | ConvertTo-Json -Depth 32 -Compress
foreach ($key in $vars.Keys) { $runJson = $runJson.Replace($key, ($vars[$key] | ConvertTo-Json).Trim('"')) }
Copy-Item -Path (Join-Path $here 'driver.nvjs'), (Join-Path $here 'observe.js') -Destination $scripts
[IO.File]::WriteAllText((Join-Path $scripts 'run.js'), "var LT_RUN = $runJson;", $utf8)
if ($caseData.layer -eq 'raw') {
    $eventDir = Join-Path $profileDir 'Scripts'
    New-Item -ItemType Directory -Path $eventDir -Force | Out-Null
    Copy-Item -Path (Join-Path $here 'OnPageChanged.nvjs'), (Join-Path $here 'observe.js'), (Join-Path $scripts 'run.js') -Destination $eventDir
}

# Hermetic launch: NEEVIEW_PROFILE moves every save file (NeeView/System/Environment.cs:187-233).
$arguments = @('--setting', "`"$(Join-Path $profileDir 'UserSetting.json')`"", '--new-window', 'on', '--window', 'normal', '--blank', '--script', "`"$(Join-Path $scripts 'driver.nvjs')`"")
$clock = [Diagnostics.Stopwatch]::StartNew()
$previousProfile = $env:NEEVIEW_PROFILE
try {
    $env:NEEVIEW_PROFILE = $profileDir
    $process = Start-Process -FilePath $exe -WorkingDirectory $NeeViewDir -ArgumentList $arguments -PassThru
} finally {
    $env:NEEVIEW_PROFILE = $previousProfile
}

# Log every distinct main-window title; the title format set in common-setup.json carries page and half.
$titles = New-Object System.Collections.Generic.List[object]
$last = $null
$rawStarted = $false
while (-not $process.HasExited) {
    if ($clock.Elapsed.TotalSeconds -gt $TimeoutSeconds) { $process.Kill(); throw "Timed out after $TimeoutSeconds s." }
    $process.Refresh()
    if ($process.MainWindowTitle -ne $last) {
        $last = $process.MainWindowTitle
        $titles.Add([ordered]@{ ms = $clock.ElapsedMilliseconds; title = $last })
    }
    if ($caseData.layer -eq 'raw' -and -not $rawStarted -and (Test-Path -LiteralPath (Join-Path $out 'ready.flag'))) {
        $rawStarted = $true
        Copy-Item -LiteralPath $RawInput -Destination (Join-Path $out 'input.ahk')
        Start-Process -FilePath $AutoHotkey -ArgumentList "`"$RawInput`"", "`"$(Join-Path $out 'input-log.jsonl')`"" -Wait
        [IO.File]::WriteAllText((Join-Path $out 'finish.flag'), 'finish', $utf8)
    }
    Start-Sleep -Milliseconds 25
}
if (-not (Test-Path -LiteralPath (Join-Path $out 'done.flag'))) { throw 'NeeView exited before the driver finished.' }
$records = @(Read-JsonLines (Join-Path $out 'observations.jsonl'))
$setupLog = @($records | Where-Object { $_.phase -eq 'setup' })
$steps = @($records | Where-Object { $_.phase -eq 'steps' })
$finish = @($records | Where-Object { $_.phase -eq 'finish' })
if ($setupLog.Count -ne $run.setup.Count -or $finish.Count -ne $run.finish.Count -or ($caseData.layer -eq 'command' -and $steps.Count -ne $run.steps.Count)) {
    throw "Incomplete capture. See $out\observations.jsonl."
}
foreach ($record in $setupLog + $finish) {
    if ($record.error -or $record.executed -ne $true) {
        throw "Capture failed at $($record.phase) step $($record.n). See $out\observations.jsonl."
    }
}
foreach ($record in $steps) {
    $view = $record.observe.view
    if ($null -ne $view -and @($view).Count -gt 0 -and (-not $record.shot -or -not (Test-Path -LiteralPath (Join-Path $shots $record.shot) -PathType Leaf))) {
        throw "Step $($record.n) has a visible page but no exported shot. See $out\observations.jsonl."
    }
}

# Final state: the profile as NeeView left it. The backup itself was written by the finish steps.
Copy-Item -LiteralPath $profileDir -Destination (Join-Path $out 'final') -Recurse
$os = Get-CimInstance Win32_OperatingSystem
$video = Get-CimInstance Win32_VideoController | Select-Object -First 1
$events = @(Get-ChildItem -LiteralPath $out -Filter 'events-*.json' | Sort-Object Name | ForEach-Object { Read-Json $_.FullName })
$trace = [ordered]@{
    schema = 'leafturn.oracle.trace/1'
    id = $id
    title = $caseData.title
    layer = $caseData.layer
    reference = [ordered]@{
        app = 'NeeView'; version = '46.3'; commit = '686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa'
        package = [ordered]@{ file = (Split-Path -Leaf $PackageFile); sha256 = Get-Sha256 $PackageFile; type = $settings.PackageType; revision = $settings.Revision }
        exe_sha256 = Get-Sha256 $exe
    }
    host = [ordered]@{
        os = "$($os.Caption) $($os.Version)"; culture = (Get-Culture).Name; ui_culture = (Get-UICulture).Name; timezone = (Get-TimeZone).Id
        display = [ordered]@{ width = $video.CurrentHorizontalResolution; height = $video.CurrentVerticalResolution; refresh_hz = $video.CurrentRefreshRate; scale_percent = 100 }
    }
    fixtures = [ordered]@{ manifest_sha256 = Get-Sha256 $manifest; books = @($caseData.books) }
    capture = [ordered]@{ tool_sha256 = Get-FileHashes $here; case_sha256 = Get-Sha256 $Case }
    initial = [ordered]@{ dir = 'initial'; files = Get-FileHashes (Join-Path $out 'initial'); setup = $run.setup }
    steps = $steps
    events = $events
    titles = $titles
    final = [ordered]@{ dir = 'final'; files = Get-FileHashes (Join-Path $out 'final'); backup = 'backup.nvzip'; backup_sha256 = Get-Sha256 (Join-Path $out 'backup.nvzip'); finish = $finish }
    setup_log = $setupLog
    shots = Get-FileHashes $shots
}
# Redact machine paths back to placeholders so traces compare across machines.
$json = $trace | ConvertTo-Json -Depth 32
foreach ($key in $vars.Keys) { $json = $json.Replace(($vars[$key] | ConvertTo-Json).Trim('"'), $key) }
[IO.File]::WriteAllText((Join-Path $out 'trace.json'), $json, $utf8)
Remove-Item -LiteralPath (Join-Path $out 'observations.jsonl'), (Join-Path $out 'done.flag') -ErrorAction SilentlyContinue
Write-Output "Wrote $(Join-Path $out 'trace.json')"
