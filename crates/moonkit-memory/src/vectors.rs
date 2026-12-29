//! Embeddings held in memory, and the nearest to one.

use {
    crate::{Error, Result},
    std::{collections::HashMap, hash::Hash, num::NonZeroUsize},
};

/// Numbers multiplied at a time, which the compiler turns into SIMD.
const LANES: usize = 16;

/// Embeddings of one model by key, side by side in memory.
///
/// A search compares with each of them, so its answer is exact. That takes
/// a millisecond or two for ten thousand of 768 dimensions, where reading them
/// from a database takes tens. They take 4 bytes a dimension: 30 MB for as
/// many. The app fills it as it starts and changes it as it writes its
/// database.
#[derive(Clone, Debug)]
pub struct Vectors<K> {
    dimensions: NonZeroUsize,
    /// The key of each row.
    keys: Vec<K>,
    /// The row of each key.
    rows: HashMap<K, usize>,
    /// The rows, each of length one.
    values: Vec<f32>,
}

impl<K: Clone + Eq + Hash> Vectors<K> {
    #[must_use]
    pub fn new(dimensions: NonZeroUsize) -> Self {
        Self {
            dimensions,
            keys: Vec::new(),
            rows: HashMap::new(),
            values: Vec::new(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Adds `embedding`, or replaces the one of `key`. An error changes
    /// nothing.
    pub fn insert(&mut self, key: K, embedding: &[f32]) -> Result<()> {
        let unit = self.unit(embedding)?;
        let width = self.dimensions.get();
        if let Some(&row) = self.rows.get(&key) {
            if let Some(kept) = self.values.chunks_exact_mut(width).nth(row) {
                kept.copy_from_slice(&unit);
            }
            return Ok(());
        }
        self.rows.insert(key.clone(), self.keys.len());
        self.keys.push(key);
        self.values.extend_from_slice(&unit);
        Ok(())
    }

    /// Removes the embedding of `key`, and says whether there was one.
    pub fn remove(&mut self, key: &K) -> bool {
        let Some(row) = self.rows.remove(key) else {
            return false;
        };
        // The last row takes its place.
        let width = self.dimensions.get();
        let last = self.keys.len() - 1;
        self.keys.swap_remove(row);
        self.values.copy_within(last * width.., row * width);
        self.values.truncate(last * width);
        if let Some(moved) = self.keys.get(row) {
            self.rows.insert(moved.clone(), row);
        }
        true
    }

    /// At most `limit` keys nearest to `embedding`, the best first, with
    /// their cosine similarity, from -1 to 1.
    pub fn nearest(&self, embedding: &[f32], limit: usize) -> Result<Vec<(K, f32)>> {
        let unit = self.unit(embedding)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut scored: Vec<(f32, usize)> = self
            .values
            .chunks_exact(self.dimensions.get())
            .enumerate()
            .map(|(row, values)| (dot(&unit, values), row))
            .collect();
        let best = |a: &(f32, usize), b: &(f32, usize)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
        if scored.len() > limit {
            scored.select_nth_unstable_by(limit, best);
            scored.truncate(limit);
        }
        scored.sort_unstable_by(best);
        Ok(scored
            .into_iter()
            .filter_map(|(score, row)| Some((self.keys.get(row)?.clone(), score)))
            .collect())
    }

    /// `embedding` made of length one, so a dot product is the cosine.
    fn unit(&self, embedding: &[f32]) -> Result<Vec<f32>> {
        let expected = self.dimensions.get();
        if embedding.len() != expected {
            return Err(Error::Dimensions {
                expected,
                found: embedding.len(),
            });
        }
        // In `f64`, where the square of any `f32` fits.
        let squares: f64 = embedding.iter().map(|&x| f64::from(x).powi(2)).sum();
        let length = squares.sqrt();
        if !length.is_finite() || length == 0.0 {
            return Err(Error::Direction);
        }
        Ok(embedding
            .iter()
            .map(|&x| (f64::from(x) / length) as f32)
            .collect())
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    let (a_lanes, a_rest) = a.as_chunks::<LANES>();
    let (b_lanes, b_rest) = b.as_chunks::<LANES>();
    let mut sums = [0.0; LANES];
    for (a, b) in a_lanes.iter().zip(b_lanes) {
        for (sum, (a, b)) in sums.iter_mut().zip(a.iter().zip(b)) {
            *sum += a * b;
        }
    }
    let rest: f32 = a_rest.iter().zip(b_rest).map(|(a, b)| a * b).sum();
    sums.iter().sum::<f32>() + rest
}
