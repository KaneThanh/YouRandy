# Windows runtime

The package manifest identifies each tested runtime binary by SHA-256. The accompanying notices cover the upstream projects. A public distributor must also account for the libraries compiled into those binaries and satisfy the corresponding source and notice obligations. Public redistribution clearance is pending.

- The Windows libmpv 0.42.0 DLL comes from the mpv LGPL build. Audio playback uses the DLL in-process. [mpv releases](https://github.com/mpv-player/mpv/releases)
- The Windows yt-dlp 2026.11.23 standalone executable includes yt-dlp-ejs. The upstream source uses the Unlicense. The PyInstaller executable includes other licensed code and upstream distributes the bundled executable under GPLv3+. [yt-dlp licensing](https://github.com/yt-dlp/yt-dlp#license)
- Deno 2.9.8 provides the JavaScript runtime and includes third-party components such as V8. [Deno license](https://github.com/denoland/deno/blob/v2.9.8/LICENSE.md)

The `spotify-public` folder reads public Spotify playlists and albums. Its `runtime.json` lists each input by SHA-256.

- CPython 3.12.10 embeddable package, with `packages` added to `python312._pth`. Its terms and third-party notices are in `spotify-public/LICENSE.txt`. [Python licenses](https://docs.python.org/3.12/license.html)
- SpotAPI 2.1.3 is GPLv3 and ships as Python source. Its license is under `spotify-public/packages/spotapi-2.1.3.dist-info`. [SpotAPI](https://pypi.org/project/spotapi/2.1.3/)
- wreq 0.12.3 is Apache-2.0. Its license and component list are under `spotify-public/packages/wreq-0.12.3.dist-info`. [wreq](https://pypi.org/project/wreq/0.12.3/)
- `msvcp140.dll` and the `vcruntime140` files are Microsoft Visual C++ runtime files.

YouRandy is not affiliated with Spotify or YouTube. Use playback sources for which you have permission. [Spotify Developer Policy, section III](https://developer.spotify.com/policy)
