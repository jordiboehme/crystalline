//! What a model must give before ONNX Runtime may keep it, on a graphics card
//! or on the CPU.

use std::sync::LazyLock;

use serde::Deserialize;

/// How far a number of a vector from the card may be from the reference.
pub(crate) const CARD_VECTOR_LIMIT: f32 = 1e-4;

/// The same for ONNX Runtime on the CPU, which counts as candle does there.
/// It was off by 1.2e-6.
pub(crate) const CPU_VECTOR_LIMIT: f32 = 1e-5;

/// A text and the vector it must give.
#[derive(Debug, Deserialize)]
pub(crate) struct Row {
    pub(crate) text: String,
    pub(crate) vector: Vec<f32>,
}

/// The reference of the granite embedding model, one list for each call: the
/// five short texts together, then one that is cut at the longest length the
/// model gets, because a card runs long rows with other shaders.
pub(crate) fn embedding_reference() -> &'static [Vec<Row>] {
    #[derive(Deserialize)]
    struct Fixture {
        items: Vec<Row>,
        edge_items: Vec<Row>,
    }
    static REFERENCE: LazyLock<[Vec<Row>; 2]> = LazyLock::new(|| {
        let text = include_str!("../../tests/fixtures/granite-parity.json");
        let mut fixture: Fixture = serde_json::from_str(text).expect("the file is part of us");
        // The other one is the empty text.
        fixture.edge_items.retain(|row| !row.text.is_empty());
        [fixture.items, fixture.edge_items]
    });
    &*REFERENCE
}

/// How far a logit of the contradiction model may be from the reference. A
/// real card was off by 1.3e-5, the CPU by 1.8e-5.
pub(crate) const LOGIT_LIMIT: f32 = 1e-3;

/// A pair of lines and the logits it must give.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Pair {
    pub(crate) label: String,
    pub(crate) premise: String,
    pub(crate) hypothesis: String,
    pub(crate) logits: Vec<f32>,
}

/// The pairs a card must score: a contradiction, an unrelated pair and the
/// same fact twice, the three whose scores are the nearest to the line of a
/// finding (0.9617, 0.9683 and 0.8393 beside 0.95), and two long ones,
/// because a card runs long rows with other shaders. [`longest_pair`] is one
/// more.
const CARD_PAIRS: [&str; 8] = [
    "en-version",
    "en-unrelated",
    "mixed-same",
    "en-entity",
    "de-number",
    "de-compound",
    "en-long",
    "de-long-cut",
];

/// The reference of the contradiction model for a load on a card.
pub(crate) fn contradiction_reference() -> &'static [Pair] {
    static REFERENCE: LazyLock<Vec<Pair>> = LazyLock::new(|| {
        let mut pairs = every_pair();
        pairs.retain(|pair| CARD_PAIRS.contains(&pair.label.as_str()));
        pairs.push(longest_pair());
        pairs
    });
    &REFERENCE
}

/// Two lines that are both cut at the longest length a line may have, so the
/// pair is as long as one can be. The logits are those of the pinned file
/// through ONNX Runtime 1.32.0 on the CPU, which gives the logits of every
/// pair in the reference file within 1e-4.
pub(crate) fn longest_pair() -> Pair {
    let line =
        |version: &str| format!("The build uses Node {version} on every machine. ").repeat(40);
    Pair {
        label: "longest".to_string(),
        premise: line("18"),
        hypothesis: line("20"),
        logits: vec![-0.274_717_27, 0.055_082_72, 0.084_647_74],
    }
}

/// Every pair of the reference file.
pub(crate) fn every_pair() -> Vec<Pair> {
    #[derive(Deserialize)]
    struct Fixture {
        pairs: Vec<Pair>,
    }
    let text = include_str!("../../tests/fixtures/nli-parity-mdeberta-v3-base-xnli-2mil7.json");
    let fixture: Fixture = serde_json::from_str(text).expect("the file is part of us");
    fixture.pairs
}

