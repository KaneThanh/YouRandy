use std::sync::atomic::AtomicBool;

use yourandy::catalog::{Track, TrackId, VideoId};
use yourandy::matching::{choose_recording, Candidate, MatchDecision};
use yourandy::source::{Source, SourceError};

fn track(title: &str, artists: &[&str], duration_ms: Option<u64>) -> Track {
    Track {
        id: TrackId::Spotify("s".repeat(22)),
        title: title.to_owned(),
        artists: artists.iter().map(|artist| (*artist).to_owned()).collect(),
        duration_ms,
    }
}

fn candidate(video_id: &str, title: &str, artist: &str) -> Candidate {
    Candidate {
        video_id: VideoId(video_id.to_owned()),
        title: title.to_owned(),
        artists: vec![artist.to_owned()],
        channel: None,
        duration_ms: Some(210_000),
        official: false,
    }
}

fn accepted(id: &str) -> MatchDecision {
    MatchDecision::Accepted(VideoId(id.to_owned()))
}

fn review_both_orders(track: &Track, mut rows: Vec<Candidate>) {
    let first = choose_recording(track, &rows);
    assert!(matches!(first, MatchDecision::NeedsReview(_)));
    rows.reverse();
    assert_eq!(choose_recording(track, &rows), first);
}

#[test]
fn another_artist_with_an_identical_title_does_not_match() {
    let track = track("Same Title", &["Soloist"], Some(210_000));
    let wrong_artist = candidate("ABCDEFGHIJK", "Same Title", "Other Soloist");
    let same_artist = candidate("ZYXWVUTSRQP", "Same Title", "Soloist");
    assert_eq!(
        choose_recording(&track, &[wrong_artist, same_artist]),
        accepted("ZYXWVUTSRQP")
    );
}

#[test]
fn credit_prefix_and_featured_artist_names_normalize_with_punctuation_and_unicode() {
    let track = track("Café, Tonight!", &["The Duo", "Live"], Some(210_000));
    let credited_in_title = Candidate {
        artists: Vec::new(),
        ..candidate(
            "ABCDEFGHIJK",
            "Ｔｈｅ Duo - Cafe\u{301} Tonight (feat. Live) [Official Audio]",
            "ignored",
        )
    };
    assert_eq!(
        choose_recording(&track, &[credited_in_title]),
        accepted("ABCDEFGHIJK")
    );
}

#[test]
fn a_featured_artist_requires_credit_even_when_the_primary_artist_matches() {
    let track = track("Song", &["Lead", "Guest"], Some(210_000));
    review_both_orders(&track, vec![candidate("ABCDEFGHIJK", "Song", "Lead")]);
}

#[test]
fn studio_recording_does_not_match_other_editions() {
    let track = track("Song", &["Lead"], Some(210_000));
    let editions = [
        candidate("AAAAAAAAAAA", "Song (Live at Hall)", "Lead"),
        candidate("BBBBBBBBBBB", "Song - Radio Remix", "Lead"),
        candidate("CCCCCCCCCCC", "Song (Cover)", "Lead"),
        candidate("DDDDDDDDDDD", "Song [Acoustic Version]", "Lead"),
    ];
    review_both_orders(&track, editions.to_vec());
    let mut includes_studio = editions.to_vec();
    includes_studio.push(candidate("ZZZZZZZZZZZ", "Song (Official Video)", "Lead"));
    assert_eq!(
        choose_recording(&track, &includes_studio),
        accepted("ZZZZZZZZZZZ")
    );
}

#[test]
fn a_named_live_edition_requires_agreement_on_the_version() {
    let track = track("Song - Live at Hall", &["Lead"], Some(210_000));
    let wrong_live = candidate("AAAAAAAAAAA", "Song (Live at Arena)", "Lead");
    let hall = candidate("BBBBBBBBBBB", "Song (Live at Hall)", "Lead");
    assert_eq!(
        choose_recording(&track, &[wrong_live, hall]),
        accepted("BBBBBBBBBBB")
    );
}

#[test]
fn words_in_a_real_title_need_no_edition() {
    let track = track("Live Forever", &["Lead"], Some(210_000));
    let live_forever = candidate("ABCDEFGHIJK", "Live Forever", "Lead");
    assert_eq!(
        choose_recording(&track, &[live_forever]),
        accepted("ABCDEFGHIJK")
    );
}

#[test]
fn duration_difference_allows_exactly_ten_seconds() {
    let track = track("Song", &["Lead"], Some(210_000));
    let edge = Candidate {
        duration_ms: Some(220_000),
        ..candidate("ABCDEFGHIJK", "Song", "Lead")
    };
    let beyond = Candidate {
        duration_ms: Some(220_001),
        ..candidate("ZYXWVUTSRQP", "Song", "Lead")
    };
    assert_eq!(
        choose_recording(&track, &[beyond, edge]),
        accepted("ABCDEFGHIJK")
    );
}

#[test]
fn missing_duration_requires_official_evidence() {
    let track = track("Song", &["Lead"], Some(210_000));
    let missing_duration = Candidate {
        duration_ms: None,
        ..candidate("ABCDEFGHIJK", "Song", "Lead")
    };
    review_both_orders(&track, vec![missing_duration.clone()]);
    let official = Candidate {
        official: true,
        ..missing_duration
    };
    assert_eq!(
        choose_recording(&track, &[official]),
        accepted("ABCDEFGHIJK")
    );
}

