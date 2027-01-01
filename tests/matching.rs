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
fn one_artist_is_enough_even_for_unverified_uploads() {
    let track = track("Song", &["Lead", "Guest"], Some(210_000));
    for artist in ["Lead", "Guest", "Other & Guest"] {
        assert_eq!(
            choose_recording(&track, &[candidate("ABCDEFGHIJK", "Song", artist)]),
            accepted("ABCDEFGHIJK")
        );
    }
    review_both_orders(&track, vec![candidate("ABCDEFGHIJK", "Song", "Other")]);
}

#[test]
fn studio_recording_outranks_variants_that_also_reach_the_threshold() {
    let track = track("Song", &["Lead"], Some(210_000));
    let editions = [
        candidate("AAAAAAAAAAA", "Song (Live at Hall)", "Lead"),
        candidate("BBBBBBBBBBB", "Song - Radio Remix", "Lead"),
        candidate("CCCCCCCCCCC", "Song (Cover)", "Lead"),
        candidate("DDDDDDDDDDD", "Song [Acoustic Version]", "Lead"),
    ];
    for row in &editions {
        assert_eq!(
            choose_recording(&track, std::slice::from_ref(row)),
            MatchDecision::Accepted(row.video_id.clone())
        );
    }
    let mut includes_studio = editions.to_vec();
    includes_studio.push(candidate("ZZZZZZZZZZZ", "Song (Official Video)", "Lead"));
    assert_eq!(
        choose_recording(&track, &includes_studio),
        accepted("ZZZZZZZZZZZ")
    );
}

