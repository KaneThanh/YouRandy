use rand::{rngs::StdRng, SeedableRng};
use std::collections::HashSet;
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
fn pinning_boundaries_and_permutation() {
    let a = t(0, 0);
    let b = t(1, u64::MAX);
    let mut rng = StdRng::seed_from_u64(8);
    assert!(build_queue(&[], &[], &mut rng).is_err());
    assert_eq!(
        build_queue(std::slice::from_ref(&a), &[], &mut rng).unwrap(),
        [a.id.clone()]
    );
    let tracks = [a.clone(), b.clone()];
    let pins = [b.id.clone(), a.id.clone()];
    assert_eq!(build_queue(&tracks, &pins, &mut rng).unwrap(), pins);
    for bad in [vec![a.id.clone(), a.id.clone()], vec![t(3, 1).id]] {
        assert!(build_queue(&tracks, &bad, &mut rng).is_err());
    }
    let big = (0..10000).map(|i| t(i, i as u64)).collect::<Vec<_>>();
    let q = build_queue(&big, &pins, &mut rng).unwrap();
    assert_eq!(q[..2], pins);
    assert_eq!(q.len(), 10000);
    assert_eq!(
        q.into_iter().collect::<HashSet<_>>(),
        big.into_iter().map(|t| t.id).collect()
    );
}
#[test]
fn first_place_rates_are_independent_of_source_order() {
    // Weight 1/sqrt(1 + count/5): 5 listens -> 0.71 (first 58.6%), 15 listens -> 0.5 (first 66.7%).
    for (count, range) in [(0, 0.48..=0.52), (5, 0.56..=0.61), (15, 0.64..=0.69)] {
        let a = t(0, 0);
        let b = t(1, count);
        for input in [[a.clone(), b.clone()], [b.clone(), a.clone()]] {
            let hits = (0..20000)
                .filter(|seed| {
                    build_queue(&input, &[], &mut StdRng::seed_from_u64(*seed)).unwrap()[0] == a.id
                })
                .count();
            assert!(
                range.contains(&(hits as f64 / 20000.0)),
                "count={count} hits={hits}"
            );
        }
    }
}
