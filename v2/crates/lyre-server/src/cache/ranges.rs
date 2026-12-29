use std::ops::Range;

use serde::{Deserialize, Serialize};

/// The parts of a file that are present: in order, never empty, and never
/// touching one another.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    pub fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let first = self.0.partition_point(|r| r.1 < start);
        let last = self.0.partition_point(|r| r.0 <= end);
        let joined = match self.0.get(first..last) {
            Some([a, .., b]) => (start.min(a.0), end.max(b.1)),
            Some([only]) => (start.min(only.0), end.max(only.1)),
            _ => (start, end),
        };
        self.0.splice(first..last, [joined]);
    }

    /// Where the stretch that holds the byte `at` ends.
    pub fn end_from(&self, at: u64) -> Option<u64> {
        let next = self.0.partition_point(|r| r.1 <= at);
        self.0.get(next).filter(|r| r.0 <= at).map(|r| r.1)
    }

    /// The first missing stretch at or after `at`.
    pub fn gap_from(&self, at: u64, size: u64) -> Option<Range<u64>> {
        let start = self.end_from(at).unwrap_or(at);
        let next = self.0.partition_point(|r| r.1 <= start);
        let end = self.0.get(next).map_or(size, |r| r.0).min(size);
        (start < end).then_some(start..end)
    }

    pub fn total(&self) -> u64 {
        self.0.iter().map(|r| r.1 - r.0).sum()
    }

    pub fn end(&self) -> u64 {
        self.0.last().map_or(0, |r| r.1)
    }

    /// False for what no `insert` could have built.
    pub fn is_sound(&self) -> bool {
        self.0.iter().all(|r| r.0 < r.1) && self.0.windows(2).all(|w| w[0].1 < w[1].0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compares against one flag per byte, for every small insert sequence.
    #[test]
    fn agrees_with_a_map_of_single_bytes() {
        const SIZE: u64 = 7;
        let spans: Vec<(u64, u64)> = (0..=SIZE)
            .flat_map(|a| (a..=SIZE).map(move |b| (a, b)))
            .collect();
        for &first in &spans {
            for &second in &spans {
                for &third in &spans {
                    let mut ranges = Ranges::default();
                    let mut bytes = [false; SIZE as usize];
                    for (a, b) in [first, second, third] {
                        ranges.insert(a, b);
                        bytes[a as usize..b as usize].fill(true);
                    }
                    let case = format!("{first:?} {second:?} {third:?}: {ranges:?}");
                    assert!(ranges.is_sound(), "{case}");
                    let run = |at: usize, wanted: bool| {
                        let rest = bytes[at..].iter();
                        at + rest.take_while(|&&b| b == wanted).count()
                    };
                    assert_eq!(
                        ranges.total(),
                        bytes.iter().filter(|b| **b).count() as u64,
                        "{case}"
                    );
                    for at in 0..SIZE as usize {
                        let end = bytes[at].then(|| run(at, true) as u64);
                        assert_eq!(ranges.end_from(at as u64), end, "{at} in {case}");
                        let start = run(at, true);
                        let gap =
                            (start < bytes.len()).then(|| start as u64..run(start, false) as u64);
                        assert_eq!(ranges.gap_from(at as u64, SIZE), gap, "{at} in {case}");
                    }
                }
            }
        }
    }
}
