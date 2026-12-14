//! "Did you mean" suggestions: the known names nearest to one the user mistyped.

use strsim::levenshtein;

/// The candidates nearest to `input`, nearest first, at most `limit` of them.
///
/// Nearness is the edit distance, counted against the whole candidate and against its
/// first segments when the candidate is a `/`-separated path with more segments than
/// `input`: `serp/google/organik/live` is one edit from `serp/google/organic/live/advanced`.
/// A candidate further away than a third of `input`'s length (and at least 2 edits) is
/// not offered. Ties go to the shorter candidate, then to the alphabetically first.
pub fn nearest<'a>(
    input: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    limit: usize,
) -> Vec<&'a str> {
    let input = input.trim_matches('/');
    let threshold = (input.chars().count() / 3).max(2);
    let mut scored: Vec<(usize, &str)> = candidates
        .into_iter()
        .map(|candidate| (distance(input, candidate), candidate))
        .filter(|&(distance, _)| distance <= threshold)
        .collect();
    scored.sort_by(|a, b| (a.0, a.1.len(), a.1).cmp(&(b.0, b.1.len(), b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, candidate)| candidate)
        .collect()
}

/// The edit distance from `input` to `candidate` or, when shorter, to the start of
/// `candidate` with as many `/` segments as `input` has.
fn distance(input: &str, candidate: &str) -> usize {
    let whole = levenshtein(input, candidate);
    let segments = input.split('/').count();
    let start = candidate
        .match_indices('/')
        .nth(segments - 1)
        .map(|(index, _)| &candidate[..index]);
    match start {
        Some(start) => whole.min(levenshtein(input, start)),
        None => whole,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typo_suggests_the_name_it_was_meant_to_be() {
        let names = [
            "keyword",
            "keywords",
            "location_code",
            "language_code",
            "depth",
        ];

        assert_eq!(nearest("keywrd", names, 3), ["keyword", "keywords"]);
        assert_eq!(nearest("locaton_code", names, 3), ["location_code"]);
        assert!(nearest("zzzzzz", names, 3).is_empty());
    }

    #[test]
    fn a_path_is_matched_against_the_start_of_longer_paths() {
        let paths = [
            "serp/google/organic/live/advanced",
            "serp/google/organic/live/regular",
            "serp/google/organic/task_post",
            "serp/bing/organic/live/advanced",
            "backlinks/anchors/live",
        ];

        assert_eq!(
            nearest("serp/google/organik/live", paths, 2),
            [
                "serp/google/organic/live/regular",
                "serp/google/organic/live/advanced"
            ]
        );
        assert_eq!(
            nearest("/backlinks/anchor/live/", paths, 5),
            ["backlinks/anchors/live"]
        );
    }
}