/// The largest difference between a number of the vectors and of the
/// reference. It is infinite when they do not have the same size, and no
/// number when one of them is none.
pub(crate) fn largest_difference(vectors: &[Vec<f32>], reference: &[Row]) -> f32 {
    difference(vectors, reference.iter().map(|row| &row.vector))
}

/// [`largest_difference`] for the logits of the contradiction model.
pub(crate) fn largest_logit_difference(logits: &[Vec<f32>], reference: &[Pair]) -> f32 {
    difference(logits, reference.iter().map(|pair| &pair.logits))
}

fn difference<'a>(
    vectors: &[Vec<f32>],
    reference: impl ExactSizeIterator<Item = &'a Vec<f32>> + Clone,
) -> f32 {
    let same_size = vectors.len() == reference.len()
        && vectors
            .iter()
            .zip(reference.clone())
            .all(|(vector, row)| vector.len() == row.len());
    if !same_size {
        return f32::INFINITY;
    }
    let expected = reference.flatten();
    vectors
        .iter()
        .flatten()
        .zip(expected)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, larger)
}

/// The larger one. `f32::max` would drop what is no number.
pub(crate) fn larger(a: f32, b: f32) -> f32 {
    if a.is_nan() || a > b { a } else { b }
}

/// What to say about vectors of `engine` that differ this much, or `None`
/// when they are within `limit`.
pub(crate) fn wrong_vectors(engine: &str, difference: f32, limit: f32) -> Option<String> {
    let good = difference <= limit;
    (!good).then(|| format!("{engine} vectors differ by {difference:.1e}"))
}

