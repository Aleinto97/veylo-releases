# The Windows app's update script (apps/veylo/src/updater/apply-windows.ps1) on made-up packages, run
# by Windows PowerShell 5.1 as Veylo runs it, and the installer's look at a release's signature:
#   powershell -ExecutionPolicy Bypass -File tools/ci/apply-windows-test.ps1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$root = Split-Path (Split-Path $PSScriptRoot)
$base = [IO.Path]::Combine([IO.Path]::GetTempPath(), "veylo-apply-$PID")
$updates = [IO.Path]::Combine($base, 'data', 'updates')
[void][IO.Directory]::CreateDirectory($updates)

# Another drive than the one the download is on: a runner has D:, else a folder that stands in for one.
$elsewhere = "D:\veylo-apply-$PID"
$made = $null
if (-not (Test-Path 'D:\')) {
    [void][IO.Directory]::CreateDirectory("$base\drive")
    subst V: "$base\drive"
    $made = 'V:'
    $elsewhere = 'V:\apps'
}

$stub = "$base\stub.exe"
& "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo "/out:$stub" "$PSScriptRoot\windows-stub.cs"
if ($LASTEXITCODE -ne 0) { throw 'The stand-in program did not compile' }
$script = [IO.File]::ReadAllText("$root\apps\veylo\src\updater\apply-windows.ps1")
$script = $script.Replace('@ALLOWED@', "'veylo-dx.exe', '.veylo-bundle', 'picks-ai', 'licenses', 'data', 'libmpv-2.dll'")

$script:wrong = 0
function Check([string]$What, [bool]$Right) {
    if ($Right) { Write-Host "  $What" } else { $script:wrong++; Write-Host "::error::not so: $What" }
}
function Has([string]$Path) { [IO.File]::Exists($Path) -or [IO.Directory]::Exists($Path) }
function Text([string]$Path) { if ([IO.File]::Exists($Path)) { [IO.File]::ReadAllText($Path).Trim() } else { '' } }
# A folder as a package has it: $Is is what its .veylo-bundle says.
function New-Copy([string]$Folder, [string]$Is) {
    [void][IO.Directory]::CreateDirectory("$Folder\picks-ai\runtime")
    [void][IO.Directory]::CreateDirectory("$Folder\licenses")
    [IO.File]::Copy($stub, "$Folder\veylo-dx.exe")
    [IO.File]::WriteAllText("$Folder\.veylo-bundle", $Is)
    [IO.File]::WriteAllText("$Folder\picks-ai\model.onnx", $Is)
    [IO.File]::WriteAllText("$Folder\licenses\THIRD_PARTY_LICENSES.md", $Is)
}
# Puts "2 $Does" in the place of what is in $Dest.
function Update([string]$Dest, [string]$Does, [int]$Restart = 1) {
    foreach ($note in @("$updates\not-here")) { if (Has $note) { [IO.File]::Delete($note) } }
    $work = "$updates\veylo-2-$([Guid]::NewGuid().ToString('N'))"
    [void][IO.Directory]::CreateDirectory($work)
    New-Copy "$base\pkg" "2 $Does"
    [IO.Compression.ZipFile]::CreateFromDirectory("$base\pkg", "$work\veylo-windows-x64.zip")
    [IO.Directory]::Delete("$base\pkg", $true)
    [IO.File]::WriteAllText("$work\apply.ps1", $script)
    $gone = Start-Process cmd.exe -ArgumentList '/c', 'exit' -PassThru -WindowStyle Hidden
    $gone.WaitForExit()
    Push-Location ([IO.Path]::GetTempPath())
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$work\apply.ps1" -ProcessId $gone.Id -Version 2 `
        -Restart $Restart -Zip "$work\veylo-windows-x64.zip" -Dest $Dest
    Pop-Location
    Check 'the download is gone' (-not (Has $work))
    Check 'nothing half made is left' (@([IO.Directory]::GetFileSystemEntries((Split-Path $Dest)) | Where-Object { $_ -like '*.new.*' }).Count -eq 0)
}
function Is-Version([string]$Dest, [string]$Is) {
    Check "it is $Is" ((Text "$Dest\.veylo-bundle") -eq $Is -and (Text "$Dest\picks-ai\model.onnx") -eq $Is)
}

try {
    Write-Host '== On another drive'
    $dest = "$elsewhere\Veylo"
    New-Copy $dest '1 good'
    Update $dest 'good'
    Is-Version $dest '2 good'
    Check 'the old copy is gone' (-not (Has "$dest.old"))
    Check 'nobody complains' (-not (Has "$updates\not-here"))

    Write-Host '== With brackets in the path'
    $dest = "$elsewhere\[x] Films [1]\Veylo"
    New-Copy $dest '1 good'
    Update $dest 'good'
    Is-Version $dest '2 good'
    Check 'the old copy is gone' (-not (Has "$dest.old"))

    Write-Host '== In a folder that holds other things'
    $dest = "$elsewhere\Downloads"
    New-Copy $dest '1 good'
    [IO.File]::WriteAllText("$dest\holiday.jpg", 'mine')
    [void][IO.Directory]::CreateDirectory("$dest\papers")
    Update $dest 'good'
    Is-Version $dest '2 good'
    Check 'the other things are still there' ((Text "$dest\holiday.jpg") -eq 'mine' -and (Has "$dest\papers"))
    Check 'nothing of the exchange is left' (@([IO.Directory]::GetFileSystemEntries($dest) | Where-Object { $_ -like '*\.veylo-prev.*' -or $_ -like '*\.veylo-new.*' }).Count -eq 0)

    Write-Host '== A new copy that does not run here'
    $dest = "$elsewhere\Refused"
    New-Copy $dest '1 good'
    Update $dest 'refuses'
    Is-Version $dest '1 good'
    Check 'the one that stays knows why' ((Text "$updates\not-here") -eq '2')

    Write-Host '== A new copy that ends as soon as it starts'
    foreach ($shared in @($false, $true)) {
        $dest = "$elsewhere\Dies$shared"
        New-Copy $dest '1 good'
        if ($shared) { [IO.File]::WriteAllText("$dest\holiday.jpg", 'mine') }
        Update $dest 'dies'
        Is-Version $dest '1 good'
        Check 'the one that is back knows why' ((Text "$updates\not-here") -eq '2')
        Check 'no other copy is left' (-not (Has "$dest.old"))
    }

    Write-Host '== When Veylo is closed: put in place, not started'
    $dest = "$elsewhere\Closed"
    New-Copy $dest '1 good'
    Update $dest 'good' 0
    Is-Version $dest '2 good'
    Check 'the old copy waits for the next start' ((Text "$dest.old\.veylo-bundle") -eq '1 good')

    Write-Host '== The signature of a release (install.ps1)'
    $parsed = [Management.Automation.Language.Parser]::ParseFile("$root\install.ps1", [ref]$null, [ref]$null)
    $function = $parsed.Find({ param($a) $a -is [Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq 'Test-ListSignature' }, $true)
    . ([scriptblock]::Create($function.Extent.Text))
    $keys = "$base\my keys"
    [void][IO.Directory]::CreateDirectory($keys)
    & cmd.exe /c "ssh-keygen -q -t ed25519 -N `"`" -C test -f `"$keys\key`" 2>&1"
    [IO.File]::WriteAllText("$keys\list", "# Veylo 2`n")
    & cmd.exe /c "ssh-keygen -q -Y sign -f `"$keys\key`" -n veylo-release `"$keys\list`" 2>&1"
    function Accepts([string]$List) { try { Test-ListSignature $List; $true } catch { Write-Host "  ($($_.Exception.Message))"; $false } }
    $listKey = ([IO.File]::ReadAllText("$keys\key.pub") -split ' ')[1]
    Check 'its own is taken' (Accepts "$keys\list")
    [IO.File]::WriteAllText("$keys\changed", "# Veylo 3`n")
    [IO.File]::Copy("$keys\list.sig", "$keys\changed.sig")
    Check 'one of another list is not' (-not (Accepts "$keys\changed"))
    [IO.File]::WriteAllText("$keys\bare", "# Veylo 2`n")
    Check 'a list without one is not' (-not (Accepts "$keys\bare"))
    $listKey = 'AAAAC3NzaC1lZDI1NTE5AAAAIOJlPi/M2mqe0EfwHYT4I0ZxtJwAeRWs6uQSMTAb3HRZ'
    Check 'one of another key is not' (-not (Accepts "$keys\list"))
} finally {
    # (The last ones started sleep for three seconds.)
    Start-Sleep -Seconds 4
    foreach ($folder in @($elsewhere, $base)) { try { [IO.Directory]::Delete($folder, $true) } catch {} }
    if ($made) { subst $made /D }
}
if ($script:wrong -gt 0) { throw "$($script:wrong) of the checks failed" }
Write-Host 'The Windows update script does what it should.'
