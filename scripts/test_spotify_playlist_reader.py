import asyncio
import io
import json
import sys
import unittest
from contextlib import redirect_stderr, redirect_stdout
from types import SimpleNamespace as Model
from unittest.mock import patch

import spotify_playlist_reader as reader


PLAYLIST = "37i9dQZF1DXcBWIGoYBM5M"
URI = f"spotify:playlist:{PLAYLIST}"


def metadata(total=151, revision="revision-1", uri=URI):
    return Model(uri=uri, name="Danh sách thử", revision_id=revision, total_count=total)


def occurrence(number, *, uid=None):
    song = 100 if number == 101 else number
    return Model(
        uid=f"occurrence-{number}" if uid is None else uid,
        item=Model(
            uri=f"spotify:track:track{song:017d}", name=f"Bài thử {song}",
            duration=Model(total_milliseconds=12345),
            artists=Model(items=[
                Model(profile=Model(name="Nghệ sĩ, A")),
                Model(profile=None),
                Model(profile=Model(name="B")),
            ]),
            playability=Model(playable=True),
        ),
    )


class FakeCatalogue:
    def __init__(self, initial, final, pages):
        self.snapshots = iter((initial, final))
        self.pages = pages
        self.closed_pages = False

    async def get_playlist(self, playlist_id):
        if playlist_id != PLAYLIST:
            raise AssertionError("wrong playlist requested")
        return next(self.snapshots)

    async def get_playlist_items(self, playlist_id, *, limit):
        if playlist_id != PLAYLIST or limit != 100:
            raise AssertionError("wrong playlist or page size requested")
        try:
            for page in self.pages:
                if isinstance(page, BaseException):
                    raise page
                yield page
        finally:
            self.closed_pages = True

    async def __aenter__(self):
        return self

    async def __aexit__(self, *exc_info):
        pass


class FakeHTTPError(Exception):
    def __init__(self, status_code, headers):
        super().__init__("sensitive upstream diagnostic")
        self.status_code = status_code
        self.response = Model(headers=headers)


