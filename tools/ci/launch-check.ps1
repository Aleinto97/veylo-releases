# Launch check for the INSTALLED native app on Windows (CI): start it on a fresh temporary store,
# require it alive after -Seconds with no panic and none of the start errors, then keep a
# screenshot that must show a picture. It also reports which renderer the app got (VEYLO_PROFILE
# prints "Veylo profile WGPU <api> <adapter>" or "Veylo profile GL <vendor> <renderer>").
#
#   pwsh tools/ci/launch-check.ps1 -Exe <veylo-dx.exe> -Shot <screenshot.png> [-Seconds 30] [-AppArgs ...]
#
# Exit codes: 0 passed; 2 no renderer could open a window (neither Direct3D 12 nor OpenGL: the
# caller may retry with test-only Mesa llvmpipe beside the exe); 1 any other failure.
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Shot,
    [int]$Seconds = 30,
    [string[]]$AppArgs = @(),
    # With the colour-bar clip as -AppArgs: 5 % of the screen must be strongly coloured, i.e.
    # the video really reached the screen (the picture test).
    [switch]$RequireVideo
)
$ErrorActionPreference = 'Stop'
$data = Join-Path ([IO.Path]::GetTempPath()) ("veylo-launch-" + [guid]::NewGuid())
$shotPath = [IO.Path]::GetFullPath($Shot)
New-Item -ItemType Directory -Force -Path $data, (Split-Path -Parent $shotPath) | Out-Null
$log = [IO.Path]::ChangeExtension($shotPath, '.log')
$errLog = [IO.Path]::ChangeExtension($shotPath, '.err.log')
$panic = Join-Path $data 'last-panic.txt'
$env:VEYLO_DX_DATA = $data
$env:VEYLO_PROFILE = '1'
$env:RUST_BACKTRACE = '1'
# A start failure must end the process (exit 2), not wait behind a message box nobody clicks.
$env:VEYLO_NO_DIALOG = '1'

function Show-Output {
    foreach ($f in @($errLog, $log)) { if (Test-Path $f) { Write-Host "--- $f"; Get-Content $f -Tail 60 } }
    if (Test-Path $panic) { Write-Host '--- last-panic.txt'; Get-Content $panic }
}
function GL-Line {
    if (Test-Path $errLog) { (Select-String -Path $errLog -Pattern 'Veylo profile (GL|WGPU) ' | Select-Object -First 1).Line }
}
function No-GL {
    # The window never got a GL context: eframe's own error, or an exit without a panic.
    if (Test-Path $errLog) {
        if (Select-String -Path $errLog -SimpleMatch -Quiet -Pattern 'Could not create the native GPU window') { return $true }
        if (Select-String -Path $errLog -Quiet -Pattern '(?i)(glutin|opengl|wgl|egl|NoAvailablePixelFormat|GL version|wgpu|adapter)') { return $true }
    }
    return $false
}

$startArgs = @{ FilePath = $Exe; PassThru = $true; RedirectStandardError = $errLog; RedirectStandardOutput = $log }
if ($AppArgs.Count -gt 0) { $startArgs.ArgumentList = $AppArgs }
$script:code = 0
function Invoke-Check {
$process = Start-Process @startArgs
try {
    for ($t = 1; $t -le $Seconds; $t++) {
        Start-Sleep -Seconds 1
        if (Test-Path $panic) {
            Show-Output
            if (Select-String -Path $panic -Quiet -Pattern '(?i)(glow|opengl|shader|glsl|wgl|egl|glutin|gl version|wgpu)') {
                Write-Host "::warning::Veylo panicked in its OpenGL setup after ${t}s. $(GL-Line)"
                $script:code = 2
            } else {
                Write-Host "::error::Veylo panicked after ${t}s"
                $script:code = 1
            }
            return
        }
        if ($process.HasExited) {
            Show-Output
            if (No-GL) {
                Write-Host "::warning::Veylo could not open an OpenGL window after ${t}s (exit $($process.ExitCode)). $(GL-Line)"
                $script:code = 2
            } else {
                Write-Host "::error::Veylo exited (code $($process.ExitCode)) after ${t}s"
                $script:code = 1
            }
            return
        }
    }
    foreach ($bad in @('panicked', 'Could not open the Veylo store', 'Could not create the native GPU window')) {
        if ((Test-Path $errLog) -and (Select-String -Path $errLog -SimpleMatch -Quiet -Pattern $bad)) {
            Show-Output; Write-Host "::error::Veylo logged `"$bad`""; $script:code = 1; return
        }
    }
    $gl = GL-Line
    if ($gl) { Write-Host $gl } else { Write-Host '(no renderer line in the output: VEYLO_PROFILE printed nothing)' }

    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $screen = [System.Windows.Forms.SystemInformation]::VirtualScreen
    $bitmap = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.CopyFromScreen($screen.Left, $screen.Top, 0, 0, $bitmap.Size)
    $bitmap.Save($shotPath, [System.Drawing.Imaging.ImageFormat]::Png)
    # A picture, not a black or flat screen: enough distinct colours and some brightness.
    $colours = @{}; $sum = 0.0; $n = 0; $saturated = 0
    for ($x = 0; $x -lt $bitmap.Width; $x += 8) {
        for ($y = 0; $y -lt $bitmap.Height; $y += 8) {
            $p = $bitmap.GetPixel($x, $y)
            $colours[(($p.R -shr 3) -shl 10) -bor (($p.G -shr 3) -shl 5) -bor ($p.B -shr 3)] = 1
            $sum += (0.2126 * $p.R + 0.7152 * $p.G + 0.0722 * $p.B) / 255; $n++
            $hi = [math]::Max($p.R, [math]::Max($p.G, $p.B)); $lo = [math]::Min($p.R, [math]::Min($p.G, $p.B))
            if ($hi - $lo -gt 100) { $saturated++ }
        }
    }
    $graphics.Dispose(); $bitmap.Dispose()
    $mean = [math]::Round($sum / $n, 4)
    $share = [math]::Round($saturated / $n, 4)
    Write-Host "Screenshot $Shot : $($colours.Count) colours, mean brightness $mean, strongly coloured $share"
    if ($colours.Count -lt 8 -or $mean -lt 0.02) {
        Show-Output; Write-Host '::error::The screenshot shows no picture (black or one flat colour)'; $script:code = 1; return
    }
    if ($RequireVideo -and $share -lt 0.05) {
        Show-Output; Write-Host '::error::The screenshot shows no video picture (the colour bars are not on screen)'; $script:code = 1; return
    }
    Write-Host "Veylo ran for $Seconds s."
} finally {
    if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
    Remove-Item -Recurse -Force $data -ErrorAction SilentlyContinue
}
}
Invoke-Check
exit $script:code