/// What to say about logits of `engine` that are too far from their
/// reference, or `None` when they are good. They are not when a pair is on
/// the other side of `line` than its reference either: `score` makes its score
/// of its logits. No pair of [`contradiction_reference`] is so near to the
/// line that this happens within [`LOGIT_LIMIT`], so there it guards
/// against a wider limit or another reference. Without a reference nothing is
/// good.
pub(crate) fn wrong_logits(
    engine: &str,
    logits: &[Vec<f32>],
    reference: &[Pair],
    score: impl Fn(&[f32]) -> f32,
    line: f32,
) -> Option<String> {
    if reference.is_empty() {
        return Some(format!("{engine} logits have no reference"));
    }
    let difference = largest_logit_difference(logits, reference);
    let good = difference <= LOGIT_LIMIT;
    if !good {
        return Some(format!("{engine} logits differ by {difference:.1e}"));
    }
    let changed = logits
        .iter()
        .zip(reference)
        .any(|(row, pair)| (score(row) >= line) != (score(&pair.logits) >= line));
    changed.then(|| {
        format!("{engine} logits differ by {difference:.1e}, and a pair changed sides at {line}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(vector: &[f32]) -> Row {
        Row {
            text: String::new(),
            vector: vector.to_vec(),
        }
    }

    #[test]
    fn vectors_within_the_limit_are_good() {
        let reference = [row(&[0.5, -0.5]), row(&[0.25, 0.75])];
        let near = [vec![0.5, -0.50005], vec![0.25, 0.75]];
        let difference = largest_difference(&near, &reference);
        assert!((4e-5..6e-5).contains(&difference), "{difference}");
        assert_eq!(wrong_vectors("webgpu", difference, CARD_VECTOR_LIMIT), None);
        assert_eq!(wrong_vectors("webgpu", 0.0, CARD_VECTOR_LIMIT), None);
    }

    #[test]
    fn vectors_over_the_limit_are_wrong_and_the_text_says_by_how_much() {
        let reference = [row(&[0.5, -0.5]), row(&[0.25, 0.75])];
        let far = [vec![0.5, -0.5], vec![0.2626, 0.75]];
        let difference = largest_difference(&far, &reference);
        assert_eq!(
            wrong_vectors("webgpu", difference, CARD_VECTOR_LIMIT).as_deref(),
            Some("webgpu vectors differ by 1.3e-2")
        );
        assert!(wrong_vectors("webgpu", CARD_VECTOR_LIMIT * 1.01, CARD_VECTOR_LIMIT).is_some());
    }

    #[test]
    fn vectors_that_are_no_numbers_or_of_another_size_are_wrong() {
        let reference = [row(&[0.5, -0.5]), row(&[0.25, 0.75])];
        for place in 0..4 {
            let mut vectors = [vec![0.5, -0.5], vec![0.25, 0.75]];
            vectors[place / 2][place % 2] = f32::NAN;
            let difference = largest_difference(&vectors, &reference);
            assert_eq!(
                wrong_vectors("webgpu", difference, CARD_VECTOR_LIMIT).as_deref(),
                Some("webgpu vectors differ by NaN"),
                "{place}"
            );
        }
        let short = [vec![0.5, -0.5], vec![0.25]];
        assert_eq!(largest_difference(&short, &reference), f32::INFINITY);
        assert_eq!(largest_difference(&short[..1], &reference), f32::INFINITY);
        assert!(wrong_vectors("webgpu", f32::INFINITY, CARD_VECTOR_LIMIT).is_some());
    }

    #[test]
    fn the_reference_has_five_short_texts_and_a_long_one() {
        let [short, long] = embedding_reference() else {
            panic!("two calls")
        };
        assert_eq!((short.len(), long.len()), (5, 1));
        assert!(long[0].text.len() > 2500);
        for row in short.iter().chain(long) {
            assert_eq!(row.vector.len(), 384);
        }
    }

    fn pairs(logits: &[[f32; 3]]) -> Vec<Pair> {
        let pair = |row: &[f32; 3]| Pair {
            label: String::new(),
            premise: String::new(),
            hypothesis: String::new(),
            logits: row.to_vec(),
        };
        logits.iter().map(pair).collect()
    }

    /// The last logit is the score.
    fn last(row: &[f32]) -> f32 {
        row[2]
    }

    #[test]
    fn the_load_check_refuses_logits_too_far_off() {
        let reference = pairs(&[[1.0, 2.0, 0.5], [3.0, -1.0, 0.99]]);
        let check = |by: f32| {
            let logits = [vec![1.0, 2.0, 0.5], vec![3.0 + by, -1.0, 0.99]];
            wrong_logits("webgpu", &logits, &reference, last, 0.95)
        };
        assert_eq!(check(0.0), None);
        assert_eq!(check(-0.0009), None);
        assert_eq!(
            check(0.0126).as_deref(),
            Some("webgpu logits differ by 1.3e-2")
        );
        assert_eq!(
            check(f32::NAN).as_deref(),
            Some("webgpu logits differ by NaN")
        );
        let short = [vec![1.0, 2.0, 0.5]];
        assert!(wrong_logits("webgpu", &short, &reference, last, 0.95).is_some());
        // Nothing to compare with is no proof.
        assert_eq!(
            wrong_logits("onnx runtime", &[], &[], last, 0.95).as_deref(),
            Some("onnx runtime logits have no reference")
        );
    }

    #[test]
    fn the_load_check_refuses_a_pair_that_changed_sides() {
        let reference = pairs(&[[0.0, 0.0, 0.9502], [0.0, 0.0, 0.9498]]);
        let check = |scores: [f32; 2]| {
            let logits = scores.map(|score| vec![0.0, 0.0, score]);
            wrong_logits("webgpu", &logits, &reference, last, 0.95)
        };
        assert_eq!(check([0.9508, 0.949]), None);
        for scores in [[0.9499, 0.9498], [0.9502, 0.9501]] {
            let why = check(scores).unwrap();
            assert!(why.contains("a pair changed sides at 0.95"), "{why}");
            assert!(why.starts_with("webgpu logits differ by "), "{why}");
        }
    }

    #[test]
    fn the_contradiction_reference_has_nine_pairs_short_and_long() {
        let pairs = contradiction_reference();
        assert_eq!(pairs.len(), 9);
        assert_eq!(every_pair().len(), 21);
        assert!(pairs.iter().all(|pair| pair.logits.len() == 3));
        let characters = |pair: &Pair| pair.premise.len() + pair.hypothesis.len();
        assert!(pairs.iter().any(|pair| characters(pair) < 60));
        assert!(pairs.iter().any(|pair| characters(pair) > 2000));
    }
}
