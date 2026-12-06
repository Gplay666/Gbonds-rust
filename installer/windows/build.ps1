# Builds the Windows installer on Windows.
#
# Requirements: Rust (MSVC toolchain), NSIS 3, 7-Zip, PowerShell 5.1 or newer.
# Run from anywhere:
#   powershell -ExecutionPolicy Bypass -File installer\windows\build.ps1

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$Dist = Join-Path $Root "dist\windows"
$Cache = Join-Path $Dist "cache"
$Stage = Join-Path $Dist "stage"

$CargoMetadata = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
$Version = $CargoMetadata.packages[0].version
$BaseVersion = $Version.Split("-")[0]
$Parts = $BaseVersion.Split(".")
$ViVersion = "$($Parts[0]).$($Parts[1]).$($Parts[2]).0"
$OutFile = Join-Path $Dist "gbonds-$Version-setup.exe"

$MpvUrl = "https://github.com/shinchiro/mpv-winbuild-cmake/releases/download/20261204/mpv-x86_64-20261204-git-97f1d50712.7z"
$MpvSha256 = "6c80424a11a5efd1f08b2a444af4111eec2d480ee5eef0992c2103d5058a9325"
$FfmpegUrl = "https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.1-essentials_build.zip"
$FfmpegSha256 = "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd"

function Get-CheckedFile {
    param(
        [Parameter(Mandatory = $true)][string]$Url,
        [Parameter(Mandatory = $true)][string]$Sha256,
        [Parameter(Mandatory = $true)][string]$Path
    )

    if (-not (Test-Path -LiteralPath $Path)) {
        Write-Host "Downloading $(Split-Path -Leaf $Path)"
        Invoke-WebRequest -Uri $Url -OutFile "$Path.part" -UseBasicParsing
        Move-Item -LiteralPath "$Path.part" -Destination $Path
    }

    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $Sha256.ToLowerInvariant()) {
        throw "Checksum mismatch for $Path"
    }
}

function Find-Program {
    param([string[]]$Names, [string[]]$Candidates)

    foreach ($name in $Names) {
        $command = Get-Command $name -ErrorAction SilentlyContinue
        if ($command) { return $command.Source }
    }
    foreach ($candidate in $Candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate)) { return $candidate }
    }
    return $null
}

$SevenZipCandidates = @()
$MakensisCandidates = @()
foreach ($base in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
    if ($base) {
        $SevenZipCandidates += Join-Path $base "7-Zip\7z.exe"
        $MakensisCandidates += Join-Path $base "NSIS\makensis.exe"
    }
}

$SevenZip = Find-Program @("7z", "7za") $SevenZipCandidates
if (-not $SevenZip) { throw "7-Zip was not found. Install it and try again." }

$Makensis = Find-Program @("makensis") $MakensisCandidates
if (-not $Makensis) { throw "NSIS was not found. Install NSIS 3 and try again." }

New-Item -ItemType Directory -Force -Path $Cache, $Stage, (Join-Path $Stage "licenses") | Out-Null
Get-CheckedFile -Url $MpvUrl -Sha256 $MpvSha256 -Path (Join-Path $Cache "mpv.7z")
Get-CheckedFile -Url $FfmpegUrl -Sha256 $FfmpegSha256 -Path (Join-Path $Cache "ffmpeg.zip")

Write-Host "Building gbonds $Version"
$PreviousRustFlags = $env:RUSTFLAGS
$env:RUSTFLAGS = "$PreviousRustFlags -C target-feature=+crt-static".Trim()
try {
    cargo build --manifest-path (Join-Path $Root "Cargo.toml") --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}
finally {
    $env:RUSTFLAGS = $PreviousRustFlags
}

$Exe = Join-Path $Root "target\release\gbonds.exe"
if (-not (Test-Path -LiteralPath $Exe)) { throw "gbonds.exe was not built" }

Remove-Item -LiteralPath $Stage -Recurse -Force
New-Item -ItemType Directory -Force -Path $Stage, (Join-Path $Stage "licenses") | Out-Null
Copy-Item -LiteralPath $Exe -Destination (Join-Path $Stage "gbonds.exe")

& $SevenZip e -y "-o$Stage" (Join-Path $Cache "mpv.7z") mpv.exe d3dcompiler_43.dll | Out-Null
if ($LASTEXITCODE -ne 0) { throw "Cannot extract mpv" }

$FfmpegTemp = Join-Path $Cache "ffmpeg-extract"
Remove-Item -LiteralPath $FfmpegTemp -Recurse -Force -ErrorAction SilentlyContinue
Expand-Archive -LiteralPath (Join-Path $Cache "ffmpeg.zip") -DestinationPath $FfmpegTemp -Force
$FfmpegRoot = Get-ChildItem -LiteralPath $FfmpegTemp -Directory | Select-Object -First 1
Copy-Item -LiteralPath (Join-Path $FfmpegRoot.FullName "bin\ffmpeg.exe") -Destination $Stage
Copy-Item -LiteralPath (Join-Path $FfmpegRoot.FullName "bin\ffprobe.exe") -Destination $Stage
Copy-Item -LiteralPath (Join-Path $FfmpegRoot.FullName "LICENSE") -Destination (Join-Path $Stage "licenses\FFmpeg-LICENSE.txt")

Copy-Item -LiteralPath (Join-Path $PSScriptRoot "gbonds.ico") -Destination $Stage
Copy-Item -LiteralPath (Join-Path $PSScriptRoot "pin-taskbar.ps1") -Destination $Stage
Copy-Item -LiteralPath (Join-Path $PSScriptRoot "THIRD-PARTY.md") -Destination $Stage
Copy-Item -LiteralPath (Join-Path $Root "LICENSE") -Destination $Stage
Copy-Item -Path (Join-Path $PSScriptRoot "licenses\*.txt") -Destination (Join-Path $Stage "licenses")
Remove-Item -LiteralPath $FfmpegTemp -Recurse -Force -ErrorAction SilentlyContinue

Write-Host "Building installer $OutFile"
& $Makensis -V2 "-DVERSION=$Version" "-DVI_VERSION=$ViVersion" "-DSTAGE_DIR=$Stage" "-DOUTFILE=$OutFile" (Join-Path $PSScriptRoot "gbonds.nsi")
if ($LASTEXITCODE -ne 0) { throw "makensis failed" }

Get-Item -LiteralPath $OutFile | Format-List FullName, Length
