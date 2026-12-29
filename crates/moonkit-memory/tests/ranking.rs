#![allow(clippy::unwrap_used)] // Helpers outside #[test] functions.

use {
    moonkit_memory::{Error, RANK_CONSTANT, Vectors, fuse},
    std::num::NonZeroUsize,
};

fn vectors(dimensions: usize) -> Vectors<u32> {
    Vectors::new(NonZeroUsize::new(dimensions).unwrap())
}

fn keys<K, S>(ranked: Vec<(K, S)>) -> Vec<K> {
    ranked.into_iter().map(|(key, _)| key).collect()
}

/// Numbers from -0.5 to 0.5, the same on every run.
fn noise(seed: u32, count: usize) -> Vec<f32> {
    let mut state = seed.wrapping_mul(2_654_435_761) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state % 1000) as f32 / 1000.0 - 0.5
    };
    (0..count).map(|_| next()).collect()
}

#[test]
fn what_two_rankings_agree_on_comes_first() {
    let fused = fuse(
        [(1.0, vec!["a", "b"]), (1.0, vec!["c", "b"])],
        RANK_CONSTANT,
    );
    assert_eq!(fused[0], ("b", 2.0 / 62.0));
    assert_eq!(keys(fused), ["b", "a", "c"]);
}

#[test]
fn a_key_scores_once_in_a_ranking_by_its_first_place() {
    let fused = fuse(
        [(1.0, vec!["a", "a", "a"]), (1.0, vec!["b", "c"])],
        RANK_CONSTANT,
    );
    assert_eq!(fused, [
        ("a", 1.0 / 61.0),
        ("b", 1.0 / 61.0),
        ("c", 1.0 / 62.0)
    ]);
}

#[test]
fn a_heavier_ranking_decides() {
    let fused = fuse([(0.3, ["a"]), (0.7, ["b"])], RANK_CONSTANT);
    assert_eq!(keys(fused), ["b", "a"]);
}

#[test]
fn equal_ones_stay_in_the_order_they_were_seen() {
    let rankings = [(1.0, [9, 1]), (1.0, [5, 7]), (1.0, [2, 3])];
    assert_eq!(keys(fuse(rankings, 0)), [9, 5, 2, 1, 7, 3]);
}

#[test]
fn the_nearest_is_by_direction_not_length() {
    let mut vectors = vectors(2);
    vectors.insert(1, &[100.0, 100.0]).unwrap();
    vectors.insert(2, &[0.1, 0.0]).unwrap();
    vectors.insert(3, &[-1.0, 0.0]).unwrap();
    let found = vectors.nearest(&[5.0, 0.0], 10).unwrap();
    assert_eq!(keys(found.clone()), [2, 1, 3]);
    assert!((found[0].1 - 1.0).abs() < 1e-6 && (found[2].1 + 1.0).abs() < 1e-6);
    assert_eq!(keys(vectors.nearest(&[5.0, 0.0], 1).unwrap()), [2]);
    assert!(vectors.nearest(&[5.0, 0.0], 0).unwrap().is_empty());
}

#[test]
fn the_nearest_are_those_a_plain_comparison_finds() {
    // Not a multiple of what is multiplied at a time.
    const WIDTH: usize = 37;
    let mut vectors = vectors(WIDTH);
    let mut kept = Vec::new();
    for key in 0..300 {
        let embedding = noise(key + 1, WIDTH);
        vectors.insert(key, &embedding).unwrap();
        kept.push((key, embedding));
    }
    // Remove the first, the last and some between, and replace some.
    for key in [0, 299, 7, 150, 151] {
        assert!(vectors.remove(&key));
        kept.retain(|(other, _)| *other != key);
    }
    for (key, embedding) in kept.iter_mut().take(20) {
        *embedding = noise(*key + 9000, WIDTH);
        vectors.insert(*key, embedding).unwrap();
    }
    let query = noise(77_777, WIDTH);
    let length = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    let mut plain: Vec<(u32, f32)> = kept
        .iter()
        .map(|(key, v)| {
            let dot: f32 = v.iter().zip(&query).map(|(a, b)| a * b).sum();
            (*key, dot / (length(v) * length(&query)))
        })
        .collect();
    plain.sort_by(|a, b| b.1.total_cmp(&a.1));
    plain.truncate(25);
    let found = vectors.nearest(&query, 25).unwrap();
    assert_eq!(keys(found.clone()), keys(plain.clone()));
    assert!(
        found
            .iter()
            .zip(&plain)
            .all(|(a, b)| (a.1 - b.1).abs() < 1e-5)
    );
}

#[test]
fn removing_and_replacing_keep_the_count() {
    let mut vectors = vectors(1);
    assert!(vectors.is_empty() && !vectors.remove(&1));
    vectors.insert(1, &[1.0]).unwrap();
    vectors.insert(1, &[-1.0]).unwrap();
    assert_eq!(vectors.len(), 1);
    assert_eq!(vectors.nearest(&[1.0], 1).unwrap(), [(1, -1.0)]);
    assert!(vectors.remove(&1) && vectors.is_empty());
    assert!(vectors.nearest(&[1.0], 1).unwrap().is_empty());
}

#[test]
fn an_embedding_that_cannot_be_compared_changes_nothing() {
    let mut vectors = vectors(2);
    vectors.insert(1, &[1.0, 0.0]).unwrap();
    let other_model = Error::Dimensions {
        expected: 2,
        found: 3,
    };
    assert_eq!(vectors.insert(1, &[1.0; 3]), Err(other_model));
    assert_eq!(vectors.nearest(&[1.0; 3], 1), Err(other_model));
    for bad in [[0.0, 0.0], [f32::NAN, 1.0], [f32::INFINITY, 1.0]] {
        assert_eq!(vectors.insert(1, &bad), Err(Error::Direction));
    }
    assert_eq!(vectors.nearest(&[1.0, 0.0], 1).unwrap(), [(1, 1.0)]);
    // The squares of these do not fit an `f32`.
    vectors.insert(2, &[f32::MAX, f32::MAX]).unwrap();
}