#[test]
fn official_release_breaks_an_otherwise_equal_tie() {
    let track = track("Song", &["Lead"], Some(210_000));
    let unofficial = candidate("ABCDEFGHIJK", "Song", "Lead");
    let official = Candidate {
        official: true,
        ..candidate("ZYXWVUTSRQP", "Song", "Lead")
    };
    assert_eq!(
        choose_recording(&track, &[unofficial, official]),
        accepted("ZYXWVUTSRQP")
    );
}

#[test]
fn duplicate_video_ids_do_not_make_a_single_recording_ambiguous() {
    let track = track("Song", &["Lead"], Some(210_000));
    let first = candidate("ABCDEFGHIJK", "Song", "Wrong credit");
    let complete = candidate("ABCDEFGHIJK", "Song", "Lead");
    assert_eq!(
        choose_recording(&track, &[first.clone(), complete.clone()]),
        accepted("ABCDEFGHIJK")
    );
    assert_eq!(
        choose_recording(&track, &[complete, first]),
        accepted("ABCDEFGHIJK")
    );
}

#[test]
fn two_supported_distinct_recordings_require_review_in_any_order() {
    let track = track("Song", &["Lead"], Some(210_000));
    let a = candidate("ABCDEFGHIJK", "Song", "Lead");
    let b = candidate("ZYXWVUTSRQP", "Song", "Lead");
    review_both_orders(&track, vec![a, b]);
}

fn fixture(script: &str) -> (tempfile::TempDir, Source) {
    let dir = tempfile::tempdir().unwrap();
    let script_file = dir.path().join("extractor.ps1");
    std::fs::write(&script_file, script).unwrap();
    let source = Source::with_prefix(
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
        vec![
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            script_file.to_str().unwrap().to_owned(),
        ],
    );
    (dir, source)
}

#[test]
fn lookup_deduplicates_video_ids_and_fills_missing_credits_without_audio() {
    let (_dir, source) = fixture(
        r#"
if ($args[-1] -eq 'ytsearch5:Fixture Song Fixture Artist' -and $args -contains '--flat-playlist') {
    '{"id":"AAAAAAAAAAA","title":"Fixture Song","duration":210}'
    '{"id":"AAAAAAAAAAA","title":"Fixture Song","duration":210}'
    '{"id":"BBBBBBBBBBB","title":"Fixture Song","duration":210,"artist":"Other"}'
} elseif ($args[-1] -eq 'https://www.youtube.com/watch?v=AAAAAAAAAAA' -and $args -contains '--skip-download' -and $args -contains '--no-check-formats') {
    '{"id":"AAAAAAAAAAA","title":"Fixture Song","artist":"Fixture Artist","channel":"Fixture Artist - Topic","track":"Fixture Song","album":"Fixture Album","duration":210}'
} else { exit 2 }
"#,
    );
    let track = track("Fixture Song", &["Fixture Artist"], Some(210_000));
    let rows = source
        .search_candidates(&track, &AtomicBool::new(false))
        .unwrap();

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].artists, ["Fixture Artist"]);
    assert!(rows[0].official);
    assert_eq!(choose_recording(&track, &rows), accepted("AAAAAAAAAAA"));
}

#[test]
fn lookup_keeps_at_most_five_distinct_videos() {
    let (_dir, source) = fixture(
        r#"
if ($args[-1] -ne 'ytsearch5:Song Lead') { exit 2 }
'AAAAAAAAAAA','BBBBBBBBBBB','CCCCCCCCCCC','DDDDDDDDDDD','EEEEEEEEEEE','FFFFFFFFFFF' | ForEach-Object {
    '{"id":"' + $_ + '","title":"Song","artist":"Lead","duration":210}'
}
"#,
    );
    let track = track("Song", &["Lead"], Some(210_000));
    let rows = source
        .search_candidates(&track, &AtomicBool::new(false))
        .unwrap();

    assert_eq!(rows.len(), 5);
    assert_eq!(rows[4].video_id, VideoId("EEEEEEEEEEE".into()));
}

#[test]
fn lookup_distinguishes_empty_results_from_rate_limiting() {
    let (_empty_dir, empty) = fixture("exit 0");
    let (_limited_dir, limited) =
        fixture("[Console]::Error.WriteLine('ERROR: HTTP Error 429: Too Many Requests'); exit 1");
    let track = track("Song", &["Lead"], Some(210_000));
    let cancel = AtomicBool::new(false);

    assert!(empty.search_candidates(&track, &cancel).unwrap().is_empty());
    assert!(matches!(
        limited.search_candidates(&track, &cancel),
        Err(SourceError::Network(_))
    ));
}

#[test]
fn cancelled_lookup_returns_cancellation() {
    let (_dir, source) = fixture("exit 2");
    let track = track("Song", &["Lead"], Some(210_000));
    assert!(matches!(
        source.search_candidates(&track, &AtomicBool::new(true)),
        Err(SourceError::Cancelled)
    ));
}

#[test]
fn a_candidate_without_accessible_media_does_not_hide_the_next_recording() {
    let (_dir, source) = fixture(
        r#"
if ($args[-1] -like 'ytsearch*') {
    '{"id":"AAAAAAAAAAA","title":"Song"}'
    '{"id":"BBBBBBBBBBB","title":"Song","artist":"Lead","duration":210}'
} else {
    [Console]::Error.WriteLine('ERROR: Requested format is not available')
    exit 1
}
"#,
    );
    let wanted = track("Song", &["Lead"], Some(210_000));
    let rows = source
        .search_candidates(&wanted, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(choose_recording(&wanted, &rows), accepted("BBBBBBBBBBB"));
}
