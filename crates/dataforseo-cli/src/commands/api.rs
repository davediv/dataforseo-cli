//! `dfs api`: the generic call, which reaches any endpoint.
//!
//! A call to an endpoint in the catalogue is checked before it is sent: every parameter
//! name must be the endpoint's and every value must have its type. A path the catalogue
//! does not know is sent as given, with a warning. `--dry-run` prints the request instead
//! of sending it.
//!
//! Live and task-result calls request DataForSEO's trimmed response (see
//! [`crate::trimmed`]) unless `--full` is given. The trimmed response has no envelope: one
//! task's `id`, `status_code` and `status_message` beside its result, and no cost.
//!
//! stdout carries the unwrapped result alone: the `result` of every task, in one JSON
//! array. stderr carries one summary line with the status, the number of tasks and items,
//! the actual cost when the response reports it, and the time taken. `--raw` prints the
//! whole response instead, as the API sent it.

use std::fmt;
use std::fs;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use dataforseo_client::catalogue::{Catalogue, Endpoint};
use dataforseo_client::{Method, Response, Task, normalise_path};
use serde_json::{Map, Value, json};

use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::request::Request;
use crate::shape::{Shape, ShapeArgs};
use crate::shell::Shell;
use crate::{credentials, request, suggest, trimmed};

/// The task status that means "no search results": a success with zero rows.
const NO_RESULTS: u32 = 40102;

/// The flags of `dfs api`.
#[derive(Debug, Args)]
#[command(after_help = "Examples:\n  \
    dfs api serp/google/organic/live/advanced keyword=\"rust cli\" location_code=2840 language_code=en\n  \
    dfs api appendix/user_data\n  \
    dfs api serp/google/organic/live/advanced --data @tasks.json\n  \
    dfs api serp/google/organic/live/advanced keyword=test --dry-run")]
pub struct ApiArgs {
    /// The endpoint's path as the API docs write it, without /v3/, such as
    /// serp/google/organic/live/advanced
    #[arg(value_name = "PATH")]
    pub path: String,

    /// The request's parameters. On an endpoint in the catalogue each must be one of its
    /// parameters, and is converted to the type the catalogue gives it
    #[arg(value_name = "NAME=VALUE")]
    pub parameters: Vec<String>,

    /// The whole request body as JSON, sent as it is: inline, @FILE, or - for stdin
    #[arg(long, value_name = "JSON")]
    pub data: Option<String>,

    /// Print the entire API response as it was sent, envelope included, instead of the
    /// result alone
    #[arg(long)]
    pub raw: bool,

    /// Request the complete response. Without --full, Live and task-result calls request
    /// the trimmed response (the path with .ai appended): empty fields removed, numbers
    /// rounded, no cost reported, and limit and depth default to 10 unless the request sets
    /// them
    #[arg(long)]
    pub full: bool,

    /// Send the request with this method instead of the catalogue's. A path the catalogue
    /// does not know is sent as POST when it has parameters or a body, and as GET otherwise
    #[arg(long, value_enum, ignore_case = true, value_name = "METHOD")]
    pub method: Option<MethodArg>,

    /// Print the method, URL and body of the request instead of sending it. Needs no
    /// credentials and costs nothing
    #[arg(long)]
    pub dry_run: bool,

    #[command(flatten)]
    pub shape: ShapeArgs,
}

/// An HTTP method, as `--method` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MethodArg {
    Get,
    Post,
}

impl From<MethodArg> for Method {
    fn from(method: MethodArg) -> Self {
        match method {
            MethodArg::Get => Self::Get,
            MethodArg::Post => Self::Post,
        }
    }
}

