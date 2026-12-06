# Windows installer

`gbonds.nsi` is an NSIS 3 installer. It produces a single setup executable that
installs Gbonds for the current user on 64-bit Windows 10 or 11, without
administrator rights. Native ARM64 is allowed because Windows 11 can emulate
x64; 32-bit Windows is refused because the bundled tools are x64 only.

The setup executable includes:

- `gbonds.exe`
- `mpv.exe` and its `d3dcompiler_43.dll`
- `ffmpeg.exe` and `ffprobe.exe`
- license and third-party notices
- Start Menu shortcut
- optional desktop shortcut
- optional taskbar pin attempt with a manual fallback
- uninstaller registered in Settings > Apps

Gbonds puts its own directory first in `PATH` at startup, so the bundled tools
work without changing the system `PATH`. Playback runs in the bundled `mpv.exe`
inside a Windows Job Object configured to kill on close, so closing the player,
the terminal tab, or the console window also stops playback.

The equalizer captures the default playback device through a WASAPI loopback
stream. No audio driver, virtual cable, or PulseAudio installation is needed.

## Version handling

The installer reads `DisplayVersion` from the per-user uninstall registry key.

- No existing install: normal installation.
- Installed version is older: offers an update and keeps user data.
- Installed version is the same: offers a reinstall.
- Installed version is newer: warns before a downgrade.

User settings and cache live in `%APPDATA%\gbonds` and are not touched by
updates.

## Build on Windows

Requirements:

- Rust with the MSVC toolchain
- NSIS 3
- 7-Zip
- PowerShell 5.1 or newer

```powershell
powershell -ExecutionPolicy Bypass -File installer\windows\build.ps1
```

The script builds `gbonds.exe` with a static C runtime, downloads pinned mpv
and FFmpeg builds, verifies their SHA-256 checksums, stages the files, and runs
`makensis`. The result is `dist\windows\gbonds-<version>-setup.exe`.

## Build on Linux or WSL

Requirements:

- `rustup target add x86_64-pc-windows-gnu`
- `x86_64-w64-mingw32-gcc`
- NSIS 3 (`makensis`)
- `7z`, `unzip`, `curl`

```sh
./installer/windows/build.sh
```

The result is in `dist/windows/`. The `dist/` directory is ignored by git.

## Signing

The setup executable is unsigned by default, so Windows SmartScreen may warn
about an unknown publisher. Sign both `gbonds.exe` and the final setup
executable with a code-signing certificate before publishing.
