# UNTESTED ON WINDOWS: written from NeeView 46.3 source and verified offline with simulated inputs.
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
    [string] $SeedTraceDir,                         # optional seed trace dir override for initial_profile_from cases
    [string] $RawInput,                             # AutoHotkey v2 script for raw-layer cases
    [string] $AutoHotkey = 'C:\oracle\tools\AutoHotkey64.exe',
    [int] $TimeoutSeconds = 300
)
$ErrorActionPreference = 'Stop'
$utf8 = New-Object System.Text.UTF8Encoding $false

function Trim-DirSeparator([string] $Path) {
    if ($Path.Length -gt 1 -and $Path -notmatch '^[A-Za-z]:\\$') {
        return $Path.TrimEnd('\', '/')
    }
    return $Path
}
function Resolve-NormalizedPath([string] $Path, [switch] $TrimTrailing) {
    $resolved = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    $full = [IO.Path]::GetFullPath($resolved)
    if ($TrimTrailing) { return Trim-DirSeparator $full }
    return $full
}
$here = Trim-DirSeparator (Get-Item -LiteralPath (Split-Path -Parent $MyInvocation.MyCommand.Path)).FullName

function Get-Sha256Bytes([byte[]] $Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        return ([BitConverter]::ToString($sha.ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant())
    } finally {
        $sha.Dispose()
    }
}
function Get-Sha256([string] $Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }
function Get-DirectoryFileMap([string] $Dir) {
    $full = (Get-Item -LiteralPath $Dir).FullName
    $prefix = if ($full.EndsWith('\') -or $full.EndsWith('/')) { $full } else { $full + [IO.Path]::DirectorySeparatorChar }
    $entries = New-Object 'System.Collections.Generic.Dictionary[string,string]' ([StringComparer]::Ordinal)
    $keys = New-Object 'System.Collections.Generic.List[string]'
    foreach ($item in @(Get-ChildItem -LiteralPath $full -Recurse -File -Force)) {
        $rel = $item.FullName.Substring($prefix.Length).Replace('\', '/')
        $entries[$rel] = Get-Sha256 $item.FullName
        $keys.Add($rel)
    }
    $keys.Sort([StringComparer]::Ordinal)
    return [pscustomobject]@{ Entries = $entries; Keys = $keys }
}
function Get-FileHashes([string] $Dir) {
    $scan = Get-DirectoryFileMap $Dir
    $map = New-Object System.Collections.Specialized.OrderedDictionary ([StringComparer]::Ordinal)
    foreach ($key in $scan.Keys) { $map[$key] = $scan.Entries[$key] }
    return $map
}
function Get-FolderTreeDigest([string] $Dir) {
    $scan = Get-DirectoryFileMap $Dir
    $lines = New-Object 'System.Collections.Generic.List[string]'
    foreach ($key in $scan.Keys) {
        $lines.Add("$key`0$($scan.Entries[$key])`n")
    }
    $lines.Sort([StringComparer]::Ordinal)
    $payload = $lines -join ''
    return [pscustomobject]@{
        TreeSha256 = Get-Sha256Bytes ($utf8.GetBytes($payload))
        Files = $scan.Entries
    }
}
function Assert-SafeRelativePath([string] $RelPath, [string] $Label) {
    if ([string]::IsNullOrWhiteSpace($RelPath) -or [IO.Path]::IsPathRooted($RelPath)) {
        throw "Unsafe path in fixture manifest for ${Label}: $RelPath"
    }
    foreach ($segment in $RelPath.Replace('\', '/').Split('/')) {
        if ($segment -eq '' -or $segment -eq '.' -or $segment -eq '..') {
            throw "Unsafe path segment in fixture manifest for ${Label}: $RelPath"
        }
    }
}
function Copy-DirectoryContents([string] $SourceDir, [string] $DestDir) {
    foreach ($item in @(Get-ChildItem -LiteralPath $SourceDir -Force)) {
        Copy-Item -LiteralPath $item.FullName -Destination $DestDir -Recurse -Force
    }
}
function Read-Json([string] $Path) { [IO.File]::ReadAllText($Path, $utf8) | ConvertFrom-Json }
function Read-JsonLines([string] $Path) {
    if (Test-Path -LiteralPath $Path) { [IO.File]::ReadAllLines($Path, $utf8) | Where-Object { $_ } | ForEach-Object { $_ | ConvertFrom-Json } }
}

function Assert-FixturesMatchManifest([string] $FixturesRoot, [object] $ManifestData, [string[]] $BookRefs) {
    if ($ManifestData.schema -cne 'leafturn.oracle.fixtures/1') {
        throw "Unsupported fixture manifest schema: $($ManifestData.schema)"
    }
    if ($BookRefs.Count -eq 0) {
        throw 'Case must declare at least one fixture book.'
    }
    $byName = New-Object 'System.Collections.Generic.Dictionary[string,object]' ([StringComparer]::Ordinal)
    foreach ($book in @($ManifestData.books)) {
        $byName[$book.name] = $book
    }
    foreach ($bookRef in $BookRefs) {
        if ($bookRef.StartsWith('folder/', [StringComparison]::Ordinal)) {
            $name = $bookRef.Substring('folder/'.Length)
            if (-not $byName.ContainsKey($name)) { throw "Fixture manifest has no book '$name' (referenced by '$bookRef')." }
            $folder = $byName[$name].forms.folder
            if ($null -eq $folder) { throw "Book '$name' has no folder form in manifest.json." }
            Assert-SafeRelativePath $folder.path "folder/$name"
            $folderPath = Join-Path $FixturesRoot ($folder.path.Replace('/', [IO.Path]::DirectorySeparatorChar))
            if (-not (Test-Path -LiteralPath $folderPath -PathType Container)) {
                throw "Fixture folder missing: $folderPath"
            }
            $digest = Get-FolderTreeDigest $folderPath
            foreach ($omittedName in @($folder.omitted | Where-Object { $null -ne $_ })) {
                if ($digest.Files.ContainsKey($omittedName)) {
                    throw "Fixture folder '$bookRef' contains omitted entry '$omittedName'; generate fixtures directly on the target volume with xtask oracle-fixtures."
                }
            }
            if ($digest.TreeSha256 -cne $folder.tree_sha256) {
                throw "Fixture folder '$bookRef' tree_sha256 mismatch (expected $($folder.tree_sha256), got $($digest.TreeSha256)). A host-to-guest copy onto a case-insensitive filesystem can collide names like a1.png/A1.png; generate fixtures directly on the target volume with xtask oracle-fixtures."
            }
        } elseif ($bookRef.EndsWith('.zip', [StringComparison]::Ordinal)) {
            $name = $bookRef.Substring(0, $bookRef.Length - 4)
            if (-not $byName.ContainsKey($name)) { throw "Fixture manifest has no book '$name' (referenced by '$bookRef')." }
            $zip = $byName[$name].forms.zip
            if ($null -eq $zip) { throw "Book '$name' has no zip form in manifest.json." }
            Assert-SafeRelativePath $zip.path "zip/$name"
            $zipPath = Join-Path $FixturesRoot ($zip.path.Replace('/', [IO.Path]::DirectorySeparatorChar))
            if (-not (Test-Path -LiteralPath $zipPath -PathType Leaf)) {
                throw "Fixture archive missing: $zipPath"
            }
            $actual = Get-Sha256 $zipPath
            if ($actual -cne $zip.sha256) {
                throw "Fixture archive '$bookRef' SHA-256 mismatch (expected $($zip.sha256), got $actual)."
            }
        } else {
            throw "Invalid book reference '$bookRef'; expected '<name>.zip' or 'folder/<name>'."
        }
    }
}

if (Get-Process -Name NeeView -ErrorAction SilentlyContinue) { throw 'NeeView is already running; a second launch would join it.' }

$Case = Resolve-NormalizedPath $Case
$NeeViewDir = Resolve-NormalizedPath $NeeViewDir -TrimTrailing
$PackageFile = Resolve-NormalizedPath $PackageFile
$Fixtures = Resolve-NormalizedPath $Fixtures -TrimTrailing
$OutRoot = Resolve-NormalizedPath $OutRoot -TrimTrailing
$WorkRoot = Resolve-NormalizedPath $WorkRoot -TrimTrailing
if ($SeedTraceDir) { $SeedTraceDir = Resolve-NormalizedPath $SeedTraceDir -TrimTrailing }

$caseData = Read-Json $Case
$id = $caseData.id
if ($id -cnotmatch '^[a-z0-9]+(-[a-z0-9]+)+$') { throw "Invalid trace id: $id" }
if ($caseData.layer -cnotin 'command', 'raw') { throw "Invalid trace layer: $($caseData.layer)" }
if ($caseData.initial_profile -and $caseData.initial_profile_from) {
    throw "Case '$id' cannot specify both initial_profile and initial_profile_from."
}
if ($SeedTraceDir -and -not $caseData.initial_profile_from) {
    throw "-SeedTraceDir is only valid for cases that declare initial_profile_from."
}
if ($caseData.initial_profile) {
    Assert-SafeRelativePath ([string]$caseData.initial_profile) 'initial_profile'
    $initialProfileDir = Join-Path (Split-Path -Parent $Case) ($caseData.initial_profile.Replace('/', [IO.Path]::DirectorySeparatorChar))
    if (-not (Test-Path -LiteralPath $initialProfileDir -PathType Container)) {
        throw "Initial profile directory missing: $initialProfileDir"
    }
}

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

$manifestData = Read-Json $manifest
Assert-FixturesMatchManifest $Fixtures $manifestData @($caseData.books | Where-Object { $null -ne $_ })
$manifestSha256 = Get-Sha256 $manifest
$exeSha256 = Get-Sha256 $exe

$seedFinalDir = $null
$seedTraceId = $null
$seedTraceSha256 = $null
if ($caseData.initial_profile_from) {
    $seedTraceId = [string]$caseData.initial_profile_from
    if ($seedTraceId -cnotmatch '^[a-z0-9]+(-[a-z0-9]+)+$') { throw "Invalid initial_profile_from trace id: $seedTraceId" }
    $seedDir = if ($SeedTraceDir) { $SeedTraceDir } else { Join-Path $OutRoot $seedTraceId }
    $seedTracePath = Join-Path $seedDir 'trace.json'
    $seedFinalDir = Join-Path $seedDir 'final'
    if (-not (Test-Path -LiteralPath $seedTracePath -PathType Leaf)) {
        throw "Paired seed trace missing: $seedTracePath. Run case '$seedTraceId' first."
    }
    if (-not (Test-Path -LiteralPath (Join-Path $seedFinalDir 'UserSetting.json') -PathType Leaf)) {
        throw "Paired seed final profile missing UserSetting.json: $seedFinalDir"
    }
    $seedTrace = Read-Json $seedTracePath
    if ($seedTrace.schema -cne 'leafturn.oracle.trace/1') { throw "Unsupported seed trace schema: $($seedTrace.schema)" }
    if ($seedTrace.id -cne $seedTraceId) { throw "Seed trace id mismatch: expected '$seedTraceId', got '$($seedTrace.id)'." }
    if ($seedTrace.layer -cne 'command') { throw "Paired seed trace '$seedTraceId' must be command layer, got '$($seedTrace.layer)'." }
    if ($seedTrace.fixtures.manifest_sha256 -cne $manifestSha256) {
        throw "Paired seed trace '$seedTraceId' used a different fixture manifest ($($seedTrace.fixtures.manifest_sha256) != $manifestSha256)."
    }
    if ($seedTrace.reference.exe_sha256 -cne $exeSha256) {
        throw "Paired seed trace '$seedTraceId' used a different NeeView executable ($($seedTrace.reference.exe_sha256) != $exeSha256)."
    }
    $actualSeedFiles = Get-FileHashes $seedFinalDir
    $expectedSeedProps = @($seedTrace.final.files.PSObject.Properties)
    if ($actualSeedFiles.Count -ne $expectedSeedProps.Count) {
        throw "Paired seed final/ file count mismatch for '$seedTraceId' (expected $($expectedSeedProps.Count), got $($actualSeedFiles.Count))."
    }
    foreach ($prop in $expectedSeedProps) {
        if (-not $actualSeedFiles.Contains($prop.Name) -or $actualSeedFiles[$prop.Name] -cne $prop.Value) {
            throw "Paired seed final/ file mismatch for '$($prop.Name)' in '$seedTraceId'."
        }
    }
    $seedTraceSha256 = Get-Sha256 $seedTracePath
}

$work = Join-Path $WorkRoot $id
$out = Join-Path $OutRoot $id
foreach ($dir in $work, $out) { if (Test-Path -LiteralPath $dir) { throw "$dir exists; trace ids are never overwritten." } }
$profileDir = Join-Path $work 'profile'
$scripts = Join-Path $work 'driver'
$shots = Join-Path $out 'shots'
New-Item -ItemType Directory -Path $profileDir, $scripts, $shots | Out-Null
Copy-Item -LiteralPath $manifest -Destination (Join-Path $out 'manifest.json')

# Initial state: either verbatim prior session final/ (paired restart) or committed seed profile.
if ($seedFinalDir) {
    Copy-DirectoryContents $seedFinalDir $profileDir
} else {
    Copy-DirectoryContents (Join-Path $here 'seed-profile') $profileDir
    if ($caseData.initial_profile) {
        Copy-DirectoryContents $initialProfileDir $profileDir
    }
}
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
$initialObj = [ordered]@{ dir = 'initial'; files = Get-FileHashes (Join-Path $out 'initial'); setup = $run.setup }
if ($seedTraceId) {
    $initialObj['from_trace'] = $seedTraceId
    $initialObj['from_trace_sha256'] = $seedTraceSha256
}
$trace = [ordered]@{
    schema = 'leafturn.oracle.trace/1'
    id = $id
    title = $caseData.title
    layer = $caseData.layer
    reference = [ordered]@{
        app = 'NeeView'; version = '46.3'; commit = '686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa'
        package = [ordered]@{ file = (Split-Path -Leaf $PackageFile); sha256 = Get-Sha256 $PackageFile; type = $settings.PackageType; revision = $settings.Revision }
        exe_sha256 = $exeSha256
    }
    host = [ordered]@{
        os = "$($os.Caption) $($os.Version)"; culture = (Get-Culture).Name; ui_culture = (Get-UICulture).Name; timezone = (Get-TimeZone).Id
        display = [ordered]@{ width = $video.CurrentHorizontalResolution; height = $video.CurrentVerticalResolution; refresh_hz = $video.CurrentRefreshRate; scale_percent = 100 }
    }
    fixtures = [ordered]@{ manifest_sha256 = $manifestSha256; books = @($caseData.books) }
    capture = [ordered]@{ tool_sha256 = Get-FileHashes $here; case_sha256 = Get-Sha256 $Case }
    initial = $initialObj
    steps = $steps
    events = $events
    titles = $titles
    final = [ordered]@{ dir = 'final'; files = Get-FileHashes (Join-Path $out 'final'); backup = 'backup.nvzip'; backup_sha256 = Get-Sha256 (Join-Path $out 'backup.nvzip'); finish = $finish }
    setup_log = $setupLog
    shots = Get-FileHashes $shots
}
# Redact machine paths back to placeholders so traces compare across machines.
# Replace longest paths first; use case-insensitive matching on Windows drives.
$json = $trace | ConvertTo-Json -Depth 32
$isWindowsHost = [IO.Path]::DirectorySeparatorChar -eq '\'
foreach ($key in ($vars.Keys | Sort-Object { $vars[$_].Length } -Descending)) {
    $escaped = ($vars[$key] | ConvertTo-Json).Trim('"')
    if ($isWindowsHost) {
        $replacement = $key
        $json = [regex]::Replace($json, [regex]::Escape($escaped), { param($m) $replacement }, [Text.RegularExpressions.RegexOptions]::IgnoreCase)
    } else {
        $json = $json.Replace($escaped, $key)
    }
}
[IO.File]::WriteAllText((Join-Path $out 'trace.json'), $json, $utf8)
Remove-Item -LiteralPath (Join-Path $out 'observations.jsonl'), (Join-Path $out 'done.flag') -ErrorAction SilentlyContinue
Write-Output "Wrote $(Join-Path $out 'trace.json')"
