# Veylo for Windows: install, or update to, the latest release. In PowerShell or Windows Terminal:
#   irm https://raw.githubusercontent.com/Aleinto97/veylo-releases/main/install.ps1 | iex
# Installs to %LOCALAPPDATA%\Programs\Veylo (no admin rights) with Start menu and desktop shortcuts,
# and opens veylo:// links (and stremio:// ones, unless another app already does) with Veylo (the
# link arrives as its first argument).
# The bundle starts as veylo-dx.exe, the name the DX app had, so its shortcuts and updater keep working.
# Later versions arrive through the Update button inside Veylo.
# From a zip you already have (a release download, or tools/release.sh's dist/):
#   $env:VEYLO_ZIP = 'C:\path\veylo-windows-x64.zip'; ./install.ps1
# (a SHA256SUMS.txt beside it is checked too); $env:VEYLO_NO_LAUNCH = 1 doesn't open the app.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$repo = 'Aleinto97/veylo-releases'
$assetName = 'veylo-windows-x64.zip'
$dest = Join-Path $env:LOCALAPPDATA 'Programs\Veylo'
$exe = Join-Path $dest 'veylo-dx.exe'
# The public half of the key that every release's list of checksums is signed with.
$listKey = 'AAAAC3NzaC1lZDI1NTE5AAAAIOJlPi/M2mqe0EfwHYT4I0ZxtJwAeRWs6uQSMTAb3HRZ'

