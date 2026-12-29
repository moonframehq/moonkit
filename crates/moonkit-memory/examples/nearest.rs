//! How long the nearest of many embeddings take to find on this computer:
//!
//! ```sh
//! cargo run --release -p moonkit-memory --example nearest
//! ```

use {
    moonkit_memory::{Result, Vectors},
    std::{hint::black_box, num::NonZeroUsize, time::Instant},
};

const DIMENSIONS: NonZeroUsize = match NonZeroUsize::new(768) {
    Some(dimensions) => dimensions,
    None => NonZeroUsize::MIN,
};
const SEARCHES: usize = 101;

fn main() -> Result<()> {
    let mut state = 1_u64;
    let mut embedding = || -> Vec<f32> {
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % 1000) as f32 / 1000.0 - 0.5
        };
        (0..DIMENSIONS.get()).map(|_| next()).collect()
    };
    for count in [1_000, 10_000, 100_000] {
        let mut vectors = Vectors::new(DIMENSIONS);
        for key in 0..count {
            vectors.insert(key, &embedding())?;
        }
        let query = embedding();
        let mut times = Vec::with_capacity(SEARCHES);
        for _ in 0..SEARCHES {
            let start = Instant::now();
            black_box(vectors.nearest(black_box(&query), 10)?);
            times.push(start.elapsed());
        }
        times.sort_unstable();
        let (median, worst) = (times[SEARCHES / 2], times[SEARCHES * 95 / 100]);
        println!("{count:>7} embeddings: median {median:.2?}, 95th percentile {worst:.2?}");
    }
    Ok(())
}
