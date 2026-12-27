# Puts a downloaded Veylo in the place of the installed one (updater.rs starts this, then quits):
#
#   apply-windows.ps1 -ProcessId <Veylo's> -Zip <zip> -Dest <install folder> -Version <x.y.z> [-Restart 0]
#
# As apply-linux.sh does: unpacked on the folder's own drive (Windows moves no folder to another
# one), tried, swapped, and the old copy goes only once the new one says that its window is up.
# A folder that holds other things too (Downloads) keeps them: only Veylo's own entries change.
# Names are taken as they are written everywhere: "[" and "]" are signs of a pattern to most commands.
# (Windows PowerShell 5.1. @ALLOWED@ becomes what the packages of this and earlier versions hold.)
param([int]$ProcessId, [string]$Zip, [string]$Dest, [string]$Version = '', [int]$Restart = 1)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
function At([string]$Folder, [string]$Name) { [IO.Path]::Combine($Folder, $Name) }
function Has([string]$Path) { [IO.File]::Exists($Path) -or [IO.Directory]::Exists($Path) }
function Drop([string]$Path) { if (Has $Path) { Remove-Item -LiteralPath $Path -Recurse -Force } }
function Put([string]$From, [string]$To) {
    if ([IO.Directory]::Exists($From)) { [IO.Directory]::Move($From, $To) } else { [IO.File]::Move($From, $To) }
}

$work = [IO.Path]::GetDirectoryName($Zip)
$updates = [IO.Path]::GetDirectoryName($work)
$exe = At $Dest 'veylo-dx.exe'
$backup = "$Dest.old"
$shown = At $work 'shown'
# Windows moves and deletes no folder that is any process's current one: neither Veylo's (its
# shortcuts start it there, and this helper with it) nor the one that goes at the end.
Set-Location -LiteralPath ([IO.Path]::GetTempPath())
# Veylo quits when it sees that somebody goes on here.
[IO.File]::WriteAllText((At $work 'runs'), '')

