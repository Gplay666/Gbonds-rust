param(
    [Parameter(Mandatory = $true)]
    [string]$Shortcut
)

# Windows has no supported API for pinning an unpackaged application to the
# taskbar. Older builds expose the "taskbarpin" shell verb; Windows 10 and 11
# often ignore it. The installer treats a non-zero exit code as "ask the user
# to pin it manually", so this script never fails the installation.

$ErrorActionPreference = "Stop"

try {
    if (-not (Test-Path -LiteralPath $Shortcut)) { exit 2 }

    $shell = New-Object -ComObject Shell.Application
    $folderPath = Split-Path -Parent $Shortcut
    $fileName = Split-Path -Leaf $Shortcut
    $folder = $shell.Namespace($folderPath)
    if ($null -eq $folder) { exit 3 }

    $item = $folder.ParseName($fileName)
    if ($null -eq $item) { exit 4 }

    $item.InvokeVerb("taskbarpin")
    Start-Sleep -Milliseconds 900

    $pinned = Join-Path $env:APPDATA "Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"
    if (Test-Path -LiteralPath (Join-Path $pinned $fileName)) { exit 0 }
    exit 1
}
catch {
    exit 1
}
