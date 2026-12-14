//! `dfs describe`: one endpoint's method, family, kind and parameters, from the built-in
//! catalogue. It needs no network and no credentials.
//!
//! The specification says nothing machine-readable about which parameters are required,
//! so neither does `describe`: each parameter's description says it where the API's
//! documentation does.

use clap::Args;
use dataforseo_client::catalogue::{Catalogue, Endpoint, ParameterLocation, family_name};
use serde_json::{Map, Value};

use crate::failure::Failure;
use crate::shell::Shell;
use crate::{output, suggest, trimmed};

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
    if shell.stdout_is_terminal() {
        shell.write_data(&readable(endpoint))
    } else {
        output::json(shell, &Value::Object(described(endpoint)))
    }
}

/// The failure for a path the catalogue does not hold, with the nearest paths it does.
pub fn unknown_path(catalogue: &Catalogue, path: &str) -> Failure {
    let failure = Failure::usage(format!("{path} is not an endpoint in the catalogue"));
    let paths = catalogue.endpoints().iter().map(Endpoint::path);
    let nearest = suggest::nearest(path, paths, SUGGESTIONS);
    let search = "Find endpoints by what they do with `dfs search <phrase>`.";
    if nearest.is_empty() {
        failure.with_hint(search)
    } else {
        failure.with_hint(format!("Did you mean: {}?\n{search}", nearest.join(", ")))
    }
}

/// The endpoint as one JSON object.
///
/// `path`, `method`, `family`, `family_name`, `kind`, `description`, `trimmed` and
/// `parameters` are always there; `note` only for an endpoint with a trimmed response.
/// Each parameter has its `name`, `type` and `description`, the `items` type of an array
/// whose elements have one, and `in` for a parameter outside the JSON body.
fn described(endpoint: &Endpoint) -> Map<String, Value> {
    let parameters = endpoint
        .parameters()
        .iter()
        .map(|parameter| serde_json::to_value(parameter.as_ref()).unwrap_or(Value::Null))
        .collect();
    let trimmed = trimmed::applies(endpoint);
    let mut object = Map::new();
    object.insert("path".to_owned(), endpoint.path().into());
    object.insert("method".to_owned(), endpoint.method().as_str().into());
    object.insert("family".to_owned(), endpoint.family().into());
    object.insert(
        "family_name".to_owned(),
        family_name(endpoint.family()).into(),
    );
    object.insert("kind".to_owned(), endpoint.kind().as_str().into());
    object.insert("description".to_owned(), endpoint.description().into());
    object.insert("trimmed".to_owned(), trimmed.into());
    if trimmed {
        object.insert("note".to_owned(), trimmed::NOTE.into());
    }
    object.insert("parameters".to_owned(), Value::Array(parameters));
    object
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
    if trimmed::applies(endpoint) {
        text.push('\n');
        text.push_str(trimmed::NOTE);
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
            kind.push_str(&format!(" of {items}"));
        }
        match parameter.location {
            ParameterLocation::Body => {}
            ParameterLocation::Path => kind.push_str(", in the path"),
            ParameterLocation::Query => kind.push_str(", in the query string"),
        }
        text.push_str(&format!("\n  {}  ({kind})\n", parameter.name));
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
