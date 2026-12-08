# Gbonds - Rust

Terminal music player for a local music library. It scans folders, analyzes
audio, builds a similarity graph, and plays tracks through mpv.

## Install

Requirements:

- Rust 1.88 or newer
- ffmpeg and ffprobe in PATH
- mpv in PATH, with JSON IPC support

Local install:

```sh
make install
```

This builds the release binary and copies it to `~/.local/bin/gbonds`. That
directory is normally in `PATH`. If `gbonds` is not found after installing,
add it to your shell profile:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

To install somewhere else:

```sh
sudo make install PREFIX=/usr/local
```

Other make targets: `build`, `test`, `fmt`, `fmt-check`, `check`, `uninstall`,
`clean`.

You can also install with Cargo:

```sh
cargo install --path . --locked
```

Cargo puts the binary in `~/.cargo/bin`.

Linux is tested. macOS uses the same Unix socket transport. Windows playback
uses overlapped named-pipe IPC, a kill-on-close Job Object so mpv always stops
with the player, and keeps its cache in `%APPDATA%\gbonds`. The installer,
bundled tools, scanning, playback, and the WASAPI loopback equalizer have been
exercised under Wine and cross-compiled for Windows; please report anything
that still misbehaves on physical Windows hardware. Set
`GBONDS_PLAYER_LOG=1` to write playback/MPV and WASAPI diagnostics to
`%TEMP%\gbonds-player.log` and `%TEMP%\gbonds-spectrum.log`.

mpv is tied to the player process: on Linux a parent-death signal stops it if
gbonds is killed, and on Windows a kill-on-close Job Object does the same.

On Windows, run `gbonds-<version>-setup.exe` on 64-bit Windows 10 or 11. The
installer is per-user and does not need administrator rights. It bundles mpv,
FFmpeg, and ffprobe, adds a Start Menu shortcut, offers a desktop shortcut, and
registers an uninstall entry in Settings > Apps. The taskbar shortcut is
optional: Windows does not provide a supported way to pin unpackaged apps
automatically, so the installer tries the shell verb and otherwise shows how to
pin it from the Start Menu.

Run a newer installer to update. Running the same version offers a reinstall.
Settings and cache stay in `%APPDATA%\gbonds`. The installer is unsigned, so
SmartScreen may show a warning.

To build the installer, see `installer/windows/README.md`.

## First run

```sh
gbonds
```

Press `A` (or `o`) to add a music folder. gbonds reads tags and filenames,
builds the similarity graph, and analyzes tracks in the background. Press `?`
to see all keys. Press `S` for settings: theme, frame rate, cover motion and
rendering, extra formats, folder watching, and music folders. The theme follows
the terminal background and can also be changed with `t` or `GBONDS_THEME`.
Album art appears in the details pane on wide terminals; `v` changes its motion
and `V` changes how it is drawn.

gbonds restores the previous session on launch: the last track, queue,
position, volume, shuffle/repeat modes, cover motion and rendering, and the
active view. Restored playback stays paused and does not start mpv until you
press `c` (or `p` on the restored queue item). Turn on **Extra formats** in
Settings to import mp4, mkv, webm, avi, mov and other containers when they
contain an audio stream; ffprobe still checks every file, so videos without
audio are skipped. Turning the option off and rescanning removes those tracks
from the cache.

When the terminal does not support Kitty, Sixel or iTerm2 graphics, gbonds
shows a startup warning and falls back to the configured ASCII/pixel cover
mode. HD support is detected automatically; there is no protocol setting to
configure.

## Data

gbonds stores its cache in `~/.local/share/gbonds` (or
`$XDG_DATA_HOME/gbonds`) on Linux and macOS, and in `%APPDATA%\gbonds` on
Windows:

```
library.json          format: tui-music-library, version 1
folders.json          format: tui-music-folders, version 1
playlists.json        format: tui-music-playlists, version 1
settings.json         format: tui-music-settings, version 1
session.json          format: gbonds-session, version 1
analysis_state.json   format: tui-music-analysis-state, version 1
analysis.log
gbonds.log
backups/              one dated copy per day of each JSON file
```

