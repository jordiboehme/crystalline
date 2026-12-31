//! `V301`'s semantic twin finder.
//!
//! `V201` finds copies: bodies that share word 3-grams. Two engrams that say
//! the same thing in different words share none, so the lexical pass cannot
//! see them. This pass compares what the embedding model saw: each engram's
//! lead vector, the embedding of its first chunk (title, description and
//! opening body), all pairs, cosine at or above the twin threshold.
//!
//! Three bounds keep it honest about cost. All-pairs is quadratic, so a scope
//! over [`super::MAX_TWIN_VECTORS`] vectors is reported and skipped rather
//! than run; a dense scope under that ceiling could still clear the threshold
//! on millions of pairs, so only the best [`super::MAX_TWIN_PAIRS`] are ever
//! retained; and what comes back is sorted closest first, so the caller takes
//! its finding cap off the top.
//!
//! What this is not: a contradiction detector. Two texts close in embedding
//! space agree about their topic and nothing else; `V302` names a possible
//! contradiction a model read, and `V301` still only says two engrams are
//! about the same thing.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rayon::prelude::*;

use super::SweepOptions;

/// How far under the threshold the f32 screen reaches. Every pair it lets
/// through is scored by [`cosine`], so the slack costs time and never a result.
const SCREEN_SLACK: f32 = 1e-4;
/// The width of the screen's inner loop, sized for the compiler to use vector
/// instructions.
const LANES: usize = 16;

/// One pair over the threshold, as indices into the caller's vector list.
#[derive(Debug, Clone, PartialEq)]
pub struct TwinPair {
    /// The lower index of the pair.
    pub a: usize,
    /// The higher index of the pair.
    pub b: usize,
    /// The cosine similarity of the two lead vectors.
    pub cosine: f64,
}

/// The result of one pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TwinPairs {
    /// Every pair at or above the threshold, cosine descending then `(a, b)`
    /// ascending, so the order is the same on every run.
    pub pairs: Vec<TwinPair>,
    /// How many vectors were present (not `None`).
    pub compared: usize,
    /// Whether the vector cap stopped the pass before it compared anything.
    pub capped: bool,
}

/// Cosine similarity in f64, `0.0` for a zero vector or mismatched widths:
/// a mismatch means two models' vectors met, and those must never score.
///
/// A NaN component gives NaN, which is the right answer rather than an
/// accident: it is at or above no threshold, so [`find_twins`] drops the pairs
/// of a corrupt vector instead of ranking them.
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// A pair ordered the way the result is: greater is closer to the front, so
/// the highest cosine wins and an exact tie goes to the lower `(a, b)`.
///
/// Wrapping [`TwinPair`] rather than ordering it directly keeps the public
/// type a plain record: the ranking is this module's retention policy, not a
/// property of a pair. `Eq` is sound here because a NaN cosine never reaches
/// the heap, [`find_twins_where`] drops it first.
#[derive(Debug, Clone, PartialEq)]
struct Ranked(TwinPair);

impl Eq for Ranked {}

impl Ord for Ranked {
    fn cmp(&self, other: &Ranked) -> std::cmp::Ordering {
        self.0
            .cosine
            .total_cmp(&other.0.cosine)
            .then_with(|| (other.0.a, other.0.b).cmp(&(self.0.a, self.0.b)))
    }
}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Ranked) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Adds `pair`, keeping at most `max` and dropping the weakest.
fn retain(best: &mut BinaryHeap<Reverse<Ranked>>, pair: Ranked, max: usize) {
    if best.len() < max {
        best.push(Reverse(pair));
    } else if let Some(Reverse(weakest)) = best.peek()
        && pair > *weakest
    {
        best.pop();
        best.push(Reverse(pair));
    }
}

/// The f32 dot product of two slices of one width.
#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let (a_chunks, a_rest) = a.as_chunks::<LANES>();
    let (b_chunks, b_rest) = b.as_chunks::<LANES>();
    let mut lanes = [0.0f32; LANES];
    for (x, y) in a_chunks.iter().zip(b_chunks) {
        for k in 0..LANES {
            lanes[k] += x[k] * y[k];
        }
    }
    let rest: f32 = a_rest.iter().zip(b_rest).map(|(x, y)| x * y).sum();
    lanes.iter().sum::<f32>() + rest
}

