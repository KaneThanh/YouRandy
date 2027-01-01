"""Emit a Spotify playlist or album as UTF-8 JSON Lines."""

import argparse
import asyncio
import json
import math
import re
import sys
import time
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from pathlib import Path

SPOTIFY_ID = re.compile(r"[A-Za-z0-9]{22}")
PAGE_SIZE = 100
MAX_U64 = (1 << 64) - 1


def emit(record, *, newline=True):
    sys.stdout.write(json.dumps(record, ensure_ascii=False) + ("\n" if newline else ""))
    sys.stdout.flush()


def item(position):
    track = 100 if position == 101 else position
    row = {
        "type": "item",
        "position": position,
        "kind": "track",
        "uri": f"spotify:track:track{track:017d}",
        "title": f"Bài thử {track}",
        "artists": ["Nghệ sĩ, A", "B"],
        "duration_ms": 12345,
    }
    if position == 49:
        row.update(kind="episode", uri="spotify:episode:sample", title="Tập thử",
                   artists=[], duration_ms=None)
    elif position == 50:
        row.update(kind="removed", uri=None, title=None, artists=[], duration_ms=None)
    return row


def replay(playlist_id, size, fault):
    if fault in ("private", "network", "rate_limited", "private_exit_error", "private_trailing"):
        kind = "private" if fault.startswith("private") else fault
        emit({"type": "error", "kind": kind,
              "retry_after": 10 if kind == "rate_limited" else None})
        if fault == "private_trailing":
            emit(item(1))
        return int(fault == "private_exit_error")

    revision = "fixture-initial"
    emit({
        "type": "header",
        "id": "X" * 22 if fault == "wrong_id" else playlist_id,
        "title": "Danh sách thử",
        "revision": "" if fault == "missing_revision" else revision,
        "total": size + (fault == "bad_total"),
    })
    if fault == "overlong":
        sys.stdout.write("x" * (64 * 1024 + 1))
        return 0

    for position in range(1, size + 1):
        if position == 101:
            if fault == "hang":
                time.sleep(30)
            elif fault == "short":
                return 0
            elif fault == "page_error":
                print("Fixture page could not be read.", file=sys.stderr)
                return 1
            elif fault == "truncated":
                sys.stdout.write('{"type":"item","position":')
                return 0
        emit(item(100 if position == 101 and fault == "bad_position" else position))

    if fault != "missing_end":
        emit({
            "type": "end",
            "id": playlist_id,
            "revision": "fixture-updated" if fault == "changed" else revision,
            "rows": size,
            "ended": fault != "not_ended",
        }, newline=fault != "unterminated_end")
    if fault == "after_end":
        emit(item(1))
    if fault == "hang_after_end":
        time.sleep(30)
    return int(fault == "exit_error")


class IncompletePlaylist(ValueError):
    pass


def snapshot(details, playlist_id):
    if details.uri != f"spotify:playlist:{playlist_id}" or not isinstance(details.name, str):
        raise IncompletePlaylist("Spotify returned different or invalid playlist metadata.")
    total = details.total_count
    revision = details.revision_id
    if type(total) is not int or not 0 <= total <= MAX_U64:
        raise IncompletePlaylist("Spotify did not provide a valid playlist count.")
    if not isinstance(revision, str) or not revision.strip():
        raise IncompletePlaylist("Spotify did not provide a playlist revision.")
    return revision, total


def live_item(position, item):
    row = {"type": "item", "position": position, "kind": "removed",
           "uri": None, "title": None, "artists": [], "duration_ms": None}
    if item is None:
        # SpotAPI also exposes local tracks this way, keeping the occurrence UID.
        return row

    uri = item.uri
    title = item.name
    kind = "unavailable"
    if isinstance(uri, str):
        if uri.startswith("spotify:episode:"):
            kind = "episode"
        elif (uri.startswith("spotify:track:") and SPOTIFY_ID.fullmatch(uri.removeprefix("spotify:track:"))
              and isinstance(title, str) and title.strip()):
            artists = []
            artist_items = getattr(item.artists, "items", None)
            if isinstance(artist_items, list):
                for artist in artist_items:
                    name = getattr(getattr(artist, "profile", None), "name", None)
                    if isinstance(name, str) and name.strip():
                        artists.append(name)
            # Spotify playback restrictions do not prevent a YouTube match.
            if artists or item.playability is None or item.playability.playable is not False:
                kind = "track"
                row["artists"] = artists

    duration_ms = item.duration.total_milliseconds if item.duration is not None else None
    row.update(kind=kind, uri=uri if isinstance(uri, str) else None,
               title=title if isinstance(title, str) else None,
               duration_ms=(duration_ms if type(duration_ms) is int and 0 <= duration_ms <= MAX_U64
                            else None))
    return row


