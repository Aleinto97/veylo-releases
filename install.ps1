# Veylo for Windows: install, or update to, the latest release. In PowerShell or Windows Terminal:
#   irm https://raw.githubusercontent.com/Aleinto97/veylo-releases/main/install.ps1 | iex
# Installs to %LOCALAPPDATA%\Programs\Veylo (no admin rights) with Start menu and desktop shortcuts,
# and opens veylo:// links (and stremio:// ones, unless another app already does) with Veylo (the
# link arrives as its first argument).
# The bundle starts as veylo-dx.exe, the name the DX app had, so its shortcuts and updater keep working.
# Later versions arrive through the Update button inside Veylo.
# Testing: $env:VEYLO_ZIP = <local zip> installs that file; $env:VEYLO_NO_LAUNCH = 1 doesn't open the app.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$repo = 'Aleinto97/veylo-releases'
$assetName = 'veylo-windows-x64.zip'
$dest = Join-Path $env:LOCALAPPDATA 'Programs\Veylo'
$exe = Join-Path $dest 'veylo-dx.exe'

if ($env:VEYLO_ZIP) {
    $label = 'from ' + (Split-Path -Leaf $env:VEYLO_ZIP)
} else {
    $release = Invoke-RestMethod -UseBasicParsing -Uri "https://api.github.com/repos/$repo/releases/latest" -Headers @{ 'User-Agent' = 'veylo-installer' }
    $asset = $release.assets | Where-Object { $_.name -eq $assetName } | Select-Object -First 1
    if (-not $asset) { throw "The latest Veylo release has no Windows download yet." }
    $label = $release.tag_name
}
Write-Host "Installing Veylo $label..."

# A running Veylo from this folder holds its files: close it first.
Get-Process veylo-dx -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe } | Stop-Process -Force
Start-Sleep -Milliseconds 500

$zip = Join-Path ([IO.Path]::GetTempPath()) $assetName
if ($env:VEYLO_ZIP) {
    Copy-Item -Force $env:VEYLO_ZIP $zip
} else {
    $sumsAsset = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1
    if (-not $sumsAsset) { throw "Refusing to install: SHA256SUMS.txt is missing from the release." }
    # Saved and read back as text: PowerShell hands a download served as application/octet-stream
    # (GitHub's release assets) back as bytes, where no line would ever match.
    $sumsFile = Join-Path ([IO.Path]::GetTempPath()) 'veylo-SHA256SUMS.txt'
    Invoke-WebRequest -UseBasicParsing -Uri $sumsAsset.browser_download_url -OutFile $sumsFile
    $sumsText = [IO.File]::ReadAllText($sumsFile)
    Remove-Item -Force $sumsFile -ErrorAction SilentlyContinue
    $expected = $null
    foreach ($line in ($sumsText -split "`r?`n")) {
        $parts = $line.Trim() -split '\s+'
        if ($parts.Length -ge 2 -and $parts[1].TrimStart('*') -eq $assetName) {
            $expected = $parts[0].ToLowerInvariant()
            break
        }
    }
    if (-not $expected) { throw "Refusing to install: $assetName checksum not found in SHA256SUMS.txt." }
    Invoke-WebRequest -UseBasicParsing -Uri $asset.browser_download_url -OutFile $zip
    $actual = (Get-FileHash -Algorithm SHA256 -Path $zip).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        Remove-Item -Force $zip -ErrorAction SilentlyContinue
        throw "Refusing to install: SHA-256 verification failed for $assetName."
    }
}
New-Item -ItemType Directory -Force -Path $dest | Out-Null
Expand-Archive -Force -Path $zip -DestinationPath $dest
Remove-Item -Force $zip

# Register per-user deep-link protocol handlers (no admin rights needed): veylo:// always;
# stremio:// only when no other app (Stremio itself) handles it, or with $env:VEYLO_STREMIO_HANDLER = 1.
$schemes = @('veylo')
$stremioCmd = $null
foreach ($root in @('HKCU:\Software\Classes', 'HKLM:\Software\Classes')) {
    $key = "$root\stremio\shell\open\command"
    if (-not $stremioCmd -and (Test-Path $key)) { $stremioCmd = (Get-ItemProperty $key).'(default)' }
}
if ($env:VEYLO_STREMIO_HANDLER -eq '1' -or -not $stremioCmd -or $stremioCmd -like '*veylo-dx.exe*') {
    $schemes = @('stremio', 'veylo')
} elseif ($env:VEYLO_STREMIO_HANDLER -ne '0') {
    Write-Host 'stremio:// links stay with the app that already opens them (set VEYLO_STREMIO_HANDLER=1 to give them to Veylo).'
}
foreach ($scheme in $schemes) {
    $baseKey = "HKCU:\Software\Classes\$scheme"
    New-Item -Path "$baseKey\shell\open\command" -Force | Out-Null
    Set-ItemProperty -Path $baseKey -Name '(Default)' -Value "URL:$scheme Protocol"
    Set-ItemProperty -Path $baseKey -Name 'URL Protocol' -Value ''
    Set-ItemProperty -Path "$baseKey\shell\open\command" -Name '(Default)' -Value "`"$exe`" `"%1`""
}

# Veylo starts in its data folder, not its install folder: the in-app updater's helper inherits the
# working directory, and Windows can't move a folder that is a process's current directory.
$dataDir = Join-Path $env:LOCALAPPDATA 'veylo-dx'
New-Item -ItemType Directory -Force -Path $dataDir | Out-Null
$shell = New-Object -ComObject WScript.Shell
foreach ($folder in @([Environment]::GetFolderPath('Programs'), [Environment]::GetFolderPath('Desktop'))) {
    $link = $shell.CreateShortcut((Join-Path $folder 'Veylo.lnk'))
    $link.TargetPath = $exe
    $link.WorkingDirectory = $dataDir
    $link.Save()
}
if ($env:VEYLO_NO_LAUNCH) {
    Write-Host "Veylo $label is installed in $dest."
} else {
    Write-Host "Veylo $label is installed. Opening it now; next time use the Start menu or desktop shortcut."
    Start-Process -FilePath $exe -WorkingDirectory $dataDir
}
