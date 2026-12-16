param(
    [Parameter(Mandatory = $true)][string]$Dolphin,
    [string]$Image = "$PSScriptRoot/dist/apps/pumpkin/boot.dol",
    [string]$UserDir,
    [switch]$Capture,
    [switch]$Verify,
    [string]$Bot
)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Dolphin).Path
$boot = (Resolve-Path -LiteralPath $Image).Path
if ($Bot) {
    $Bot = (Resolve-Path -LiteralPath $Bot).Path
    $Verify = $true
}
if (!$UserDir) {
    $UserDir = if ($Verify) {
        Join-Path $PSScriptRoot ('target/test-' + (Get-Date -Format yyyyMMdd-HHmmss))
    } else {
        Join-Path $PSScriptRoot 'target/dolphin'
    }
}
$profilePath = [IO.Path]::GetFullPath($UserDir)
$config = Join-Path $profilePath 'Config'
New-Item -ItemType Directory -Path $config -Force | Out-Null
$ini = Join-Path $config 'Dolphin.ini'
if (!(Test-Path -LiteralPath $ini)) {
    @"
[Analytics]
Enabled = False
PermissionAsked = True
[Interface]
ConfirmStop = False
[Core]
WiiSDCard = True
WiiSDCardEnableFolderSync = False
[General]
WiiSDCardPath = $profilePath\WiiSD.raw
[AutoUpdate]
UpdateTrack =
"@ | Set-Content -LiteralPath $ini -Encoding utf8
}
$log = Join-Path $config 'Logger.ini'
if (!(Test-Path -LiteralPath $log)) {
    @'
[Options]
WriteToFile = True
WriteToConsole = False
Verbosity = 4
[Logs]
BOOT = True
CORE = True
OSREPORT = True
OSREPORT_HLE = True
Video = True
VI = True
PowerPC = True
MI = True
MASTER = True
'@ | Set-Content -LiteralPath $log -Encoding utf8
}
function Start-PumpkinDolphin([bool]$DumpFrames) {
    $arguments = @('-b', '-u', ('"{0}"' -f $profilePath), '-e', ('"{0}"' -f $boot))
    if ($DumpFrames) {
        $arguments += @('-C', 'Dolphin.Movie.DumpFrames=True',
                        '-C', 'Dolphin.Movie.DumpFramesSilent=True',
                        '-C', 'Graphics.Settings.DumpFramesAsImages=True',
                        '-C', 'Graphics.Hacks.SkipDuplicateXFBs=False')
    }
    $emulator = Start-Process -FilePath $exe -ArgumentList $arguments -PassThru
    Write-Host "Dolphin PID $($emulator.Id) using $profilePath"
    return $emulator
}

if (!$Verify) {
    $null = Start-PumpkinDolphin $Capture.IsPresent
    return
}

# These checks use the normal display window. Closing it requests a Wii power
# event, allowing Pumpkin to finish its save before Dolphin releases the SD.
$card = Join-Path $profilePath 'WiiSD.raw'
$first = Join-Path $profilePath 'first.json'
foreach ($pass in 1, 2) {
    $started = Get-Date
    $emulator = Start-PumpkinDolphin ($pass -eq 1)
    try {
        $timer = [Diagnostics.Stopwatch]::StartNew()
        do {
            if ($emulator.HasExited) { throw 'Dolphin exited before opening the Java port.' }
            if ($timer.Elapsed.TotalSeconds -gt 45) { throw 'Dolphin did not open 127.0.0.1:25565.' }
            Start-Sleep -Milliseconds 500
            $listener = Get-NetTCPConnection -State Listen -OwningProcess $emulator.Id -LocalPort 25565 -LocalAddress 127.0.0.1 -ErrorAction SilentlyContinue
        } until ($listener)
        python "$PSScriptRoot/ping.py"
        if ($LASTEXITCODE) { throw 'Java status or pong check failed.' }
        if ($Bot) {
            if ($pass -eq 1) { & $Bot --keep-alive } else { & $Bot }
            if ($LASTEXITCODE) { throw 'Headless player test failed.' }
            # Closing the TCP socket precedes Pumpkin's player save. Wait for
            # the server to unregister the player before requesting power-off.
            python "$PSScriptRoot/ping.py" --wait-empty
            if ($LASTEXITCODE) { throw 'Player disconnect did not complete.' }
        } else {
            Start-Sleep -Seconds 2
        }
    } finally {
        if (!$emulator.HasExited) {
            $null = $emulator.CloseMainWindow()
            if (!$emulator.WaitForExit(60000)) {
                throw "Dolphin PID $($emulator.Id) did not stop cleanly. The SD image may still be open."
            }
        }
    }
    if ($emulator.ExitCode) { throw "Dolphin exited with code $($emulator.ExitCode)." }
    $checks = @('--verify', '--report', $first)
    if ($pass -eq 2) {
        $checks = @('--verify', '--previous', $first, '--report', "$profilePath/second.json")
    }
    if ($Bot) { $checks += '--player' }
    python "$PSScriptRoot/verify_sd.py" $card @checks
    if ($LASTEXITCODE) { throw "Boot $pass or its SD save failed." }
    if ($pass -eq 1) {
        $frame = Get-ChildItem -LiteralPath "$profilePath/Dump/Frames" -Filter 'framedump_*.png' |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if (!$frame -or $frame.LastWriteTime -lt $started) {
            throw 'Dolphin did not produce a new console capture.'
        }
        Write-Host "Console capture saved to $($frame.FullName)"
    }
}
if ($Bot) { Write-Host 'Verified player login, terrain packets and saved player data on both boots.' }
Write-Host 'Verified two Dolphin boots, Java status and pong, world reload and clean SD saves.'
