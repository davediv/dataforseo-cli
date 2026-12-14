//! DataForSEO's trimmed response.
//!
//! Appending `.ai` to the path of a Live or task-result endpoint makes the API return a
//! smaller JSON at no extra cost: empty fields removed and numbers rounded. It also lowers
//! the default `limit` and `depth` to 10 when the request does not set them. Generic calls
//! ask for it unless `--full` is given.

use dataforseo_client::catalogue::{Endpoint, Kind};

/// What the trimmed response changes, for help text and for `dfs describe`.
pub const NOTE: &str = "Generic calls request the trimmed response (the path with .ai \
                        appended): empty fields are removed, numbers are rounded, and limit \
                        and depth default to 10 unless the request sets them. --full \
                        requests the complete response instead.";

/// Whether the trimmed response exists for an endpoint: Live and task-result endpoints
/// have one, other kinds and the Appendix endpoints do not.
pub fn applies(endpoint: &Endpoint) -> bool {
    matches!(endpoint.kind(), Kind::Live | Kind::TaskResult) && endpoint.family() != "appendix"
}

/// The path that requests the trimmed response: `.ai` appended to the path, before its
/// query string if it has one. A task id at the end of the path comes before `.ai`.
pub fn suffixed(path: &str) -> String {
    match path.split_once('?') {
        Some((path, query)) => format!("{path}.ai?{query}"),
        None => format!("{path}.ai"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_suffix_goes_at_the_end_of_the_path_before_the_query() {
        assert_eq!(
            suffixed("serp/google/organic/live/advanced"),
            "serp/google/organic/live/advanced.ai"
        );
        assert_eq!(
            suffixed("serp/google/organic/task_get/advanced/0123"),
            "serp/google/organic/task_get/advanced/0123.ai"
        );
        assert_eq!(
            suffixed("a/task_get/b/0123?x=1"),
            "a/task_get/b/0123.ai?x=1"
        );
    }
}
