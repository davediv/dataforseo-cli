//! `dfs describe`: one endpoint's method, family, kind and parameters, from the built-in
//! catalogue; or one polished command's flags, compact fields and examples. It needs no
//! network and no credentials.
//!
//! The specification says nothing machine-readable about which parameters are required,
//! so neither does `describe`: each parameter's description says it where the API's
//! documentation does.

use std::fmt::Write as _;

use clap::Args;
use dataforseo_client::catalogue::{Catalogue, Endpoint, ParameterLocation, family_name};
use serde_json::{Value, json};

use crate::failure::Failure;
use crate::polished::{self, Spec};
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
    /// serp/google/organic/live/advanced; or a polished command, such as serp organic
    #[arg(required = true, value_name = "PATH|COMMAND")]
    pub path: Vec<String>,
}

/// Runs `dfs describe`.
pub fn execute(args: DescribeArgs, shell: &mut Shell) -> Result<(), Failure> {
    let words = args.path.join(" ");
    let name = words.strip_prefix("dfs ").unwrap_or(&words).trim();
    if let Some(spec) = polished::find(name) {
        return output::print(shell, || readable_command(spec), || described_command(spec));
    }
    let catalogue = Catalogue::embedded();
    let endpoint = catalogue
        .get(name)
        .ok_or_else(|| unknown_path(catalogue, name))?;
    output::print(shell, || readable(endpoint), || described(endpoint))
}

/// A polished command as one JSON object: `command`, `description`, `endpoint`, the
/// `queue` it posts bulk runs to (null when it answers at once only), `answer_from` and
/// `rows_from` for a command whose result is an answer with its sources (null otherwise),
/// `kind` (`command`), its `flags`, the compact `fields` of its rows, each with the item
/// field it comes `from`, and its `examples`.
fn described_command(spec: &Spec) -> Value {
    let fields: Vec<Value> = spec
        .fields
        .iter()
        .map(|field| json!({"name": field.name, "from": field.from, "about": field.about}))
        .collect();
    let examples: Vec<String> = spec
        .examples
        .iter()
        .map(|example| format!("dfs {example}"))
        .collect();
    json!({
        "command": spec.name,
        "description": spec.about,
        "endpoint": spec.endpoint,
        "queue": spec.queue,
        "answer_from": spec.answer,
        "rows_from": spec.rows_in,
        "kind": "command",
        "flags": spec.flags(),
        "fields": fields,
        "examples": examples,
    })
}

/// A polished command for a person: a heading, what it does and calls, then its flags, its
/// compact fields and its examples.
fn readable_command(spec: &Spec) -> String {
    let mut text = format!(
        "dfs {}\n{}\n\nCalls {} for the complete response",
        spec.name, spec.about, spec.endpoint
    );
    match spec.queue {
        Some(queue) => {
            let _ = write!(
                text,
                ". With --input it posts the tasks to {queue} and collects them, unless \
                 --live sends them Live"
            );
        }
        None => text.push_str(", in parallel requests with --input"),
    }
    match (spec.answer, spec.rows_in) {
        (Some(answer), Some(rows)) => {
            let _ = write!(
                text,
                ". It prints the answer, from `{answer}`, and the entries of `{rows}` as compact \
                 rows"
            );
        }
        _ => text.push_str(". It prints compact rows"),
    }
    text.push_str("; --full prints the complete result.\n\nFlags:\n");
    for flag in spec.flags() {
        let _ = write!(text, "\n  {}", flag.name);
        if let (true, Some(value)) = (flag.long, &flag.value) {
            let _ = write!(text, " <{value}>");
        }
        text.push('\n');
        text.push_str(&indented(flag.about.as_deref().unwrap_or_default(), "    "));
    }
    text.push_str("\nCompact fields:\n");
    let lines: Vec<Vec<String>> = spec
        .fields
        .iter()
        .map(|field| {
            vec![
                format!("  {}", field.name),
                format!("{} ({})", field.about, field.from),
            ]
        })
        .collect();
    text.push_str(&output::aligned(&lines));
    text.push('\n');
    text.push_str(&spec.help());
    text.push('\n');
    text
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