/// Runs `dfs api`.
pub fn execute(args: ApiArgs, shell: &mut Shell) -> Result<(), Failure> {
    let shape = Shape::new(&args.shape)?;
    let catalogue = Catalogue::embedded();
    let endpoint = catalogue.get(&args.path);
    if endpoint.is_none() {
        shell.warn(&not_in_catalogue(catalogue, &args.path));
    }
    let body = match &args.data {
        Some(data) => Some(read_body(shell, data)?),
        None => None,
    };
    let method = args.method.map(Method::from);
    let mut request = request::build(endpoint, &args.path, &args.parameters, body, method)?;
    if !args.full && endpoint.is_some_and(trimmed::applies) {
        request.path = trimmed::suffixed(&request.path);
    }
    if args.dry_run {
        return dry_run(shell, &shape, &request);
    }

    let client = credentials::client(shell)?;
    let started = Instant::now();
    let sent = client.request(request.method, &request.path, request.body.as_ref());
    let answer = shell.block_on(sent)?;
    let elapsed = started.elapsed();
    let response = match answer {
        Ok(response) if is_trimmed(&response) => {
            return print_trimmed(shell, &shape, args.raw, response.into_raw(), elapsed);
        }
        Ok(response) => response,
        // The trimmed response carries its task's status at the top, so "no search results"
        // arrives as a failed response instead of a failed task. The client keeps no body
        // for a failed response: its status is all `--raw` can print.
        Err(error) if error.api_code() == Some(NO_RESULTS) => {
            let status = json!({"status_code": NO_RESULTS, "status_message": error.message()});
            return print_trimmed(shell, &shape, args.raw, status, elapsed);
        }
        Err(error) => return Err(error.into()),
    };

    let failed: Vec<&Task> = response
        .tasks()
        .iter()
        .filter(|task| failed(task))
        .collect();
    let all_failed = !failed.is_empty() && failed.len() == response.tasks().len();
    if args.raw {
        shape.print(shell, response.to_raw())?;
    } else if !all_failed {
        shape.print(shell, unwrapped(&response))?;
    }
    let summary = Summary {
        status_code: response.status_code(),
        status_message: response.status_message(),
        tasks: response.tasks().len(),
        failed: failed.len(),
        items: response.tasks().iter().map(items_in).sum(),
        cost: Some(response.total_cost()),
        elapsed,
    };
    shell.note(&summary.to_string());

    let Some(first) = failed.first().and_then(|task| task.error()) else {
        return Ok(());
    };
    if all_failed {
        return Err(Failure::from(first));
    }
    let partial = Failure::new(
        FailureKind::PartialFailure,
        format!(
            "{} of {} tasks failed; the first: {}",
            failed.len(),
            response.tasks().len(),
            first.message()
        ),
    );
    Err(match first.api_code() {
        Some(code) => partial.with_api_code(code),
        None => partial,
    })
}

/// The warning for a path the catalogue does not hold, naming the nearest path it does.
fn not_in_catalogue(catalogue: &Catalogue, path: &str) -> String {
    let warning = format!(
        "{path} is not in the catalogue: it is sent as given, and its parameters are not checked"
    );
    let paths = catalogue.endpoints().iter().map(Endpoint::path);
    match suggest::nearest(path, paths, 1).first() {
        Some(nearest) => format!("{warning} (did you mean {nearest}?)"),
        None => warning,
    }
}

/// Prints the request `--dry-run` would have sent: its method, the path and full URL it
/// goes to, and its body (`null` for a GET).
fn dry_run(shell: &mut Shell, shape: &Shape, request: &Request) -> Result<(), Failure> {
    // The URL depends on the host and never on the credentials, which a dry run does not
    // need: a client without them gives the URL a real call would use.
    let url = shell.client("", "").build()?.url(&request.path);
    let printed = json!({
        "method": request.method.as_str(),
        "path": normalise_path(&request.path),
        "url": url,
        "body": request.body,
    });
    shape.print(shell, printed)
}

/// The body `--data` gives: inline JSON, `@FILE` or `-` for stdin.
fn read_body(shell: &mut Shell, data: &str) -> Result<Value, Failure> {
    let text = if data == "-" {
        shell.read_stdin()?
    } else if let Some(path) = data.strip_prefix('@') {
        fs::read_to_string(path)
            .map_err(|error| Failure::usage(format!("cannot read {path}: {error}")))?
    } else {
        data.to_owned()
    };
    serde_json::from_str(&text)
        .map_err(|error| Failure::usage(format!("the request body is not valid JSON: {error}")))
}

/// Whether the response has the trimmed shape: no envelope, so no `tasks` list.
fn is_trimmed(response: &Response) -> bool {
    response.tasks().is_empty() && response.to_raw().get("tasks").is_none()
}

