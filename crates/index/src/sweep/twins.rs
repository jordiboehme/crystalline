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
pub(super) const SCREEN_SLACK: f32 = 1e-4;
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
    /// The cap that stopped it, `0` when none did.
    pub cap: usize,
}

/// Cosine similarity in f64, `0.0` for a zero vector or mismatched widths:
/// a mismatch means two models' vectors met, and those must never score.
///
/// A NaN component gives NaN, which is the right answer rather than an
/// accident: NaN fails every threshold comparison, so a corrupt vector drops
/// its pairs instead of ranking them, and [`find_twins`] orders with
/// `total_cmp`, so one can never destabilize the sort.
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
/// the heap, having failed the threshold comparison first.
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

/// Appends `v` scaled to length one, or as zeros when it has no length.
pub(super) fn push_unit(units: &mut Vec<f32>, v: &[f32]) {
    let norm = v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
    units.extend(v.iter().map(|x| {
        if norm == 0.0 {
            0.0
        } else {
            (f64::from(*x) / norm) as f32
        }
    }));
}

/// Screens every pair with a f32 dot product on all cores and hands each one
/// that may reach the threshold to `score`.
fn screen_on_cpu(
    present: &[(usize, &[f32])],
    options: &SweepOptions,
    score: impl Fn(&mut BinaryHeap<Reverse<Ranked>>, usize, usize) + Sync,
) -> BinaryHeap<Reverse<Ranked>> {
    // Unit vectors in one buffer, so screening a pair is one f32 dot product
    // rather than three f64 sums.
    let mut units: Vec<f32> = Vec::with_capacity(present.iter().map(|(_, v)| v.len()).sum());
    let mut starts = Vec::with_capacity(present.len() + 1);
    starts.push(0);
    for (_, v) in present {
        push_unit(&mut units, v);
        starts.push(units.len());
    }
    let unit = |p: usize| &units[starts[p]..starts[p + 1]];
    let floor = options.twin_threshold as f32 - SCREEN_SLACK;

    // Each worker keeps its own min-heap, and rank is a total order, so
    // merging them gives the same pairs however the rows were shared out.
    (0..present.len())
        .into_par_iter()
        .fold(BinaryHeap::new, |mut best, pi| {
            let unit_a = unit(pi);
            for pj in pi + 1..present.len() {
                let unit_b = unit(pj);
                if unit_a.len() == unit_b.len() && dot(unit_a, unit_b) >= floor {
                    score(&mut best, pi, pj);
                }
            }
            best
        })
        .reduce(BinaryHeap::new, |mut all, part| {
            for Reverse(pair) in part {
                retain(&mut all, pair, options.max_twin_pairs);
            }
            all
        })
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
    // A dedicated graphics card compares far more than the processor can, so
    // it has a cap of its own.
    #[cfg(feature = "gpu-twins")]
    let on_gpu = super::twins_gpu::takes(present.len());
    #[cfg(not(feature = "gpu-twins"))]
    let on_gpu = false;
    let cap = if on_gpu {
        options.max_twin_vectors.max(options.gpu_max_twin_vectors)
    } else {
        options.max_twin_vectors
    };
    if present.len() > cap {
        out.capped = true;
        out.cap = cap;
        return out;
    }

    // Scores a pair the screen let through, `present[pi]` and `present[pj]`.
    // The order pairs arrive in does not matter: rank is a total order.
    let score = |best: &mut BinaryHeap<Reverse<Ranked>>, pi: usize, pj: usize| {
        let ((i, a), (j, b)) = (present[pi], present[pj]);
        // A width mismatch is a model swap caught mid-backfill: the two
        // vectors live in different spaces, so there is no angle between
        // them to measure.
        if a.len() != b.len() {
            return;
        }
        let sim = cosine(a, b);
        if sim < options.twin_threshold || !keep(i, j) {
            return;
        }
        let pair = Ranked(TwinPair {
            a: i,
            b: j,
            cosine: sim,
        });
        retain(best, pair, options.max_twin_pairs);
    };

    // `None` without a card for this set, or when its screen did not finish:
    // whatever it had gathered is dropped.
    #[cfg(feature = "gpu-twins")]
    let screened = on_gpu
        .then(|| {
            let slices: Vec<&[f32]> = present.iter().map(|&(_, v)| v).collect();
            let mut best = BinaryHeap::new();
            super::twins_gpu::screen(&slices, options.twin_threshold, |pi, pj| {
                score(&mut best, pi, pj)
            })
            .then_some(best)
        })
        .flatten();
    #[cfg(not(feature = "gpu-twins"))]
    let screened: Option<BinaryHeap<Reverse<Ranked>>> = None;

    let best = match screened {
        Some(best) => best,
        // The processor's own cap applies.
        None if present.len() > options.max_twin_vectors => {
            out.capped = true;
            out.cap = options.max_twin_vectors;
            return out;
        }
        None => screen_on_cpu(&present, options, score),
    };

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

    #[test]
    fn the_screen_loses_no_pair_and_scores_each_as_cosine_does() {
        // Widths on both sides of the lane size, mixed in one set.
        let mut owned = vectors(600, 64);
        owned.extend(vectors(200, 23));
        owned.push(vec![0.0; 64]);
        let refs: Vec<Option<&[f32]>> = owned.iter().map(|v| Some(v.as_slice())).collect();
        let options = SweepOptions::default();
        let mut want = Vec::new();
        for a in 0..owned.len() {
            for b in a + 1..owned.len() {
                let sim = cosine(&owned[a], &owned[b]);
                if sim >= options.twin_threshold {
                    want.push(TwinPair { a, b, cosine: sim });
                }
            }
        }
        want.sort_by(|x, y| {
            y.cosine
                .total_cmp(&x.cosine)
                .then((x.a, x.b).cmp(&(y.a, y.b)))
        });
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
}
