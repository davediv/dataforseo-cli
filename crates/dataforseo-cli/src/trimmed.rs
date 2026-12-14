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
