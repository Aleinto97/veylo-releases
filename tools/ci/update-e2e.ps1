# The updater, end to end, on the INSTALLED Windows copy, as update-e2e.sh does elsewhere: a fake
# release one patch version up must be in place, running, and the old copy gone; the next one, whose
# program ends as soon as it starts, must be taken back.
#   pwsh tools/ci/update-e2e.ps1 -Exe <installed veylo-dx.exe> -Zip <release zip it came from>
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Zip)
$ErrorActionPreference = 'Stop'
$Zip = (Resolve-Path $Zip).Path
$dest = Split-Path $Exe
$name = Split-Path -Leaf $Zip
$work = Join-Path ([IO.Path]::GetTempPath()) "veylo-e2e-$PID"
$data = Join-Path $work 'data'
New-Item -ItemType Directory -Force $data | Out-Null
$server = $null
function Get-Version { (Get-Content -Raw (Join-Path $dest '.veylo-bundle')).Trim() }
function Get-Ours { @(Get-Process veylo-dx -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe }) }
function Stop-Ours { Get-Ours | Stop-Process -Force -ErrorAction SilentlyContinue; Start-Sleep -Seconds 2 }

# The package as version $Version; a broken one's program says its version and does no more.
function New-Package([string]$Version, [bool]$Broken) {
    $pkg = Join-Path $work 'pkg'
    $serve = Join-Path $work "serve-$Version"
    New-Item -ItemType Directory -Force $serve | Out-Null
    Expand-Archive -Force -Path $Zip -DestinationPath $pkg
    if ($Broken) {
        Remove-Item -Force (Join-Path $pkg 'veylo-dx.exe')
        & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo "/out:$pkg\veylo-dx.exe" "$PSScriptRoot\windows-stub.cs"
        if ($LASTEXITCODE -ne 0) { throw 'The stand-in program did not compile' }
    }
    Set-Content -NoNewline -Path (Join-Path $pkg '.veylo-bundle') -Value $(if ($Broken) { "$Version dies" } else { $Version })
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($pkg, (Join-Path $serve $name))
    Remove-Item -Recurse -Force $pkg
    return (Join-Path $serve $name)
}

# Serves the package as $Version and has the installed copy update itself to it.
function Update-To([string]$Version, [string]$Package) {
    $out = Join-Path $work 'server.out'; $err = Join-Path $work 'server.err'
    $script:server = Start-Process python -PassThru -NoNewWindow -RedirectStandardOutput $out -RedirectStandardError $err `
        -ArgumentList "`"$PSScriptRoot\fake-release.py`"", '--tag', "v$Version", "`"$Package`""
    # (A file that is empty still gives nothing at all, which matches and does not match.)
    [string]$said = ''
    for ($i = 0; $i -lt 100 -and $said -notmatch 'port=\d+\s'; $i++) { Start-Sleep -Milliseconds 200; $said = Get-Content -Raw $out -ErrorAction SilentlyContinue }
    if (-not ($said -match '(?s)key=(\S+)\s+port=(\d+)')) { Get-Content $err; throw 'The fake release server did not start' }
    $env:VEYLO_UPDATE_KEY = $Matches[1]
    $env:VEYLO_UPDATE_FEED = "http://127.0.0.1:$($Matches[2])"
    $env:VEYLO_DX_DATA = $data
    $env:VEYLO_NO_DIALOG = '1'
    $log = Join-Path $work 'update.log'
    $p = Start-Process -FilePath $Exe -ArgumentList '--update-now' -PassThru -NoNewWindow -RedirectStandardOutput $log -RedirectStandardError "$log.err"
    if (-not $p.WaitForExit(180000)) { Stop-Process -Id $p.Id -Force; throw '--update-now was still running after 180 s' }
    Get-Content $log, "$log.err" -ErrorAction SilentlyContinue
    Write-Host '--- fake release server'
    Get-Content $err
    Stop-Process -Id $script:server.Id -Force
    $script:server = $null
    if ($p.ExitCode -ne 0) { throw "--update-now exited $($p.ExitCode)" }
    if ((Get-Content -Raw $log) -notmatch "update: applying $([regex]::Escape($Version))") { throw "--update-now did not apply v$Version" }
    # Until the script that takes over after Veylo is through: it takes its folder with it.
    for ($i = 0; $i -lt 180; $i++) {
        if (-not (Test-Path (Join-Path $data 'updates\veylo-*'))) { return }
        Start-Sleep -Seconds 1
    }
    Get-ChildItem -Recurse (Join-Path $data 'updates') | Format-Table FullName, Length
    throw 'The apply script did not end'
}

try {
    $first = Get-Version
    $numbers = ($first -split '-')[0] -split '\.'
    $second = "$($numbers[0]).$($numbers[1]).$([int]$numbers[2] + 1)"
    $third = "$($numbers[0]).$($numbers[1]).$([int]$numbers[2] + 2)"

    Write-Host "== $first -> $second, a good one"
    Update-To $second (New-Package $second $false)
    if ((Get-Version) -ne $second) { throw "The installed copy is $(Get-Version), not $second" }
    if (Test-Path "$dest.old") { throw 'The old copy is still there' }
    if (Test-Path (Join-Path $data 'updates\not-here')) { throw 'The new copy did not start here' }
    if ((Get-Ours).Count -eq 0) { throw 'The updated copy is not running' }
    Stop-Ours

    Write-Host "== $second -> $third, which ends as soon as it starts"
    Update-To $third (New-Package $third $true)
    if ((Get-Version) -ne $second) { throw "After a copy that does not start, $(Get-Version) is there and not $second" }
    if ((Get-Ours).Count -eq 0) { throw 'The copy that came back is not running' }
    if (Test-Path "$dest.old") { throw 'A second copy was left beside it' }
    Write-Host "Updater end to end: $first -> $second in place, $third taken back."
} finally {
    if ($server) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
    Stop-Ours
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
