//! A small seeded generator for the fixtures.
//!
//! The fixtures must be the same on each run and on each platform. Thus the
//! harness does not use a random source from the system.

/// SplitMix64. The sequence depends only on the seed.
pub(crate) struct Rng(u64);

impl Rng {
    /// Make a generator from a task id. Each task has its own sequence, so a
    /// new task does not change the fixtures of the other tasks.
    pub(crate) fn for_task(id: &str) -> Self {
        // FNV-1a, 64 bits.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in id.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Self(hash)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number from 0 to `bound - 1`. `bound` must be more than zero.
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    /// A number from `low` to `high`, with the two limits included.
    pub(crate) fn range(&mut self, low: usize, high: usize) -> usize {
        low + self.below(high - low + 1)
    }

    /// One item of `items`. `items` must not be empty.
    pub(crate) fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    /// Put `items` in a random order.
    pub(crate) fn shuffle<T>(&mut self, items: &mut [T]) {
        for last in (1..items.len()).rev() {
            items.swap(last, self.below(last + 1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sequence_depends_only_on_the_task_id() {
        let draw = |id: &str| {
            let mut rng = Rng::for_task(id);
            (0..8).map(|_| rng.below(1000)).collect::<Vec<_>>()
        };
        assert_eq!(draw("short-read-value"), draw("short-read-value"));
        assert_ne!(draw("short-read-value"), draw("short-find-count"));
    }

    #[test]
    fn range_keeps_its_limits_and_shuffle_keeps_the_items() {
        let mut rng = Rng::for_task("limits");
        for _ in 0..200 {
            assert!((3..=5).contains(&rng.range(3, 5)));
        }
        let mut items: Vec<usize> = (0..50).collect();
        rng.shuffle(&mut items);
        assert_ne!(items, (0..50).collect::<Vec<_>>());
        items.sort_unstable();
        assert_eq!(items, (0..50).collect::<Vec<_>>());
    }
}
