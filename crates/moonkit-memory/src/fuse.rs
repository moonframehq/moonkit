//! Several rankings of the same things, joined into one.

use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    hash::Hash,
};

/// The usual constant of Reciprocal Rank Fusion. A larger one makes the top
/// places count for less.
pub const RANK_CONSTANT: u32 = 60;

/// Joins `rankings`, each a weight and its keys from best to worst, with
/// Reciprocal Rank Fusion: a key scores `weight / (constant + place)` for each
/// ranking that holds it, by its first place there, the best being at place 1. The best comes first,
/// and of equal ones the first seen, so the order is always the same.
///
/// It looks at places alone, so scores that cannot be compared, such as those
/// of a word search and of embeddings, need no scaling.
#[must_use]
pub fn fuse<K, R>(rankings: impl IntoIterator<Item = (f32, R)>, constant: u32) -> Vec<(K, f32)>
where
    K: Clone + Eq + Hash,
    R: IntoIterator<Item = K>,
{
    let mut fused: Vec<(K, f32)> = Vec::new();
    let mut places: HashMap<K, usize> = HashMap::new();
    for (weight, ranking) in rankings {
        let mut held = HashSet::new();
        for (index, key) in ranking.into_iter().enumerate() {
            if !held.insert(key.clone()) {
                continue;
            }
            let score = weight / (constant as f32 + index as f32 + 1.0);
            match places.entry(key) {
                Entry::Occupied(place) => {
                    if let Some((_, total)) = fused.get_mut(*place.get()) {
                        *total += score;
                    }
                },
                Entry::Vacant(place) => {
                    fused.push((place.key().clone(), score));
                    place.insert(fused.len() - 1);
                },
            }
        }
    }
    // Stable, so equal ones stay in the order they were seen.
    fused.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    fused
}