# Checks the signature <list>.sig of a release's list of checksums, where OpenSSH 8.1 or newer is
# there to do it (Windows 10 and 11 bring it along); elsewhere the checksums themselves have to do.
function Test-ListSignature([string]$List) {
    $tool = Get-Command ssh-keygen -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    $signers = Join-Path (Split-Path $List) 'signers'
    $said = Join-Path (Split-Path $List) 'said'
    # Runs it with <list> as its input; its answer goes to the file $said.
    $run = {
        param($Arguments)
        $p = Start-Process -FilePath $tool.Source -ArgumentList $Arguments -NoNewWindow -Wait -PassThru `
            -RedirectStandardInput $List -RedirectStandardOutput "$said.out" -RedirectStandardError $said
        $p.ExitCode
    }
    if ($tool) { [void](& $run '-Y verify') }
    if (-not $tool -or (Get-Content -Raw $said) -notmatch 'Too few arguments for verify') {
        Write-Host 'Note: without a recent ssh-keygen (OpenSSH) only the checksums are checked.'
        return
    }
    if (-not (Test-Path "$List.sig")) { throw 'Refusing to install: this release is not signed.' }
    [IO.File]::WriteAllText($signers, "veylo ssh-ed25519 $listKey`n")
    $code = & $run "-Y verify -f `"$signers`" -I veylo -n veylo-release -s `"$List.sig`""
    if ($code -ne 0) { throw "Refusing to install: this release's signature is not Veylo's." }
}

if ($env:VEYLO_ZIP) {
    $label = 'from ' + (Split-Path -Leaf $env:VEYLO_ZIP)
    $baseUrl = $null
} else {
    # Resolve the latest release tag via redirect (avoids GitHub's 60 req/hr unauthenticated API cap
    # and ensures both the archive and SHA256SUMS.txt come from the exact same tag).
    $latestUrl = "https://github.com/$repo/releases/latest"
    $req = [Net.HttpWebRequest]::Create($latestUrl)
    $req.UserAgent = 'veylo-installer'
    $req.AllowAutoRedirect = $true
    $resp = $req.GetResponse()
    try {
        $finalUri = $resp.ResponseUri.AbsoluteUri
    } finally {
        $resp.Close()
    }
    if ($finalUri -match '/releases/tag/([^/?#]+)') {
        $label = $Matches[1]
        $baseUrl = "https://github.com/$repo/releases/download/$label"
    } else {
        $label = 'latest'
        $baseUrl = "https://github.com/$repo/releases/latest/download"
    }
}
Write-Host "Installing Veylo $label..."

$work = Join-Path ([IO.Path]::GetTempPath()) ("veylo-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $work | Out-Null
try {
    $zip = Join-Path $work $assetName
    if ($env:VEYLO_ZIP) {
        if (-not (Test-Path -PathType Leaf $env:VEYLO_ZIP)) { throw "No such file: $env:VEYLO_ZIP" }
        Copy-Item -Force $env:VEYLO_ZIP $zip
        $localSums = Join-Path (Split-Path -Parent (Resolve-Path $env:VEYLO_ZIP).Path) 'SHA256SUMS.txt'
        if (Test-Path $localSums) {
            $leaf = Split-Path -Leaf $env:VEYLO_ZIP
            foreach ($line in ([IO.File]::ReadAllText($localSums) -split "`r?`n")) {
                $parts = $line.Trim() -split '\s+'
                if ($parts.Length -ge 2 -and $parts[1].TrimStart('*') -eq $leaf) {
                    if ((Get-FileHash -Algorithm SHA256 -Path $zip).Hash.ToLowerInvariant() -ne $parts[0].ToLowerInvariant()) {
                        throw "Refusing to install: SHA-256 verification failed for $leaf."
                    }
                }
            }
        }
    } else {
        # Saved and read back as text: PowerShell hands a download served as application/octet-stream
        # (GitHub's release assets) back as bytes, where no line would ever match.
        $sumsFile = Join-Path $work 'SHA256SUMS.txt'
        try {
            Invoke-WebRequest -UseBasicParsing -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsFile
        } catch {
            throw "Refusing to install: couldn't download SHA256SUMS.txt to verify the release."
        }
        # (0.25.1 is the last release from before the list was signed.)
        if ($label -ne 'v0.25.1') {
            try { Invoke-WebRequest -UseBasicParsing -Uri "$baseUrl/SHA256SUMS.txt.sig" -OutFile "$sumsFile.sig" } catch {}
            Test-ListSignature $sumsFile
        }
        $sumsText = [IO.File]::ReadAllText($sumsFile)
        $expected = $null
        foreach ($line in ($sumsText -split "`r?`n")) {
            $parts = $line.Trim() -split '\s+'
            if ($parts.Length -ge 2 -and $parts[1].TrimStart('*') -eq $assetName) {
                $expected = $parts[0].ToLowerInvariant()
                break
            }
        }
        if (-not $expected) { throw "Refusing to install: $assetName checksum not found in SHA256SUMS.txt." }
        try {
            Invoke-WebRequest -UseBasicParsing -Uri "$baseUrl/$assetName" -OutFile $zip
        } catch {
            throw "The latest Veylo release has no Windows download yet."
        }
        $actual = (Get-FileHash -Algorithm SHA256 -Path $zip).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "Refusing to install: SHA-256 verification failed for $assetName."
        }
    }

    # Unpack into a sibling staging folder first, then swap atomically with rollback so a locked
    # file or interrupted extract never leaves a half-mixed install or stale DLLs.
    $parent = Split-Path -Parent $dest
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    $staging = "$dest.new.$PID"
    $backup = "$dest.old.$PID"
    if (Test-Path $staging) { Remove-Item -Recurse -Force $staging }
    Expand-Archive -Force -Path $zip -DestinationPath $staging
    # veylo-dx.exe is what every shortcut and the in-app updater start; .veylo-bundle marks an
    # installed copy, without which Veylo would never offer an update again.
    if (-not (Test-Path (Join-Path $staging 'veylo-dx.exe')) -or -not (Test-Path (Join-Path $staging '.veylo-bundle'))) {
        Remove-Item -Recurse -Force $staging -ErrorAction SilentlyContinue
        throw "The download isn't a valid Veylo Windows bundle."
    }

    # A running Veylo from this folder holds its files: close it and wait up to 15 s for exit.
    $running = @(Get-Process veylo-dx -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe })
    if ($running.Count -gt 0) {
        $running | Stop-Process -Force -ErrorAction SilentlyContinue
        $running | Wait-Process -Timeout 15 -ErrorAction SilentlyContinue
    }

    $movedOld = $false
    try {
        if (Test-Path $dest) {
            Move-Item -Path $dest -Destination $backup -Force
            $movedOld = $true
        }
        Move-Item -Path $staging -Destination $dest -Force
    } catch {
        if ($movedOld -and -not (Test-Path $dest) -and (Test-Path $backup)) {
            Move-Item -Path $backup -Destination $dest -Force -ErrorAction SilentlyContinue
        }
        if (Test-Path $staging) {
            Remove-Item -Recurse -Force $staging -ErrorAction SilentlyContinue
        }
        throw "Failed to install Veylo into ${dest}: $($_.Exception.Message)"
    }
    if (Test-Path $backup) {
        Remove-Item -Recurse -Force $backup -ErrorAction SilentlyContinue
    }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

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
