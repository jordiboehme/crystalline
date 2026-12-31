//! What a model must give before a graphics card may keep it.

use std::sync::LazyLock;

use serde::Deserialize;

/// How far a number of a vector from the card may be from the reference.
pub(crate) const CARD_VECTOR_LIMIT: f32 = 1e-4;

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

/// The largest difference between a number of the vectors and of the
/// reference. It is infinite when they do not have the same size, and no
/// number when one of them is none.
pub(crate) fn largest_difference(vectors: &[Vec<f32>], reference: &[Row]) -> f32 {
    let same_size = vectors.len() == reference.len()
        && vectors
            .iter()
            .zip(reference)
            .all(|(vector, row)| vector.len() == row.vector.len());
    if !same_size {
        return f32::INFINITY;
    }
    let expected = reference.iter().flat_map(|row| &row.vector);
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

/// What to say about vectors that differ this much, or `None` when they are
/// good.
pub(crate) fn wrong_vectors(difference: f32) -> Option<String> {
    let good = difference <= CARD_VECTOR_LIMIT;
    (!good).then(|| format!("webgpu vectors differ by {difference:.1e}"))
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
        assert_eq!(wrong_vectors(difference), None);
        assert_eq!(wrong_vectors(0.0), None);
    }

    #[test]
    fn vectors_over_the_limit_are_wrong_and_the_text_says_by_how_much() {
        let reference = [row(&[0.5, -0.5]), row(&[0.25, 0.75])];
        let far = [vec![0.5, -0.5], vec![0.2626, 0.75]];
        let difference = largest_difference(&far, &reference);
        assert_eq!(
            wrong_vectors(difference).as_deref(),
            Some("webgpu vectors differ by 1.3e-2")
        );
        assert!(wrong_vectors(CARD_VECTOR_LIMIT * 1.01).is_some());
    }

    #[test]
    fn vectors_that_are_no_numbers_or_of_another_size_are_wrong() {
        let reference = [row(&[0.5, -0.5]), row(&[0.25, 0.75])];
        for place in 0..4 {
            let mut vectors = [vec![0.5, -0.5], vec![0.25, 0.75]];
            vectors[place / 2][place % 2] = f32::NAN;
            let difference = largest_difference(&vectors, &reference);
            assert_eq!(
                wrong_vectors(difference).as_deref(),
                Some("webgpu vectors differ by NaN"),
                "{place}"
            );
        }
        let short = [vec![0.5, -0.5], vec![0.25]];
        assert_eq!(largest_difference(&short, &reference), f32::INFINITY);
        assert_eq!(largest_difference(&short[..1], &reference), f32::INFINITY);
        assert!(wrong_vectors(f32::INFINITY).is_some());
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
}
