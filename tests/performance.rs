use rand::{rngs::StdRng, SeedableRng};
use yourandy::{
    catalog::{TrackId, VideoId},
    shuffle::{build_queue, WeightedTrack},
};
fn t(n: usize, count: u64) -> WeightedTrack {
    WeightedTrack {
        id: TrackId::YouTube(VideoId(format!("{n:011}"))),
        heard_count: count,
    }
}
#[test]
#[ignore = "release performance check; run explicitly with --release --ignored --nocapture"]
fn ten_thousand_track_shuffle_p95() {
    let tracks: Vec<_> = (0..10_000).map(|i| t(i, (i % 10) as u64)).collect();
    let mut samples = Vec::new();
    let mut rng = StdRng::seed_from_u64(0x9213);
    for _ in 0..30 {
        let start = std::time::Instant::now();
        let q = build_queue(&tracks, &[], &mut rng).unwrap();
        samples.push(start.elapsed());
        assert_eq!(q.len(), 10_000);
    }
    samples.sort_unstable();
    let p95 = samples[28];
    println!("10,000 preweighted tracks, 30 runs. p95 {p95:?}");
    assert!(
        p95 <= std::time::Duration::from_millis(150),
        "{p95:?} exceeds the design target"
    );
}