/// The best pairs of present vectors at or above `options.twin_threshold`,
/// closest first. An absent vector (`None`) takes part in nothing; the indices
/// in the result index `vectors`, so a caller keeps its own alignment.
///
/// At most `options.max_twin_pairs` pairs come back, and the guard discards
/// from the **bottom**: what is dropped is always further from the front than
/// what is kept, so a bounded run is a prefix of the unbounded one and the
/// caller's queue is unchanged. That is why no truncation line is owed for it,
/// where the vector cap - which skips the pass whole - reports one.
pub fn find_twins(vectors: &[Option<&[f32]>], options: &SweepOptions) -> TwinPairs {
    find_twins_where(vectors, options, |_, _| true)
}

/// [`find_twins`] with a pair filter applied inside the walk, before the
/// retention guard: a pair `keep(a, b)` refuses (indices into `vectors`, `a`
/// the lower) takes no slot, so it can never evict a pair the caller wants.
/// The contradiction check passes its validity-window rule here.
pub fn find_twins_where(
    vectors: &[Option<&[f32]>],
    options: &SweepOptions,
    keep: impl Fn(usize, usize) -> bool + Sync,
) -> TwinPairs {
    // Carrying the slice alongside its index keeps the `Option` out of the
    // inner loop, which runs up to `max_twin_vectors` squared over two times.
    let present: Vec<(usize, &[f32])> = vectors
        .iter()
        .enumerate()
        .filter_map(|(i, v)| v.map(|slice| (i, slice)))
        .collect();
    let mut out = TwinPairs {
        compared: present.len(),
        ..TwinPairs::default()
    };
    if present.len() > options.max_twin_vectors {
        out.capped = true;
        return out;
    }

    // Unit vectors in one buffer, so screening a pair is one f32 dot product
    // rather than three f64 sums.
    let mut units: Vec<f32> = Vec::with_capacity(present.iter().map(|(_, v)| v.len()).sum());
    let mut starts = Vec::with_capacity(present.len() + 1);
    starts.push(0);
    for (_, v) in &present {
        let norm = v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
        units.extend(v.iter().map(|x| {
            if norm == 0.0 {
                0.0
            } else {
                (f64::from(*x) / norm) as f32
            }
        }));
        starts.push(units.len());
    }
    let unit = |p: usize| &units[starts[p]..starts[p + 1]];
    let floor = options.twin_threshold as f32 - SCREEN_SLACK;

    // A min-heap on rank, so the weakest retained pair is always the one at
    // the top and the one a better pair evicts. Each worker keeps its own, and
    // rank is a total order, so merging them gives the same pairs however the
    // rows were shared out.
    let best = (0..present.len())
        .into_par_iter()
        .fold(BinaryHeap::new, |mut best, pi| {
            let (i, a) = present[pi];
            let unit_a = unit(pi);
            for (pj, &(j, b)) in present.iter().enumerate().skip(pi + 1) {
                // A width mismatch is a model swap caught mid-backfill: the
                // two vectors live in different spaces, so there is no angle
                // between them to measure.
                if a.len() != b.len() || dot(unit_a, unit(pj)) < floor {
                    continue;
                }
                let sim = cosine(a, b);
                // NaN is on neither side of a threshold, so it is asked for.
                if sim.is_nan() || sim < options.twin_threshold || !keep(i, j) {
                    continue;
                }
                let pair = Ranked(TwinPair {
                    a: i,
                    b: j,
                    cosine: sim,
                });
                retain(&mut best, pair, options.max_twin_pairs);
            }
            best
        })
        .reduce(BinaryHeap::new, |mut all, part| {
            for Reverse(pair) in part {
                retain(&mut all, pair, options.max_twin_pairs);
            }
            all
        });

    // Ascending by `Reverse` is descending by rank, which is the order the
    // caller takes its findings off the front of.
    out.pairs = best
        .into_sorted_vec()
        .into_iter()
        .map(|Reverse(Ranked(pair))| pair)
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pseudo-random vectors of `dims` with near copies planted among them.
    fn vectors(len: usize, dims: usize) -> Vec<Vec<f32>> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        };
        let mut out: Vec<Vec<f32>> = (0..len)
            .map(|_| (0..dims).map(|_| next()).collect())
            .collect();
        for i in (7..len).step_by(11) {
            out[i] = out[i - 7].iter().map(|x| x + next() * 0.05).collect();
        }
        out
    }

    /// Every pair at or above the threshold that `keep` lets through, scored
    /// by [`cosine`] alone and in the order of the result.
    fn by_every_pair(
        owned: &[Vec<f32>],
        threshold: f64,
        keep: impl Fn(usize, usize) -> bool,
    ) -> Vec<TwinPair> {
        let mut want = Vec::new();
        for a in 0..owned.len() {
            for b in a + 1..owned.len() {
                let sim = cosine(&owned[a], &owned[b]);
                if sim >= threshold && keep(a, b) {
                    want.push(TwinPair { a, b, cosine: sim });
                }
            }
        }
        want.sort_by(|x, y| {
            y.cosine
                .total_cmp(&x.cosine)
                .then((x.a, x.b).cmp(&(y.a, y.b)))
        });
        want
    }

    fn present(owned: &[Vec<f32>]) -> Vec<Option<&[f32]>> {
        owned.iter().map(|v| Some(v.as_slice())).collect()
    }

    #[test]
    fn the_screen_loses_no_pair_and_scores_each_as_cosine_does() {
        // Widths on both sides of the lane size, mixed in one set.
        let mut owned = vectors(600, 64);
        owned.extend(vectors(200, 23));
        owned.push(vec![0.0; 64]);
        let refs = present(&owned);
        let options = SweepOptions::default();
        let want = by_every_pair(&owned, options.twin_threshold, |_, _| true);
        assert!(want.len() > 20);
        assert_eq!(find_twins(&refs, &options).pairs, want);
        // A bounded run is a prefix of the unbounded one, on any thread count.
        let bounded = SweepOptions {
            max_twin_pairs: 10,
            ..SweepOptions::default()
        };
        for threads in [1, 3, 8] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            assert_eq!(
                pool.install(|| find_twins(&refs, &bounded)).pairs,
                want[..10]
            );
        }
    }

    #[test]
    fn a_filtered_run_at_the_models_width_finds_what_every_pair_finds() {
        let owned = vectors(300, 384);
        let refs = present(&owned);
        let options = SweepOptions::default();
        let keep = |a: usize, b: usize| !(a + b).is_multiple_of(3);
        let all = by_every_pair(&owned, options.twin_threshold, |_, _| true);
        let want = by_every_pair(&owned, options.twin_threshold, keep);
        assert!(want.len() > 10 && want.len() < all.len());
        assert_eq!(find_twins_where(&refs, &options, keep).pairs, want);
        // A refused pair takes no slot from one the caller wants.
        let bounded = SweepOptions {
            max_twin_pairs: 5,
            ..SweepOptions::default()
        };
        assert_eq!(find_twins_where(&refs, &bounded, keep).pairs, want[..5]);
    }

    #[test]
    fn a_pair_right_at_the_threshold_is_a_twin_and_one_just_under_it_is_not() {
        let owned = vectors(120, 384);
        let refs = present(&owned);
        let planted = by_every_pair(&owned, SweepOptions::default().twin_threshold, |_, _| true);
        assert!(planted.len() > 5);
        for pair in planted {
            let at = |twin_threshold: f64| {
                let options = SweepOptions {
                    twin_threshold,
                    ..SweepOptions::default()
                };
                find_twins(&refs, &options).pairs.contains(&pair)
            };
            assert!(at(pair.cosine), "{pair:?}");
            assert!(!at(pair.cosine.next_up()), "{pair:?}");
        }
    }

    #[test]
    fn a_vector_with_nan_in_it_is_nobodys_twin() {
        let owned = [
            vec![f32::NAN, 0.0],
            vec![1.0, 0.0],
            vec![1.0, 0.0],
            vec![f32::INFINITY, 0.0],
        ];
        let found = find_twins(&present(&owned), &SweepOptions::default());
        assert_eq!(found.compared, 4);
        assert_eq!(
            found.pairs,
            [TwinPair {
                a: 1,
                b: 2,
                cosine: 1.0
            }]
        );
    }
}
