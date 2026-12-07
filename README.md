# YouRandy

YouRandy is a Windows 11 x64 music player. Paste one YouTube playlist link or ID per line and import the selected playlists. Choose and order any opening tracks, then select **Shuffle**. The remaining tracks are shuffled with a preference for songs heard less often.

Select **Saved links** to see names and track counts from the last successful import. Choose a playlist to add its link to the input box. Edit the list and select **Import** when ready. Each playlist row shows its import progress and lets you cancel or retry.

Select **+** on a track to add it to the **Opening** tab, where you can reorder or remove it. Click a track in **Up next** to play it from the beginning, including in filtered search results. In a narrow window, **Up next** is a tab beside **Opening**. Click a heart beside a track or the current title to add it to **Favourites**. Click the heart again to remove it. Select the Favourites playlist and choose **Shuffle** to listen to it.

Click the progress slider to seek to that point. Hold and drag to preview the time, then release to seek. Seeking is available when the stream supports it and the track length is known. An unknown length appears as `--:--`. **Open on YouTube** opens the current video in your default browser. Click or drag the volume slider to set the level from 0% to 100%. YouRandy remembers the setting across launches.

Close the window to listen in the background. Use the tray icon or launch YouRandy again to reopen the player. **Exit** in the tray menu, or **Exit YouRandy** in the title-bar menu (Alt+Space), saves the session and quits. On the next launch, **Resume last session** restores the saved queue and position.

Information messages disappear after 4 seconds. Errors stay until you dismiss them or the problem is solved.

| List | Keys for the focused row |
| --- | --- |
| Playlists | Space or Enter selects, Delete cancels an import, F5 retries it |
| Tracks | Enter adds to Opening, H toggles the favourite |
| Opening | Alt+Up and Alt+Down reorder, Delete removes |
| Up next | Enter plays, H toggles the favourite |

**Upgrading from v0.2 is one-way.** The first launch upgrades the database in `%LOCALAPPDATA%\YouRandy` to schema version 5. To keep the option of returning to v0.2 with your current queue and listening history, exit YouRandy and back up that folder before launching this build. Version 0.2 cannot open an upgraded database.

YouTube playlists must be accessible while signed out. Source availability and format access can vary by recording. Embedded sponsorships remain audible. Spotify integration is currently disabled.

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
