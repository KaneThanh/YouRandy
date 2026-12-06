# YouRandy

YouRandy is a Windows 11 x64 music player. Paste one YouTube playlist link or ID per line and import the selected playlists. Choose and order any opening tracks, then select **New Shuffle**. The remaining tracks are shuffled with a preference for songs heard less often.

Select **Saved links** to see names and track counts from the last successful import. Choose a playlist to add its link to the input box. Edit the list and select **Import playlists** when ready.

Click a track in **Play queue** to play it from the beginning. This also works in filtered search results. The volume slider controls YouRandy from 0% to 100% and remembers your setting across launches.

Close the window to listen in the background. Use the tray icon or launch YouRandy again to reopen the player. **Exit** saves the session and quits. On the next launch, **Resume** restores the saved queue and position. The local database lives under `%LOCALAPPDATA%\YouRandy`.

YouTube playlists must be accessible while signed out. Source availability and format access can vary by recording. Embedded sponsorships remain audible.

## Run a local Windows build

Use the x64 Rust MSVC toolchain and Windows SDK. Place the tested x64 runtime files in one directory with their notices.

| Runtime file | Tested version | Notice under `notices/` |
| --- | --- | --- |
| `libmpv-2.dll` | 0.42.0 LGPL distribution | `libmpv-LGPL.txt` |
| `yt-dlp.exe` | 2026.11.23 standalone x64 | `yt-dlp-LICENSE.txt`, `standalone-GPL-3.0.txt` |
| `deno.exe` | 2.9.8 x64 | `deno-LICENSE.md` |

```powershell
cargo test --locked --all-targets
.\scripts\package.ps1 -RuntimeDir .\target\runtime-input -OutDir .\target\package
.\target\package\yourandy.exe
```

The packaging script verifies the tested binary checksums and writes a new output directory. See the [runtime notices](scripts/runtime-notices.md) for release limitations.

## Spotify playlist import

Set `YOURANDY_SPOTIFY_CLIENT_ID` to your registered public client ID before launching. For a fixed registered loopback callback port, set `YOURANDY_SPOTIFY_CALLBACK_PORT` to that port. Select **Connect Spotify** and complete authorization in the browser. Playlist access depends on the account and app registration. The distributed configuration keeps Spotify-to-YouTube playback disabled pending permission for that integration.