`gbonds.log` is plain text and records startup, commands, scans, playback
errors and panics (including a backtrace). Both text logs rotate at 2 MB and
keep three older copies. JSON stores are backed up once per day into
`backups/`; the newest 14 dated copies of each file are kept.

On the first launch with the default data directory, missing files are copied
from `~/.local/share/tui-music-recomendator`. The Python cache is not changed.
Later scans write only to the gbonds directory.

Delete `~/.local/share/gbonds` to start with an empty library. The JSON formats
and field names match the Python application, and unknown fields are
preserved.

Environment variables:

```
GBONDS_DATA_DIR        cache directory (default: $XDG_DATA_HOME/gbonds, %APPDATA%\gbonds on Windows)
GBONDS_LIBRARY         library.json path
GBONDS_FOLDERS         folders.json path
GBONDS_PLAYLISTS       playlists.json path
GBONDS_SETTINGS        settings.json path
GBONDS_SESSION         session.json path
GBONDS_ANALYSIS_STATE  analysis_state.json path
GBONDS_LOG             analysis.log path
GBONDS_APP_LOG         gbonds.log path
GBONDS_LOG_LEVEL       error, warn, info (default), or debug
GBONDS_THEME           auto, dark, or light
GBONDS_BACKGROUND      force dark or light detection
GBONDS_COVER           static, spin, or disc
GBONDS_COVER_RENDER    ascii, pixel, or hd
GBONDS_MPV_AO          mpv audio output (null for silence)
GBONDS_PLAYER_LOG      playback and WASAPI diagnostics; 1 writes %TEMP%\gbonds-*.log
GBONDS_EQ_DEVICE       equalizer monitor on PulseAudio/PipeWire (default: @DEFAULT_MONITOR@)
GBONDS_BACKEND         null disables playback
GBONDS_WATCH_INTERVAL  watcher poll interval in seconds
```

`TUI_MUSIC_*`, `TUI_BACKGROUND`, and `TUI_LIGHT` are still accepted.

## Command line

```
gbonds                    open the TUI
gbonds --status           show library and analysis status
gbonds --folders          show folders and playlists
gbonds --scan             import new or changed files, then exit
gbonds --analyze          re-analyze all tracks, then exit
gbonds --add-folder PATH  add a folder
gbonds --data-dir DIR     use another data directory
gbonds --library FILE     use another library.json
gbonds --theme MODE       auto, dark, or light
```

Run `gbonds --help` for all options.

## Keys

`Space` is `<leader>`. It opens a which-key menu where every listed key runs
exactly the same action as pressing it normally, so `<leader>q` is `q`.

```
j/k, up/down      move selection
Ctrl-d/Ctrl-u     page down/up
gg/G              top/bottom
h/l, Tab          change pane
1-4               switch view
f                 jump to playing track
A / o             add a music folder (tree picker)
Enter             track actions; opens a playlist
Space             leader menu
Space Space       fuzzy jump to a view or playlist
/                 search, n/N next/previous match
p                 play selection
c                 pause/resume
C                 stop playback
z                 cycle repeat
x                 toggle shuffle
v                 cover motion: static / spin / disc
V                 cover art: ascii / pixel / hd
S                 settings: theme, frame rate, cover, folders
qa                add selection to the queue
qd                remove selection in Queue
qc                clear the queue
qq                open Queue
qA                queue the visible list
aa                add selection to a playlist
ad                remove from the current playlist
an                create an empty playlist
aA                add the visible list to a playlist
r, R              similar tracks, radio
+/-               volume
M                 mute
:                 command line
?                 help
:q                quit
```

`Enter` on a track opens its action menu. Right-clicking a track opens the
same menu. The actions include play now, play next, add to queue, add to a
playlist, similar tracks, radio, track info and the relevant remove action.

`<leader><leader>` opens a fuzzy jump picker. Type to filter views, Queue,
Playlists and named playlists. Use the arrows or Tab to move the selection,
then `Enter` to jump.

The mouse wheel scrolls the list. Clicking a track selects it and
double-clicking plays it. Arrow keys move the selection and scroll the list
only when the selection reaches an edge.

## Album art