#[test]
fn matching_live_venue_earns_the_edition_bonus() {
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
fn duration_difference_over_thirty_seconds_still_scores_five() {
    let track = track("Song", &["Lead"], Some(210_000));
    let edge = Candidate {
        duration_ms: Some(240_000),
        ..candidate("ABCDEFGHIJK", "Song", "Lead")
    };
    let beyond = Candidate {
        duration_ms: Some(240_001),
        ..candidate("ZYXWVUTSRQP", "Song", "Lead")
    };
    assert_eq!(
        choose_recording(&track, std::slice::from_ref(&beyond)),
        accepted("ZYXWVUTSRQP")
    );
    assert_eq!(
        choose_recording(&track, &[beyond, edge]),
        accepted("ABCDEFGHIJK")
    );
}

#[test]
fn missing_duration_uses_lowest_duration_score() {
    let track = track("Song", &["Lead"], Some(210_000));
    let missing_duration = Candidate {
        duration_ms: None,
        ..candidate("ABCDEFGHIJK", "Song", "Lead")
    };
    assert_eq!(
        choose_recording(&track, std::slice::from_ref(&missing_duration)),
        accepted("ABCDEFGHIJK")
    );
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
fn ties_use_closest_duration_then_stable_id() {
    let track = track("Song", &["Lead"], Some(210_000));
    let a = candidate("ABCDEFGHIJK", "Song", "Lead");
    let mut b = candidate("ZYXWVUTSRQP", "Song", "Lead");
    assert_eq!(
        choose_recording(&track, &[b.clone(), a.clone()]),
        accepted("ABCDEFGHIJK")
    );
    b.duration_ms = Some(211_000);
    assert_eq!(
        choose_recording(&track, &[b.clone(), a.clone()]),
        accepted("ABCDEFGHIJK")
    );
    b.duration_ms = Some(210_000);
    let mut farther = a;
    farther.duration_ms = Some(210_450);
    assert_eq!(
        choose_recording(&track, &[farther, b]),
        accepted("ZYXWVUTSRQP")
    );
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

#[test]
fn project_suffix_and_missing_guest_can_reach_exactly_75() {
    let wanted = track("Hero", &["Mili", "Guest"], Some(210_000));
    let mut row = candidate("ABCDEFGHIJK", "Mili - Hero [Limbus Company]", "Mili");
    row.official = true;
    row.duration_ms = Some(230_000);
    assert_eq!(
        choose_recording(&wanted, &[row.clone()]),
        accepted("ABCDEFGHIJK")
    );
    for label in [
        "Nightcore",
        "Sped Up",
        "Slowed + Reverb",
        "Live at Hall",
        "Extended Mix",
        "Male Cover",
        "Loop",
        "Piano Version",
        "Remix",
        "Instrumental",
    ] {
        row.title = format!("Mili - Hero [{label}]");
        review_both_orders(&wanted, vec![row.clone()]);
    }
}

#[test]
fn personal_channel_can_credit_artists_in_either_order() {
    let wanted = track("Compass", &["Mili"], Some(200_000));
    for title in ["[MV] Compass - Mili", "Mili - Compass (Lyrics)"] {
        let mut row = candidate("ABCDEFGHIJK", title, "");
        row.artists.clear();
        assert_eq!(choose_recording(&wanted, &[row]), accepted("ABCDEFGHIJK"));
    }
}

#[test]
fn official_metadata_can_match_only_a_guest() {
    let wanted = track("Song", &["Lead", "Guest"], Some(210_000));
    let mut row = candidate("ABCDEFGHIJK", "Song", "Guest");
    row.official = true;
    row.artists.push("Writer".into());
    assert_eq!(
        choose_recording(&wanted, std::slice::from_ref(&row)),
        accepted("ABCDEFGHIJK")
    );
    row.artists.push("Lead".into());
    assert_eq!(choose_recording(&wanted, &[row]), accepted("ABCDEFGHIJK"));
}

#[test]
fn second_query_resolves_and_stops_before_topic() {
    let (_dir, source) = fixture(
        r#"
switch ($args[-1]) {
 'ytsearch5:Song (feat. Guest) Lead Guest' { }
 'ytsearch5:Song Lead Official Audio' { '{"id":"AAAAAAAAAAA","title":"Song","artists":["Lead","Guest"],"duration":210}' }
 default { exit 2 }
}
"#,
    );
    let wanted = track("Song (feat. Guest)", &["Lead", "Guest"], Some(210_000));
    let rows = source
        .search_candidates(&wanted, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(choose_recording(&wanted, &rows), accepted("AAAAAAAAAAA"));
}

#[test]
fn topic_combines_results_and_keeps_the_required_version() {
    let (_dir, source) = fixture(
        r#"
switch ($args[-1]) {
 'ytsearch5:Song (Live at Hall) Lead' { '{"id":"AAAAAAAAAAA","title":"Song (Live at Arena)","artist":"Lead","duration":260}' }
 'ytsearch5:song live at hall Lead Official Audio' { '{"id":"AAAAAAAAAAA","title":"Song (Live at Arena)","artist":"Lead","duration":260}' }
 'ytsearch5:song live at hall Lead Topic' { '{"id":"BBBBBBBBBBB","title":"Song (Live at Hall)","artist":"Lead","duration":210}' }
 default { exit 2 }
}
"#,
    );
    let wanted = track("Song (Live at Hall)", &["Lead"], Some(210_000));
    let rows = source
        .search_candidates(&wanted, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(choose_recording(&wanted, &rows), accepted("BBBBBBBBBBB"));
}

#[test]
fn accent_folding_requires_official_evidence_and_supports_vietnamese() {
    let wanted = track("Đêm", &["Lead", "Guest"], Some(210_000));
    let mut row = candidate("ABCDEFGHIJK", "Lead × Guest - Dem", "Lead");
    review_both_orders(&wanted, vec![row.clone()]);
    row.official = true;
    assert_eq!(choose_recording(&wanted, &[row]), accepted("ABCDEFGHIJK"));
}

#[test]
fn rate_limit_on_fallback_is_retryable() {
    let (_dir, source) = fixture(
        r#"
switch ($args[-1]) {
 'ytsearch5:Song Lead' { '{"id":"AAAAAAAAAAA","title":"Song (Remix)","artist":"Lead","duration":260}' }
 'ytsearch5:Song Lead Official Audio' { [Console]::Error.WriteLine('ERROR: HTTP Error 429: Too Many Requests'); exit 1 }
 default { exit 2 }
}
"#,
    );
    let wanted = track("Song", &["Lead"], Some(210_000));
    assert!(matches!(
        source.search_candidates(&wanted, &AtomicBool::new(false)),
        Err(SourceError::Network(_))
    ));
}

#[test]
fn daily_mix_audio_and_studio_credits_are_removed_in_layers() {
    let blame = track(
        "Blame (feat. John Newman)",
        &["Calvin Harris", "John Newman"],
        Some(212960),
    );
    for label in [
        "(Audio)",
        "[Audio]",
        "(HD)",
        "[HQ]",
        "(Official Audio HD)",
        "(Official Music HQ Sound)",
        "(Official Lyrics)",
    ] {
        let mut row = candidate(
            "HJb0VYVtaNc",
            &format!("Calvin Harris - Blame {label} ft. John Newman 🎵"),
            "Calvin Harris",
        );
        row.duration_ms = Some(212000);
        assert_eq!(choose_recording(&blame, &[row]), accepted("HJb0VYVtaNc"));
    }
    let jagger = track(
        r#"Moves Like Jagger - Studio Recording From "The Voice" Performance"#,
        &["Maroon 5", "Christina Aguilera"],
        Some(201493),
    );
    let mut row = candidate(
        "suRsxpoAc5w",
        "Moves Like Jagger - Maroon 5 featuring Christina Aguilera",
        "Maroon 5",
    );
    row.official = true;
    row.duration_ms = Some(203000);
    assert_eq!(
        choose_recording(&jagger, &[row.clone()]),
        accepted("suRsxpoAc5w")
    );
    // A project title, partial credits and mismatched edition score only 70.
    for version in ["Radio Edit", "The Voice Live Premiere", "Cover", "Remix"] {
        row.title = format!("Moves Like Jagger ({version})");
        review_both_orders(&jagger, vec![row.clone()]);
    }
}

#[test]
fn daily_mix_pompeii_prefers_matching_channel_when_duration_ties() {
    let wanted = track("Pompeii", &["Bastille"], Some(214147));
    let mut audio = candidate(
        "O3R36x_u-CY",
        "Bastille - Pompeii (Official Audio)",
        "Bastille",
    );
    audio.duration_ms = Some(214000);
    let mut lyric = audio.clone();
    lyric.video_id = VideoId("ilLEuwH4hws".into());
    lyric.channel = Some("BASTILLEvideos".into());
    let mut other = candidate("cvQ2LF3hyuY", "Pompeii", "Bastille");
    other.duration_ms = Some(216000);
    assert_eq!(
        choose_recording(&wanted, &[audio, other, lyric]),
        accepted("ilLEuwH4hws")
    );
}

#[test]
fn recognized_film_context_needs_enough_other_evidence() {
    let wanted = track("Song", &["Đức Anh"], Some(210000));
    let mut row = candidate(
        "ABCDEFGHIJK",
        "Song (From the Motion Picture Example)",
        "DUC-ANH",
    );
    assert_eq!(
        choose_recording(&wanted, &[row.clone()]),
        accepted("ABCDEFGHIJK")
    );
    row.duration_ms = Some(240001);
    assert_eq!(
        choose_recording(&wanted, std::slice::from_ref(&row)),
        accepted("ABCDEFGHIJK")
    );
    row.duration_ms = Some(210000);
    for title in ["Song (Other Song)", "Other Song (Official Audio Remix)"] {
        row.title = title.into();
        review_both_orders(&wanted, vec![row.clone()]);
    }
}

#[test]
fn verified_artist_channel_suffixes_and_unverified_lookalikes() {
    let (_dir, source) = fixture(
        r#"
if ($args[-1] -notlike 'ytsearch*') { exit 2 }
'{"id":"AAAAAAAAAAA","title":"Pompeii","artist":"Bastille","channel":"BASTILLEvideos","channel_is_verified":true,"duration":214}'
'{"id":"BBBBBBBBBBB","title":"Pompeii","artist":"Bastille","channel":"BastilleVEVO","duration":214}'
'{"id":"CCCCCCCCCCC","title":"Pompeii","artist":"Bastille","channel":"BastilleFanMusic","channel_is_verified":true,"duration":214}'
"#,
    );
    let wanted = track("Pompeii", &["Bastille"], Some(214147));
    let rows = source
        .search_candidates(&wanted, &AtomicBool::new(false))
        .unwrap();
    assert!(rows[0].official);
    assert!(!rows[1].official && !rows[2].official);
}

#[test]
fn daily_mix_duo_with_and_partial_credits_are_independent_of_title() {
    for (song, artists, video) in [
        (
            "Dreamer",
            vec![r"Axwell /\ Ingrosso", "Axwell", "Sebastian Ingrosso"],
            "Axwell Λ Ingrosso - Dreamer",
        ),
        (
            "It Ain't Me (with Selena Gomez)",
            vec!["Kygo", "Selena Gomez"],
            "Kygo & Selena Gomez - It Ain't Me (Audio)",
        ),
        (
            "Better Off (Alone, Pt. III)",
            vec!["Alan Walker", "Just Like Earth", "Vikkstar"],
            "Alan Walker, Dash Berlin & Vikkstar - Better Off (Alone, Pt. III)",
        ),
        (
            "I Could Be The One (Avicii Vs. Nicky Romero) - Radio Edit",
            vec!["Avicii", "Nicky Romero"],
            "Avicii vs Nicky Romero - I Could Be The One (Radio Edit)",
        ),
        (
            "Reload - Radio Edit",
            vec!["Sebastian Ingrosso", "Tommy Trash", "John Martin"],
            "Sebastian Ingrosso & Tommy Trash ft. John Martin - Reload (Vocal Edit/ Radio Edit)",
        ),
        (
            "Summertime Sadness (Lana Del Rey Vs. Cedric Gervais) - Cedric Gervais Remix",
            vec!["Lana Del Rey", "Cedric Gervais"],
            "Lana Del Rey - Summertime Sadness (Cedric Gervais Remix) (Lyrics)",
        ),
    ] {
        let wanted = track(song, &artists, Some(210000));
        let mut row = candidate("ABCDEFGHIJK", video, "");
        row.artists.clear();
        assert_eq!(
            choose_recording(&wanted, &[row]),
            accepted("ABCDEFGHIJK"),
            "{song}"
        );
    }
}

#[test]
fn long_video_still_gets_missing_artist_metadata() {
    let (_dir, source) = fixture(
        r#"
switch ($args[-1]) {
 'ytsearch5:Song Lead Guest' { '{"id":"AAAAAAAAAAA","title":"Song","duration":260}' }
 'https://www.youtube.com/watch?v=AAAAAAAAAAA' { '{"id":"AAAAAAAAAAA","title":"Song","artist":"Guest","duration":260}' }
 default { exit 2 }
}
"#,
    );
    let wanted = track("Song", &["Lead", "Guest"], Some(210000));
    let rows = source
        .search_candidates(&wanted, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(choose_recording(&wanted, &rows), accepted("AAAAAAAAAAA"));
}

#[test]
fn artist_names_match_in_family_name_first_order() {
    let wanted = track("風浦可符香", &["Tomoki Hasegawa"], Some(198_000));
    let mut row = candidate("uqpIdRN2gtU", "風浦可符香", "Hasegawa Tomoki");
    row.artists.push("長谷川智樹".into());
    row.duration_ms = Some(199_000);
    assert_eq!(
        choose_recording(&wanted, &[row.clone()]),
        accepted("uqpIdRN2gtU")
    );
    row.artists = vec!["Hasegawa Kenji".into()];
    review_both_orders(&wanted, vec![row]);
}

#[test]
fn composer_prefix_is_not_part_of_the_title_or_proof_of_the_performer() {
    let wanted = track(
        "Violin Concerto in D Minor, Op. 47: I. Allegro moderato",
        &["Jean Sibelius", "Hilary Hahn", "Esa-Pekka Salonen"],
        Some(1_039_000),
    );
    let title = "Sibelius: Violin Concerto in D Minor, Op. 47 - I. Allegro moderato";
    let mut row = candidate("06WmTl_d1FM", title, "Hilary Hahn");
    row.duration_ms = Some(1_040_000);
    assert_eq!(
        choose_recording(&wanted, &[row.clone()]),
        accepted("06WmTl_d1FM")
    );

    // Same work, but only the composer is shared.
    row.artists = vec!["Maxim Vengerov".into(), "Jean Sibelius".into()];
    review_both_orders(&wanted, vec![row.clone()]);
    row.artists = vec!["Hilary Hahn".into()];
    row.title = title.replace("I. Allegro moderato", "II. Adagio di molto");
    review_both_orders(&wanted, vec![row]);

    // The prefix can be on the Spotify side too.
    let wanted = track("Sibelius: Finlandia", &["Jean Sibelius"], Some(210_000));
    assert_eq!(
        choose_recording(
            &wanted,
            &[candidate("ABCDEFGHIJK", "Finlandia", "Jean Sibelius")]
        ),
        accepted("ABCDEFGHIJK")
    );
}

const MUSIC_SEARCH: &str = r#"
$url = $args[-1]
if ($url -like 'ytsearch5:*') { '{"id":"AAAAAAAAAAA","title":"Song & Go - Piano Tutorial","artist":"Lead","duration":210}' }
elseif ($url -eq 'https://music.youtube.com/search?q=Song+%26+Go+Lead#songs' -and $args -contains '--playlist-items') { MUSIC }
elseif ($url -eq 'https://www.youtube.com/watch?v=BBBBBBBBBBB') { '{"id":"BBBBBBBBBBB","title":"Song & Go","artist":"Lead","duration":210}' }
else { exit 2 }
"#;

#[test]
fn youtube_music_songs_are_searched_last() {
    let (_dir, source) =
        fixture(&MUSIC_SEARCH.replace("MUSIC", r#"'{"id":"BBBBBBBBBBB","title":"Song & Go"}'"#));
    let wanted = track("Song & Go", &["Lead"], Some(210_000));
    let rows = source
        .search_candidates(&wanted, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(choose_recording(&wanted, &rows), accepted("BBBBBBBBBBB"));
}

#[test]
fn a_broken_youtube_music_page_keeps_earlier_results_but_rate_limits_are_retryable() {
    let wanted = track("Song & Go", &["Lead"], Some(210_000));
    let (_dir, broken) = fixture(&MUSIC_SEARCH.replace("MUSIC", "exit 1"));
    let rows = broken
        .search_candidates(&wanted, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(rows.len(), 1);
    let (_dir, limited) = fixture(&MUSIC_SEARCH.replace(
        "MUSIC",
        "[Console]::Error.WriteLine('ERROR: HTTP Error 429: Too Many Requests'); exit 1",
    ));
    assert!(matches!(
        limited.search_candidates(&wanted, &AtomicBool::new(false)),
        Err(SourceError::Network(_))
    ));
}
