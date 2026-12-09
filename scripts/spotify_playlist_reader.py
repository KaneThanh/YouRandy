"""Emit an offline Spotify playlist fixture as UTF-8 JSON Lines."""

import argparse
import json
import re
import sys
import time
from pathlib import Path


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("playlist_id")
    parser.add_argument("fixture", type=Path)
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    try:
        fixture = json.loads(args.fixture.read_text(encoding="utf-8"))
        size, fault = fixture["size"], fixture["fault"]
        if (not re.fullmatch(r"[A-Za-z0-9]{22}", args.playlist_id)
                or type(size) is not int or size < 0 or not isinstance(fault, str)):
            raise ValueError
    except (OSError, ValueError, TypeError, KeyError):
        print("Invalid offline Spotify playlist fixture.", file=sys.stderr)
        return 2
    return replay(args.playlist_id, size, fault)


if __name__ == "__main__":
    raise SystemExit(main())