The details pane shows cover art above the track title when the terminal is at
least 100 columns wide. It follows the playing track; when playback is stopped
it falls back to the selection. Art comes from the track's embedded picture
first, then from `cover`, `folder`, `front`, or `album` image files next to the
track. On shorter windows the art shrinks, and the three analysis meters yield
their rows to the art while the rest of the metadata stays visible.

`v` cycles static, spin, and disc motion. `V` cycles ASCII, half-block pixel,
and HD rendering. `:cover MODE` sets one directly, and `GBONDS_COVER` plus
`GBONDS_COVER_RENDER` set the startup values. HD uses Kitty, Sixel, or iTerm2
graphics and falls back to half blocks when the terminal does not support them.

Covers are decoded on a background thread and kept in memory. No image files
are written to the cache.

A compact equalizer sits at the bottom of the details pane. On Linux it reads
the live playback signal from the PulseAudio or PipeWire monitor source; on
Windows it captures the default playback device with a WASAPI loopback stream.
Both are the same signal cava visualizes. The bars use the active theme colors,
animate during playback, and return to a quiet baseline when playback pauses or
stops. Set `GBONDS_EQ_DEVICE` to capture a different PulseAudio/PipeWire
monitor; on Linux this requires `parec` from the PulseAudio utilities. The
metadata and meters keep their space; the equalizer hides on windows that are
too short.

## Settings

Press `S`, `:s`, or `:settings` to open the settings menu. It changes the
theme, cover motion and rendering, extra formats, folder watching, and the
animation frame rate. Music folders can be added, removed, or rescanned there. Each folder row
shows `[d] remove`: select the row and press `d` to remove the folder from the
cache. The files on disk are never touched.

Adding a folder (press `a` or `A` in Settings, or `A`/`o` from any view)
opens a picker with a path field and a filesystem tree. Type a path and press
`Tab` to complete it against the folders on disk; a second `Tab` walks into the
unique match or extends the common prefix. `Enter` adds the highlighted folder,
`j`/`k` move, `l`/`h` expand and collapse, `i` (or `/`) returns to the path
field, and `BackTab` leaves the path field for the tree. Hidden folders are
skipped. `~` expands to the home directory; on Windows the tree also lists the
available drives.

Frame-rate modes are `5`, `10`, `20`, `30`, and `60` fps. Lower modes redraw
less often and also slow the cover rotation, so they use proportionally fewer
resources. The default is `20 fps`. Theme and frame rate are saved in
`settings.json` and restored on the next launch.

gbonds exits only with `:q` or by closing the terminal window. There is no
single-key quit.

Full key map: `?` in the app.

All single-letter shortcuts also work with the Russian ЙЦУКЕН layout: the
key's physical position is translated to the QWERTY shortcut. Text fields
(search, commands, playlist names and the folder path) keep the characters you
type.

## Commands

Type `:` to open the command line. `Tab` completes commands.

```
:scan, :rescan          import new or changed files
:analyze, :analyze!     analyze missing tracks, re-analyze all
:stop                   pause the running scan or analysis; when idle, stop playback
:resume, :continue      continue a paused scan or paused playback
:cancel                 abort the scan/analysis after the current file
:formats on|off|toggle  play audio from mp4/mkv/webm and similar containers
:s, :settings           open the settings menu
:fps [MODE]             show or set 5, 10, 20, 30, or 60 fps
:theme [MODE]           cycle or set auto/dark/light
:sort FIELD             sort by id, title, artist, album, year, bpm, rating, duration
:filter TEXT, :clear    set or clear the library filter
:recs, :radio [N]       similar tracks, radio queue
:play [ID], :enqueue    play or queue a track
:playlist ...           add, play, rename, clear
:watch on|off|toggle    folder watcher
:cover [MODE]           show or set cover motion and rendering
:w, :wq                 save, save and keep running
:q                      quit
:reload                 reload the cache from disk
:help, :version         information
```

## How recommendations work

Each track is described by audio features: timbre/MFCC, chroma, tempo, key,
energy, spectral shape, and loudness. The analyzer links each track to its
closest neighbors and to tracks by the same artist or album.

For You follows this graph within two steps. `r` finds the nearest tracks in
feature space. `R` builds a randomized queue from the similarity pool. No
network requests are made.

## License

AGPL-3.0-or-later. See [LICENSE](LICENSE).
