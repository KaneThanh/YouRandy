use crate::catalog::TrackId;
use rand::{distributions::Open01, Rng};
use std::collections::HashSet;

/// Listens that count as one unit in the shuffle weight.
const LISTENS_PER_STEP: f64 = 5.0;

#[derive(Clone, Debug)]
pub struct WeightedTrack {
    pub id: TrackId,
    pub heard_count: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum QueueError {
    Empty,
    DuplicateTrack,
    InvalidOpening,
}

pub fn build_queue(
    tracks: &[WeightedTrack],
    opening: &[TrackId],
    rng: &mut impl Rng,
) -> Result<Vec<TrackId>, QueueError> {
    if tracks.is_empty() {
        return Err(QueueError::Empty);
    }
    let mut remaining: HashSet<_> = tracks.iter().map(|t| &t.id).collect();
    if remaining.len() != tracks.len() {
        return Err(QueueError::DuplicateTrack);
    }
    for id in opening {
        if !remaining.remove(id) {
            return Err(QueueError::InvalidOpening);
        }
    }
    let mut ranked = Vec::with_capacity(remaining.len());
    for track in tracks.iter().filter(|t| remaining.contains(&t.id)) {
        let u: f64 = rng.sample(Open01);
        // Weight 1/sqrt(1 + listens/5): a gentle drop that reaches 71% at 5 listens.
        let inverse_weight = (1.0 + track.heard_count as f64 / LISTENS_PER_STEP).sqrt();
        ranked.push((-u.ln() * inverse_weight, rng.gen::<u64>(), &track.id));
    }
    ranked.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut queue = Vec::with_capacity(tracks.len());
    queue.extend_from_slice(opening);
    queue.extend(ranked.into_iter().map(|(_, _, id)| id.clone()));
    Ok(queue)
}
