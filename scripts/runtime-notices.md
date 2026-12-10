# Windows runtime for local testing

The package manifest identifies each tested runtime binary by SHA-256. The accompanying notices cover the upstream projects. A public distributor must also account for the libraries compiled into those binaries and satisfy the corresponding source and notice obligations. Public redistribution clearance is pending.

- The Windows libmpv 0.42.0 DLL comes from the mpv LGPL build. Audio playback uses the DLL in-process. [mpv releases](https://github.com/mpv-player/mpv/releases)
- The Windows yt-dlp 2026.11.23 standalone executable includes yt-dlp-ejs. The upstream source uses the Unlicense. The PyInstaller executable includes other licensed code and upstream distributes the bundled executable under GPLv3+. [yt-dlp licensing](https://github.com/yt-dlp/yt-dlp#license)
- Deno 2.9.8 provides the JavaScript runtime and includes third-party components such as V8. [Deno license](https://github.com/denoland/deno/blob/v2.9.8/LICENSE.md)

Use playback sources for which you have permission. Spotify public playlist metadata import is gated to a separate developer trial configuration. The standard package keeps Spotify public playlist import and Spotify-to-YouTube playback disabled. [Spotify Developer Policy, section III](https://developer.spotify.com/policy)