# Starts what is in the folder now; it says in the file $Told, if one is named, that its window is up.
function Start-Veylo([string]$Told) {
    if (-not $Restart -or -not (Has $exe)) { return $null }
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $exe
    if ($Told) { $start.Arguments = "--updated `"$Told`"" }
    $start.WorkingDirectory = [IO.Path]::GetDirectoryName($updates)
    return [Diagnostics.Process]::Start($start)
}
# Read by the copy that stays (updater.rs, `came_back`).
function Say-NoGood { [IO.File]::WriteAllText((At $updates 'not-here'), "$Version`n") }
function Works([string]$Program) {
    $try = New-Object Diagnostics.ProcessStartInfo
    $try.FileName = $Program
    $try.Arguments = '--version'
    $try.UseShellExecute = $false
    $try.CreateNoWindow = $true
    try { $p = [Diagnostics.Process]::Start($try) } catch { return $false }
    if (-not $p.WaitForExit(60000)) { $p.Kill(); return $false }
    return $p.ExitCode -eq 0
}
# The copy that was there returns: whatever half-made folder sits in its place goes.
function Restore-Backup {
    if (-not (Has (At $backup 'veylo-dx.exe'))) { return }
    try { Drop $Dest; Put $backup $Dest } catch {}
}

$stage = "$Dest.new.$PID"
$items = At $Dest ".veylo-prev.$PID"
$whole = $true
$taken = @()
$swapped = $false
# What the exchange took out returns, item by item.
function Restore-Items {
    foreach ($name in $script:taken) {
        $was = At $items $name
        if (-not (Has $was)) { continue }
        try { Drop (At $Dest $name); Put $was (At $Dest $name) } catch {}
    }
    $script:taken = @()
}

try {
    try { Wait-Process -Id $ProcessId -Timeout 30 -ErrorAction SilentlyContinue } catch {}
    Start-Sleep -Milliseconds 500
    # An earlier swap was cut off after the old copy moved aside: that one IS the install.
    if (-not (Has $exe)) { Restore-Backup }
    # Beside the folder, or in it where what is around it is not this user's to write to.
    try { [void][IO.Directory]::CreateDirectory($stage) } catch {
        $stage = At $Dest ".veylo-new.$PID"
        [void][IO.Directory]::CreateDirectory($stage)
        $whole = $false
    }
    [IO.Compression.ZipFile]::ExtractToDirectory($Zip, $stage)
    if (-not (Has (At $stage 'veylo-dx.exe'))) { throw 'Update archive missing veylo-dx.exe' }
    if (-not (Has (At $stage '.veylo-bundle'))) { throw 'Update archive missing .veylo-bundle' }
    if (-not (Works (At $stage 'veylo-dx.exe'))) { Say-NoGood; throw 'The new Veylo does not run here' }

    $new = @([IO.Directory]::GetFileSystemEntries($stage) | ForEach-Object { [IO.Path]::GetFileName($_) })
    $allowed = @(@ALLOWED@) + @($new | ForEach-Object { $_.ToLowerInvariant() })
    # The whole folder is replaced only when nothing in it is anybody else's.
    if ([IO.Directory]::Exists($Dest)) {
        foreach ($path in [IO.Directory]::GetFileSystemEntries($Dest)) {
            $name = [IO.Path]::GetFileName($path).ToLowerInvariant()
            if ($name -like '.veylo-new.*' -or $name -like '.veylo-prev.*') { continue }
            if (($allowed -notcontains $name) -or
                (($name -eq 'licenses') -and -not (Has (At $path 'THIRD_PARTY_LICENSES.md'))) -or
                (($name -eq 'data') -and -not (Has (At $path 'icudtl.dat')))) {
                $whole = $false
                break
            }
        }
    }
    for ($i = 0; $i -lt 10 -and -not $swapped; $i++) {
        try {
            if ($whole) {
                # (Only a backup that is an earlier Veylo goes, and while there is another one.)
                if ((Has (At $backup 'veylo-dx.exe')) -and (Has $exe)) { Drop $backup }
                Put $Dest $backup
                Put $stage $Dest
            } else {
                Drop $items
                [void][IO.Directory]::CreateDirectory($items)
                foreach ($name in $new) {
                    $there = At $Dest $name
                    if (($name -ieq 'licenses') -and (Has $there) -and -not (Has (At $there 'THIRD_PARTY_LICENSES.md'))) {
                        continue
                    }
                    if (Has $there) { Put $there (At $items $name); $taken += $name }
                    Put (At $stage $name) $there
                }
            }
            if (-not (Has $exe)) { throw 'New install is missing veylo-dx.exe' }
            $swapped = $true
        } catch {
            if ($whole) {
                if (-not (Has $exe)) { Restore-Backup }
            } else {
                # What is in place already is unpacked again for the next try.
                Restore-Items
                Drop $stage
                [void][IO.Directory]::CreateDirectory($stage)
                [IO.Compression.ZipFile]::ExtractToDirectory($Zip, $stage)
            }
            Start-Sleep -Seconds 1
        }
    }
} catch {
    # What is there stays, and is started below.
} finally {
    if (-not (Has $exe)) { if ($whole) { Restore-Backup } else { Restore-Items } }
    $p = $null
    try { $p = Start-Veylo $(if ($swapped) { $shown } else { '' }) } catch {}
    if ($swapped -and $Restart) {
        $until = (Get-Date).AddSeconds(60)
        while (-not (Has $shown) -and $p -and -not $p.HasExited -and (Get-Date) -lt $until) {
            Start-Sleep -Milliseconds 500
        }
        if (-not (Has $shown) -and (-not $p -or $p.HasExited)) {
            Say-NoGood
            if ($whole) { Restore-Backup } else { Restore-Items }
            try { [void](Start-Veylo '') } catch {}
        }
        # (Not started now, the next start clears the old copy away: `shown`.)
        try { if ($whole) { if (Has $exe) { Drop $backup } } else { Drop $items } } catch {}
    }
    try { Drop $stage } catch {}
    try { Drop $work } catch {}
}