class PublicReaderTests(unittest.IsolatedAsyncioTestCase):
    async def album(self, total, embedded, pages):
        async def get_album(key):
            self.assertEqual(key, PLAYLIST)
            return Model(uri=f"spotify:album:{key}", name="Album",
                         tracks_v2=Model(total_count=total,
                                         items=[Model(track=t) for t in embedded]))

        async def get_album_tracks(key):
            self.assertEqual(key, PLAYLIST)
            for page in pages:
                yield page

        catalogue = Model(get_album=get_album, get_album_tracks=get_album_tracks)
        stdout = io.StringIO()
        with redirect_stdout(stdout), redirect_stderr(io.StringIO()):
            result = await reader.read_live(f"album:{PLAYLIST}", catalogue)
        return result, [json.loads(line) for line in stdout.getvalue().splitlines()]

    async def test_complete_album_uses_embedded_tracks(self):
        result, records = await self.album(2, [occurrence(1).item, None], None)
        self.assertEqual(result, 0)
        self.assertEqual(records[0]["id"], f"album:{PLAYLIST}")
        self.assertEqual(records[1]["duration_ms"], 12345)
        self.assertEqual(records[2]["kind"], "removed")
        self.assertEqual(records[-1]["rows"], 2)

    async def test_album_pages_preserve_disc_order_and_reject_incomplete_reads(self):
        songs = [occurrence(i).item for i in range(1, 5)]
        for index, song in enumerate(songs):
            song.disc_number, song.track_number = index // 2 + 1, index % 2 + 1
        result, records = await self.album(4, songs[:1], [songs[:2], songs[2:]])
        self.assertEqual(result, 0)
        self.assertEqual([r["uri"] for r in records[1:-1]], [song.uri for song in songs])
        for pages in [[songs[:2]], [songs[:2], songs[:2]], [songs[1:]], [songs, songs]]:
            result, records = await self.album(4, songs[:1], pages)
            self.assertNotEqual(result, 0)
            self.assertNotIn("end", [r["type"] for r in records])

    async def capture(self, initial, final, pages):
        stdout = io.StringIO()
        with redirect_stdout(stdout), redirect_stderr(io.StringIO()):
            result = await reader.read_live(PLAYLIST, FakeCatalogue(initial, final, pages))
        return result, [json.loads(line) for line in stdout.getvalue().splitlines()]

    async def test_round_trips_occurrences_including_duplicates_across_pages(self):
        rows = [occurrence(i) for i in range(1, 152)]
        rows[48].item = Model(uri="spotify:episode:sample", name="Tập thử", duration=None)
        rows[49].item = None
        rows[50].item.playability.playable = False
        # The pinned SpotAPI decoder keeps the UID but drops local item payloads.
        rows[51].item = None
        rows[52].item.duration = None
        rows[52].item.playability.playable = False
        result, records = await self.capture(metadata(), metadata(), [rows[:100], rows[100:]])
        self.assertEqual(result, 0)
        self.assertEqual(records[0], {"type": "header", "id": PLAYLIST, "title": "Danh sách thử",
                                      "revision": "revision-1", "total": 151})
        self.assertEqual([item["position"] for item in records[1:-1]], list(range(1, 152)))
        self.assertEqual(records[1], {"type": "item", "position": 1, "kind": "track",
                                     "uri": "spotify:track:track00000000000000001",
                                     "title": "Bài thử 1", "artists": ["Nghệ sĩ, A", "B"],
                                     "duration_ms": 12345})
        self.assertEqual([record["kind"] for record in records[49:54]],
                         ["episode", "removed", "track", "removed", "track"])
        self.assertEqual(records[49]["title"], "Tập thử")
        self.assertIsNone(records[49]["duration_ms"])
        self.assertIsNone(records[50]["uri"])
        self.assertEqual(records[51]["artists"], records[1]["artists"])
        self.assertEqual(records[51]["duration_ms"], 12345)
        self.assertIsNone(records[53]["duration_ms"])
        self.assertEqual(records[100]["uri"], records[101]["uri"])
        self.assertEqual(records[-1], {"type": "end", "id": PLAYLIST, "revision": "revision-1",
                                       "rows": 151, "ended": True})

    def test_unplayable_track_requires_usable_metadata(self):
        for fields in (
            {"uri": "spotify:local:Artist:Album:Track:12"},
            {"uri": "spotify:track:invalid"},
            {"name": "  "},
            {"artists": None},
            {"artists": Model(items=7)},
            {"artists": Model(items=[Model(profile=None), Model(profile=Model(name=" "))])},
        ):
            with self.subTest(fields=fields):
                item = occurrence(1).item
                item.playability.playable = False
                item.__dict__.update(fields)
                self.assertEqual(reader.live_item(1, item)["kind"], "unavailable")

    async def test_rejects_a_same_length_edit_with_a_terminal_error(self):
        result, records = await self.capture(metadata(1), metadata(1, "revision-2"),
                                             [[occurrence(1)]])
        self.assertEqual(result, 0)
        self.assertEqual(records[0]["revision"], "revision-1")
        self.assertEqual(records[-1],
                         {"type": "error", "kind": "changed_snapshot", "retry_after": None})

    async def test_reports_revision_change_when_the_final_count_also_changes(self):
        result, records = await self.capture(metadata(1), metadata(2, "revision-2"),
                                             [[occurrence(1)]])
        self.assertEqual(result, 0)
        self.assertEqual([record["type"] for record in records], ["header", "item", "error"])
        self.assertEqual(records[-1]["kind"], "changed_snapshot")

    async def test_accepts_an_empty_playlist_with_matching_metadata(self):
        result, records = await self.capture(metadata(0), metadata(0), [])
        self.assertEqual(result, 0)
        self.assertEqual(records[-1]["rows"], 0)

    async def test_rejects_incomplete_or_inconsistent_metadata(self):
        for invalid in (metadata(None), metadata(True), metadata(-1), metadata(1, None),
                        metadata(1, "  "), metadata(1, uri="spotify:playlist:" + "X" * 22)):
            for initial, final in ((invalid, metadata(1)), (metadata(1), invalid)):
                with self.subTest(initial=initial, final=final):
                    result, records = await self.capture(initial, final, [[occurrence(1)]])
                    self.assertNotEqual(result, 0)
                    self.assertNotIn("end", [record["type"] for record in records])
        result, records = await self.capture(metadata(1), metadata(2), [[occurrence(1)]])
        self.assertNotEqual(result, 0)
        self.assertEqual(records[-1]["type"], "item")

    async def test_rejects_early_end_overflow_and_replayed_or_missing_occurrences(self):
        for total, pages in (
            (2, [[occurrence(1)]]),
            (2, [[occurrence(1)], [], [occurrence(2)]]),
            (1, [[occurrence(1), occurrence(2)]]),
            (2, [[occurrence(1)], [occurrence(2, uid="occurrence-1")]]),
            (1, [[occurrence(1, uid=" ")]]),
            (1, [[Model(uid=None, item=None)]]),
        ):
            with self.subTest(total=total, pages=pages):
                result, records = await self.capture(metadata(total), metadata(total), pages)
                self.assertNotEqual(result, 0)
                self.assertNotIn("end", [record["type"] for record in records])

    async def test_page_two_failure_does_not_emit_a_completed_listing(self):
        first_page = [occurrence(i) for i in range(1, 101)]
        stdout = io.StringIO()
        catalogue = FakeCatalogue(metadata(), metadata(), [first_page, ConnectionError()])
        with redirect_stdout(stdout), self.assertRaises(ConnectionError):
            await reader.read_live(PLAYLIST, catalogue)
        records = [json.loads(line) for line in stdout.getvalue().splitlines()]
        self.assertEqual(len(records), 101)
        self.assertEqual(records[-1]["position"], 100)
        self.assertTrue(catalogue.closed_pages)

    async def test_live_worker_surfaces_rate_limit_before_retry_and_closes_client(self):
        first_page = [occurrence(i) for i in range(1, 101)]
        error = FakeHTTPError(429, {"retry-after": "60"})
        closed = []

        class FakeClient:
            @classmethod
            async def new(cls, *, max_attempts=3):
                return cls(max_attempts)

            def __init__(self, max_attempts):
                self.max_attempts = max_attempts

            async def close(self):
                closed.append(self)

        class FakeSession:
            def __init__(self, client):
                self.client = client
                self.authorized = False

            async def authorize(self):
                self.authorized = True

        def catalogue(session=None):
            # With default retries, the upstream wait can outlast the worker deadline.
            if session is None or session.client.max_attempts != 1:
                return FakeCatalogue(metadata(), metadata(), [first_page, TimeoutError()])
            self.assertTrue(session.authorized)
            return FakeCatalogue(metadata(), metadata(), [first_page, error])

        modules = {"spotapi": Model(AsyncClient=FakeClient, AuthSession=FakeSession,
                                    Catalogue=catalogue),
                   "spotapi.types": Model(HTTPError=FakeHTTPError)}
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.dict(sys.modules, modules), redirect_stdout(stdout), redirect_stderr(stderr):
            result = await reader.run_live(PLAYLIST)
        records = [json.loads(line) for line in stdout.getvalue().splitlines()]
        self.assertEqual(result, 0)
        self.assertEqual(len(records), 102)
        self.assertEqual(records[-2]["position"], 100)
        self.assertEqual(records[-1], {"type": "error", "kind": "rate_limited", "retry_after": 60})
        self.assertEqual(stderr.getvalue(), "")
        self.assertEqual(len(closed), 1)

    async def test_live_worker_reports_missing_dependency_without_importing_a_catalogue(self):
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.dict(sys.modules, {"spotapi": None}), redirect_stdout(stdout), redirect_stderr(stderr):
            result = await reader.run_live(PLAYLIST)
        self.assertEqual(result, 0)
        self.assertEqual(json.loads(stdout.getvalue()),
                         {"type": "error", "kind": "unavailable", "retry_after": None})
        self.assertEqual(stderr.getvalue(), "")

    async def test_cancellation_closes_pages_without_emitting_end(self):
        stdout = io.StringIO()
        catalogue = FakeCatalogue(metadata(2), metadata(2), [[occurrence(1)], asyncio.CancelledError()])
        with redirect_stdout(stdout), self.assertRaises(asyncio.CancelledError):
            await reader.read_live(PLAYLIST, catalogue)
        self.assertTrue(catalogue.closed_pages)
        records = [json.loads(line) for line in stdout.getvalue().splitlines()]
        self.assertEqual([record["type"] for record in records], ["header", "item"])

    def test_http_diagnostics_keep_retry_after_without_claiming_privacy(self):
        for status, headers, expected in (
            (429, {"retry-after": "17"}, {"type": "error", "kind": "rate_limited", "retry_after": 17}),
            (429, {"retry-after": "bad"}, {"type": "error", "kind": "rate_limited", "retry_after": None}),
            (429, {"retry-after": "18446744073709551616"},
             {"type": "error", "kind": "rate_limited", "retry_after": None}),
            (429, {"retry-after": "Wed, 01 Jan 2020 00:00:00 GMT"},
             {"type": "error", "kind": "rate_limited", "retry_after": 0}),
            (503, {}, {"type": "error", "kind": "network", "retry_after": None}),
            (None, None, {"type": "error", "kind": "network", "retry_after": None}),
            (None, {}, None),
            (403, {}, None),
            (404, {}, None),
        ):
            with self.subTest(status=status, headers=headers):
                response = None if headers is None else Model(headers=headers)
                self.assertEqual(reader.http_diagnostic(Model(status_code=status, response=response)),
                                 expected)
