# TEST ONLY: put Mesa's llvmpipe software OpenGL beside an installed Veylo on a Windows runner
# that has no GPU driver, so the launch check can show whether the app itself works when OpenGL
# 3.3 exists. Never part of a package: an app-local opengl32.dll would override users' real driver.
#
#   pwsh tools/ci/windows-mesa.ps1 -Dest <folder of the installed veylo-dx.exe>
#
# Takes the newest release of pal1000/mesa-dist-win (owner rule: newest releases), checks the
# archive against the SHA-256 GitHub recorded for it, and copies its x64 DLLs. Needs GH_TOKEN.
param([Parameter(Mandatory)][string]$Dest)
$ErrorActionPreference = 'Stop'
$release = gh api repos/pal1000/mesa-dist-win/releases/latest | ConvertFrom-Json
$asset = $release.assets | Where-Object { $_.name -match '^mesa3d-.*-release-msvc\.7z$' } | Select-Object -First 1
if (-not $asset) { throw "No mesa3d-*-release-msvc.7z in mesa-dist-win $($release.tag_name)" }
if (-not ($asset.digest -match '^sha256:([0-9a-f]{64})$')) { throw "GitHub gave no SHA-256 for $($asset.name): not using it" }
$want = $Matches[1]
$work = Join-Path $env:RUNNER_TEMP 'mesa'
New-Item -ItemType Directory -Force -Path $work | Out-Null
$archive = Join-Path $work $asset.name
Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $archive
$got = (Get-FileHash -Algorithm SHA256 $archive).Hash.ToLowerInvariant()
if ($got -ne $want) { throw "$($asset.name): SHA-256 $got, GitHub says $want" }
& 7z x -y "-o$work\x" $archive | Out-Null
if ($LASTEXITCODE -ne 0) { throw "7z could not unpack $($asset.name)" }
$dlls = Get-ChildItem (Join-Path $work 'x\x64') -Filter *.dll
if (-not ($dlls | Where-Object Name -eq 'opengl32.dll')) { throw "$($asset.name) has no x64\opengl32.dll" }
$dlls | Copy-Item -Destination $Dest -Force
Write-Host "Mesa $($release.tag_name) (sha256 $want) copied beside the installed app: $($dlls.Name -join ', ')"
"MESA_TAG=$($release.tag_name)" | Out-File -Append -Encoding utf8 $env:GITHUB_ENV
