//! `dfs describe`: one endpoint's method, family, kind and parameters, from the built-in
//! catalogue. It needs no network and no credentials.
//!
//! The specification says nothing machine-readable about which parameters are required,
//! so neither does `describe`: each parameter's description says it where the API's
//! documentation does.

use std::fmt::Write as _;

use clap::Args;
use dataforseo_client::catalogue::{Catalogue, Endpoint, ParameterLocation, family_name};
use serde_json::{Value, json};

use crate::failure::Failure;
use crate::shell::Shell;
use crate::{output, suggest};

/// What the trimmed response changes, for an endpoint that has one.
const TRIMMED_NOTE: &str = "Generic calls request the trimmed response (the path with .ai \
                            appended): empty fields are removed, numbers are rounded, no \
                            cost is reported, and limit and depth default to 10 unless the \
                            request sets them. --full requests the complete response instead.";

/// How many paths an unknown path's error suggests.
const SUGGESTIONS: usize = 5;

/// The flags of `dfs describe`.
#[derive(Debug, Args)]
pub struct DescribeArgs {
    /// The endpoint's path as the API docs write it, without /v3/, such as
    /// serp/google/organic/live/advanced
    #[arg(value_name = "PATH")]
    pub path: String,
}

/// Runs `dfs describe`.
pub fn execute(args: DescribeArgs, shell: &mut Shell) -> Result<(), Failure> {
    let catalogue = Catalogue::embedded();
    let endpoint = catalogue
        .get(&args.path)
        .ok_or_else(|| unknown_path(catalogue, &args.path))?;
    output::print(shell, || readable(endpoint), || described(endpoint))
}

/// The failure for a path the catalogue does not hold, with the nearest paths it does.
fn unknown_path(catalogue: &Catalogue, path: &str) -> Failure {
    let nearest = suggest::paths(catalogue, path, SUGGESTIONS);
    Failure::usage(format!("{path} is not an endpoint in the catalogue")).with_hint(suggest::hint(
        &nearest,
        "Find endpoints by what they do with `dfs search <phrase>`.",
    ))
}

/// The endpoint as one JSON object.
///
/// `path`, `method`, `family`, `family_name`, `kind`, `description`, `trimmed` and
/// `parameters` are always there; `note` only for an endpoint with a trimmed response.
/// Each parameter has its `name`, `type` and `description`, the `items` type of an array
/// whose elements have one, and `in` for a parameter outside the JSON body.
fn described(endpoint: &Endpoint) -> Value {
    let parameters: Vec<Value> = endpoint
        .parameters()
        .iter()
        .map(|parameter| serde_json::to_value(parameter.as_ref()).unwrap_or(Value::Null))
        .collect();
    let trimmed = endpoint.has_trimmed_response();
    let mut described = json!({
        "path": endpoint.path(),
        "method": endpoint.method().as_str(),
        "family": endpoint.family(),
        "family_name": family_name(endpoint.family()),
        "kind": endpoint.kind().as_str(),
        "description": endpoint.description(),
        "trimmed": trimmed,
    });
    if trimmed {
        described["note"] = TRIMMED_NOTE.into();
    }
    described["parameters"] = parameters.into();
    described
}

/// The endpoint for a person: a heading, the description, the note, then each parameter
/// with its type and its description indented below it.
fn readable(endpoint: &Endpoint) -> String {
    let mut text = format!(
        "{}\n{} · {} · {}\n",
        endpoint.path(),
        endpoint.method(),
        family_name(endpoint.family()),
        endpoint.kind()
    );
    if !endpoint.description().is_empty() {
        text.push('\n');
        text.push_str(&indented(endpoint.description(), ""));
    }
    if endpoint.has_trimmed_response() {
        text.push('\n');
        text.push_str(TRIMMED_NOTE);
        text.push('\n');
    }
    if endpoint.parameters().is_empty() {
        text.push_str("\nNo parameters.\n");
        return text;
    }
    text.push_str("\nParameters:\n");
    for parameter in endpoint.parameters() {
        let mut kind = parameter.value_type.to_string();
        if let Some(items) = parameter.items {
            // Writing to a String cannot fail.
            let _ = write!(kind, " of {items}");
        }
        match parameter.location {
            ParameterLocation::Body => {}
            ParameterLocation::Path => kind.push_str(", in the path"),
            ParameterLocation::Query => kind.push_str(", in the query string"),
        }
        let _ = write!(text, "\n  {}  ({kind})\n", parameter.name);
        text.push_str(&indented(&parameter.description, "    "));
    }
    text
}

/// Each line of `text` with `prefix` before it.
fn indented(text: &str, prefix: &str) -> String {
    text.lines()
        .map(|line| format!("{prefix}{line}\n"))
        .collect()
}