/// The fields of a trimmed response that describe its task rather than hold its result.
const SERVICE_FIELDS: [&str; 3] = ["id", "status_code", "status_message"];

/// Prints a trimmed response, which is one task: its result is the response without the
/// service fields.
fn print_trimmed(
    shell: &mut Shell,
    shape: &Shape,
    raw: bool,
    response: Value,
    elapsed: Duration,
) -> Result<(), Failure> {
    let has_result = response.as_object().is_some_and(|fields| {
        fields
            .keys()
            .any(|key| !SERVICE_FIELDS.contains(&key.as_str()))
    });
    let summary = Summary {
        status_code: response["status_code"]
            .as_u64()
            .and_then(|code| u32::try_from(code).ok())
            .unwrap_or_default(),
        status_message: response["status_message"].as_str().unwrap_or_default(),
        tasks: 1,
        failed: 0,
        items: if has_result { items_of(&response) } else { 0 },
        cost: None,
        elapsed,
    }
    .to_string();

    let printed = if raw {
        response
    } else {
        let mut result = match response {
            Value::Object(fields) => fields,
            _ => Map::new(),
        };
        for field in SERVICE_FIELDS {
            result.remove(field);
        }
        let results = if result.is_empty() {
            Vec::new()
        } else {
            vec![Value::Object(result)]
        };
        Value::Array(results)
    };
    shape.print(shell, printed)?;
    shell.note(&summary);
    Ok(())
}

/// Whether a task failed. "No search results" is a success with zero rows.
fn failed(task: &Task) -> bool {
    !task.is_success() && task.status_code() != Some(NO_RESULTS)
}

/// The `result` of every task that did not fail, in one array.
fn unwrapped(response: &Response) -> Value {
    let mut results = Vec::new();
    for task in response.tasks().iter().filter(|task| !failed(task)) {
        match task.result() {
            Value::Array(items) => results.extend(items.iter().cloned()),
            Value::Null => {}
            other => results.push(other.clone()),
        }
    }
    Value::Array(results)
}

/// The summary line: status, tasks, items, actual cost in USD and time taken.
///
/// For example `20000 Ok. · 1 task · 100 items · 0.002 USD · 1.24 s`.
struct Summary<'a> {
    status_code: u32,
    status_message: &'a str,
    tasks: usize,
    failed: usize,
    items: usize,
    /// The actual cost in USD; `None` for a trimmed response, which reports none.
    cost: Option<f64>,
    elapsed: Duration,
}

impl fmt::Display for Summary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} · {}",
            self.status_code,
            self.status_message,
            counted(self.tasks, "task")
        )?;
        if self.failed > 0 {
            write!(f, ", {} failed", self.failed)?;
        }
        write!(f, " · {} · ", counted(self.items, "item"))?;
        match self.cost {
            Some(usd) => write!(f, "{} USD", cost(usd))?,
            None => f.write_str("cost not in the trimmed response")?,
        }
        write!(f, " · {:.2} s", self.elapsed.as_secs_f64())
    }
}

/// How many items a task returned. See [`items_of`].
fn items_in(task: &Task) -> usize {
    match task.result() {
        Value::Array(results) => results.iter().map(items_of).sum(),
        _ => 0,
    }
}

/// How many items one result holds: the length of its `items`, else its `items_count`,
/// else one for the result itself.
fn items_of(result: &Value) -> usize {
    match (&result["items"], &result["items_count"]) {
        (Value::Array(items), _) => items.len(),
        (_, count) => count
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(1),
    }
}

fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// A cost in USD with up to six decimals and no trailing zeros: `0.002`, `0`.
fn cost(usd: f64) -> String {
    let text = format!("{usd:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cost_has_no_trailing_zeros() {
        assert_eq!(cost(0.002), "0.002");
        assert_eq!(cost(0.0), "0");
        assert_eq!(cost(1.5), "1.5");
        assert_eq!(cost(0.000_123_4), "0.000123");
    }

    #[test]
    fn counts_are_singular_for_one() {
        assert_eq!(counted(1, "task"), "1 task");
        assert_eq!(counted(0, "item"), "0 items");
    }
}