async def read_album(key, catalogue):
    album_id = key.removeprefix("album:")
    album = await catalogue.get_album(album_id)
    tracks = album.tracks_v2
    if (album.uri != f"spotify:album:{album_id}" or not isinstance(album.name, str)
            or not album.name.strip() or tracks is None or type(tracks.total_count) is not int
            or not 0 <= len(tracks.items) <= tracks.total_count <= MAX_U64):
        raise IncompletePlaylist("Invalid Spotify album metadata.")

    total = tracks.total_count
    # Albums have no playlist revision. Use the embedded snapshot when complete.
    revision = f"{key}:{total}"
    emit({"type": "header", "id": key, "title": album.name,
          "revision": revision, "total": total})
    if len(tracks.items) == total:
        for position, entry in enumerate(tracks.items, 1):
            emit(live_item(position, entry.track))
    else:
        rows = 0
        previous = None
        pages = catalogue.get_album_tracks(album_id)
        try:
            async for page in pages:
                if not page or rows + len(page) > total:
                    raise IncompletePlaylist("Inconsistent Spotify album page.")
                for track in page:
                    order = (track.disc_number, track.track_number)
                    if all(type(n) is int for n in order):
                        if previous is not None and order <= previous:
                            raise IncompletePlaylist("Repeated or unordered album tracks.")
                        previous = order
                    if rows < len(tracks.items):
                        original = tracks.items[rows].track
                        if original is None or original.uri != track.uri:
                            raise IncompletePlaylist("Spotify album changed during import.")
                    rows += 1
                    emit(live_item(rows, track))
        finally:
            await pages.aclose()
        if rows != total:
            raise IncompletePlaylist("Missing Spotify album tracks.")
    emit({"type": "end", "id": key, "revision": revision, "rows": total, "ended": True})
    return 0


async def read_live(playlist_id: str, catalogue) -> int:
    """Translate one signed-out catalogue read into the worker protocol."""
    try:
        if playlist_id.startswith("album:"):
            return await read_album(playlist_id, catalogue)
        first = await catalogue.get_playlist(playlist_id)
        revision, total = snapshot(first, playlist_id)
        emit({"type": "header", "id": playlist_id, "title": first.name,
              "revision": revision, "total": total})

        rows = 0
        seen = set()
        pages = catalogue.get_playlist_items(playlist_id, limit=PAGE_SIZE)
        try:
            async for page in pages:
                if (not page and rows < total) or rows + len(page) > total:
                    raise IncompletePlaylist("Spotify returned an inconsistent page size.")
                for entry in page:
                    # SpotAPI yields only occurrences. Detect replayed pages by their
                    # occurrence UIDs, since the same track URI can legitimately repeat.
                    uid = entry.uid
                    if not isinstance(uid, str) or not uid.strip() or uid in seen:
                        raise IncompletePlaylist("Spotify returned an invalid or repeated occurrence.")
                    seen.add(uid)
                    rows += 1
                    emit(live_item(rows, entry.item))
        finally:
            await pages.aclose()

        final = await catalogue.get_playlist(playlist_id)
        final_revision, final_total = snapshot(final, playlist_id)
        if rows != total:
            raise IncompletePlaylist("Spotify returned fewer playlist occurrences than expected.")
        if final_revision != revision:
            emit({"type": "error", "kind": "changed_snapshot", "retry_after": None})
            return 0
        if rows != final_total:
            raise IncompletePlaylist("Spotify returned an inconsistent final playlist count.")
        emit({"type": "end", "id": playlist_id, "revision": final_revision,
              "rows": rows, "ended": True})
        return 0
    except IncompletePlaylist as error:
        print(error, file=sys.stderr)
        return 1


def retry_after_seconds(value):
    if not isinstance(value, str):
        return None
    value = value.strip()
    if re.fullmatch(r"[0-9]+", value):
        digits = value.lstrip("0")
        if len(digits) > 20:
            return None
        seconds = int(digits or "0")
        return seconds if seconds <= MAX_U64 else None
    try:
        date = parsedate_to_datetime(value)
        if date.tzinfo is None:
            date = date.replace(tzinfo=timezone.utc)
        return max(0, math.ceil((date - datetime.now(timezone.utc)).total_seconds()))
    except (ValueError, TypeError, OverflowError):
        return None


def http_diagnostic(error):
    status = error.status_code
    if status == 429:
        value = error.response.headers.get("retry-after") if error.response is not None else None
        return {"type": "error", "kind": "rate_limited", "retry_after": retry_after_seconds(value)}
    if status is None and error.response is not None:
        # A successful response may still lack a usable JSON payload.
        return None
    if status is None or status == 408 or 500 <= status <= 599:
        return {"type": "error", "kind": "network", "retry_after": None}
    return None


async def run_live(playlist_id):
    try:
        from spotapi import AsyncClient, AuthSession, Catalogue
        from spotapi.types import HTTPError
    except Exception:
        emit({"type": "error", "kind": "unavailable", "retry_after": None})
        return 0

    try:
        # Let the app apply Retry-After across imports before the worker times out.
        client = await AsyncClient.new(max_attempts=1)
        try:
            session = AuthSession(client)
            await session.authorize()
            async with Catalogue(session) as catalogue:
                return await read_live(playlist_id, catalogue)
        finally:
            await client.close()
    except HTTPError as error:
        diagnostic = http_diagnostic(error)
        if diagnostic is not None:
            emit(diagnostic)
            return 0
    except Exception:
        pass
    print("The complete public Spotify playlist or album could not be read.", file=sys.stderr)
    return 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("playlist_id")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("fixture", nargs="?", type=Path)
    mode.add_argument("--live", action="store_true")
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    if args.live:
        if not SPOTIFY_ID.fullmatch(args.playlist_id.removeprefix("album:")):
            print("Invalid Spotify playlist ID.", file=sys.stderr)
            return 2
        return asyncio.run(run_live(args.playlist_id))
    try:
        fixture = json.loads(args.fixture.read_text(encoding="utf-8"))
        size, fault = fixture["size"], fixture["fault"]
        if (not SPOTIFY_ID.fullmatch(args.playlist_id.removeprefix("album:"))
                or type(size) is not int or size < 0 or not isinstance(fault, str)):
            raise ValueError
    except (OSError, ValueError, TypeError, KeyError):
        print("Invalid offline Spotify playlist fixture.", file=sys.stderr)
        return 2
    return replay(args.playlist_id, size, fault)


if __name__ == "__main__":
    raise SystemExit(main())
