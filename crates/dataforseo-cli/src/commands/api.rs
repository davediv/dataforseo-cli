//! `dfs api`: the generic call, which reaches any endpoint.
//!
//! A call to an endpoint in the catalogue is checked before it is sent: every parameter
//! name must be the endpoint's and every value must have its type. A path the catalogue
//! does not know is sent as given, with a warning. `--dry-run` prints the request instead
//! of sending it.
//!
//! Live and task-result calls request DataForSEO's trimmed response (see
//! [`dataforseo_client::trimmed_path`]) unless `--full` is given. It reports no cost, so a
//! fan-out, which the cost cap holds, asks for the complete response: many Live requests
//! (`--input`), or the pages of a call whose `limit` is above one page.
//!
//! A call that asks for more rows than one page, 1,000, is sent page by page and printed as
//! one result (see [`crate::pages`]).
//!
//! stdout carries the unwrapped result alone: the `result` of every task, in one JSON
//! array. stderr carries one summary line with the status, the number of tasks and items,
//! the actual cost when the response reports it, and the time taken. `--raw` prints the
//! whole response instead, as the API sent it.
//!
//! A call to a task-post endpoint queues tasks. Without `--wait` it prints their ids and
//! returns at once; with `--wait` it runs the whole Standard workflow (see
//! [`crate::workflow`]): it records the run, waits for the tasks within the wait limit, and
//! prints their results as a Live call prints its own.
//!
//! `--input` runs many tasks, one JSON object per line (see [`crate::bulk`]): batched
//! through the workflow on a task-post endpoint, as parallel Live requests on any other.

use std::fs;
use std::time::Instant;

use clap::{ArgGroup, Args, ValueEnum};
use dataforseo_client::catalogue::{Catalogue, Endpoint, Kind, ParameterLocation};
use dataforseo_client::{
    Method, Response, bare_path, normalise_path, trimmed_path, untrimmed_path,
};
use serde_json::{Map, Value, json};

use crate::bulk::{self, Line};
use crate::config::{MAX_CONCURRENCY, parse_max_cost};
use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::pages::{self, PAGE, Pages, Paging};
use crate::request::Request;
use crate::shape::{Shape, ShapeArgs};
use crate::shell::Shell;
use crate::workflow::{self, Options, Plan, Tasks};
use crate::{credentials, lost, output, request, suggest};

/// The flags of `dfs api`.
#[derive(Debug, Args)]
#[command(after_help = "Examples:\n  \
    dfs api serp/google/organic/live/advanced keyword=\"rust cli\" location_code=2840 language_code=en\n  \
    dfs api appendix/user_data\n  \
    dfs api serp/google/organic/live/advanced --data @tasks.json\n  \
    dfs api serp/google/organic/live/advanced keyword=test --dry-run\n  \
    dfs api serp/google/organic/task_post keyword=test location_code=2840 language_code=en --wait\n  \
    dfs api serp/google/organic/task_post location_code=2840 language_code=en --input keywords.ndjson")]
#[command(group(ArgGroup::new("queues").args(["wait", "input"]).multiple(true)))]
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
    #[arg(long, value_name = "JSON", conflicts_with = "input")]
    pub data: Option<String>,

    /// Run many tasks: one per line of this file, or of stdin with -, each a JSON object of
    /// its parameters over those given as NAME=VALUE. A repeated task is sent once. On a
    /// task_post endpoint the tasks are posted 100 to a request and collected as --wait
    /// does; on any other they are sent as parallel Live requests. Rows stream as NDJSON in
    /// the order the tasks complete, each with its input under `input`
    #[arg(long, value_name = "FILE")]
    pub input: Option<String>,

    /// With --input, how many requests to send at once, from 1 to 30. The concurrency
    /// setting, 5 unless it is set, applies otherwise
    #[arg(long, value_name = "N", requires = "input",
          value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_CONCURRENCY)))]
    pub concurrency: Option<u32>,

    /// The most the run may cost, in USD. Once the cost the API reported reaches it, no
    /// further request is sent: the run stops with exit 7, and `dfs runs resume` goes on
    /// with a higher cap. The first request always goes. The cost-cap setting, 1 unless it
    /// is set, applies otherwise
    #[arg(long, value_name = "USD", value_parser = parse_max_cost)]
    pub max_cost: Option<f64>,

    /// Print the entire API response as it was sent, envelope included, instead of the
    /// result alone
    #[arg(long)]
    pub raw: bool,

    /// Request the complete response. Without --full, Live and task-result calls request
    /// the trimmed response (the path with .ai appended): empty fields removed, numbers
    /// rounded, no cost reported, and limit and depth default to 10 unless the request sets
    /// them. A fan-out held to the cost cap, --input or a limit above 1000, requests the
    /// complete response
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

    /// On a task_post endpoint, run the whole queued workflow: post the tasks, record the
    /// run, wait for the tasks and print their results. The run id goes on stderr before
    /// any waiting; at the wait limit the command prints what it collected and the command
    /// that collects the rest, and exits 6. Without --wait, a task_post call prints the ids
    /// of the tasks it queued
    #[arg(long)]
    pub wait: bool,

    /// With --wait or --input, the most seconds to wait, counted from the start of the
    /// command. The wait-limit setting, 100 unless it is set, applies otherwise
    #[arg(long, value_name = "SECONDS", requires = "queues",
          value_parser = clap::value_parser!(u64).range(1..))]
    pub wait_limit: Option<u64>,

    /// With --wait or --input, which results to collect, such as regular or html. The
    /// advanced results are collected unless this names others
    #[arg(long, value_name = "NAME", requires = "queues")]
    pub result: Option<String>,

    #[command(flatten)]
    pub shape: ShapeArgs,
}

/// An HTTP method, as `--method` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MethodArg {
    /// GET, sent without a body
    Get,
    /// POST, whose body is a JSON array of task objects
    Post,
}

/// The client's method for the one `--method` names.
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
    let started = Instant::now();
    let shape = Shape::new(&args.shape)?;
    // A path written with `.ai` asks for the trimmed response: the catalogue knows it
    // without the suffix.
    let (path, trimmed) = untrimmed_path(&args.path);
    let catalogue = Catalogue::embedded();
    let endpoint = catalogue.get(path);
    let queued = endpoint.is_some_and(|endpoint| endpoint.kind() == Kind::TaskPost);
    let live = endpoint.is_some_and(|endpoint| endpoint.kind() == Kind::Live);
    // `--input` on a task-post endpoint runs the workflow as `--wait` does.
    let plan = (args.wait || (queued && args.input.is_some()))
        .then(|| Plan::new(catalogue, path, args.result.as_deref()))
        .transpose()?;
    if endpoint.is_none() {
        shell.warn(&not_in_catalogue(catalogue, path));
    }
    let body = args
        .data
        .as_deref()
        .map(|data| read_body(shell, data))
        .transpose()?;
    let method = args.method.map(Method::from);
    let mut request = request::build(endpoint, path, &args.parameters, body, method)?;
    // A call that asks for more rows than one page is paged (see [`crate::pages`]).
    let paging = (args.input.is_none() && plan.is_none())
        .then(|| endpoint.and_then(|endpoint| Paging::of(endpoint, request.body.as_ref())))
        .flatten();
    // A fan-out, many Live requests or many pages, asks for the complete response: the
    // trimmed one reports no cost, and the cost cap counts the cost each response reports.
    let fan_out = (args.input.is_some() && plan.is_none()) || paging.is_some();
    if fan_out && trimmed {
        shell.warn(
            "trimmed responses report no cost, so the cost cap cannot stop this run: leave \
             .ai off the path for the cap to apply",
        );
    }
    if trimmed || (!args.full && !fan_out && endpoint.is_some_and(Endpoint::has_trimmed_response)) {
        request.path = trimmed_path(&request.path);
    }
    let options = Options {
        raw: args.raw,
        full: args.full,
        wait_limit: args.wait_limit,
        concurrency: args.concurrency,
        max_cost: args.max_cost,
    };
    if let Some(source) = args.input.as_deref() {
        let tasks = bulk_tasks(shell, endpoint, source, request.body.take())?;
        if args.dry_run {
            return bulk_dry_run(shell, &shape, &request, tasks, plan.is_some());
        }
        return match plan {
            Some(plan) => workflow::run(shell, &shape, plan, tasks, options, started),
            None => {
                let live = bulk::Live {
                    path: request.path,
                    endpoint: endpoint
                        .map_or_else(|| bare_path(path).to_owned(), |e| e.path().to_owned()),
                    inputs: tasks.inputs,
                    tasks: tasks.tasks,
                    raw: args.raw,
                    concurrency: args.concurrency,
                    max_cost: args.max_cost,
                    retry_lost: live,
                };
                bulk::live(shell, &shape, live, started)
            }
        };
    }
    if args.dry_run {
        return dry_run(shell, &shape, &request);
    }
    if let Some(plan) = plan {
        let tasks = Tasks::of_body(request.body)?;
        return workflow::run(shell, &shape, plan, tasks, options, started);
    }
    if let Some(paging) = paging {
        let call = Paged {
            path: &request.path,
            paging: &paging,
            options,
            retry_lost: live,
        };
        return call.send(shell, &shape, started);
    }

    let client = credentials::client(shell)?;
    let body = request.body.as_ref();
    let response = shell.block_on(async {
        if live {
            // A Live call that got no reply left nothing behind on the API's side.
            lost::send_live(&client, request.method, &request.path, body).await
        } else {
            client.request(request.method, &request.path, body).await
        }
    })??;
    // The summary line, such as `20000 Ok. · 1 task · 100 items · 0.002 USD · 1.24 s`.
    let tasks = response.tasks().len();
    let failed = response.failed_tasks().count();
    let summary = format!(
        "{} {} · {}{}",
        response.status_code(),
        response.status_message(),
        output::counted(tasks, "task"),
        output::summary_tail(
            failed,
            output::items_in(&response),
            response.total_cost(),
            started.elapsed()
        )
    );
    let failure = response
        .check()
        .err()
        .map(|first| Failure::from(&first).of_tasks(failed, tasks));

    let queued = endpoint.is_some_and(|endpoint| endpoint.kind() == Kind::TaskPost);
    let printed = if args.raw {
        shape.print(shell, response.into_raw())
    } else if failed > 0 && failed == tasks {
        Ok(())
    } else if queued {
        shape.print(shell, task_ids(&response))
    } else {
        shape.print(shell, Value::Array(output::results(response)))
    };
    // The call is over and paid for: its summary and its outcome are told whatever
    // printing made of it.
    shell.note(&summary);
    output::conclude(shell, failure, printed)
}

/// A call that asks for more rows than one page.
struct Paged<'a> {
    path: &'a str,
    paging: &'a Paging,
    options: Options,
    /// Send a page whose reply was lost once more, as a Live call is.
    retry_lost: bool,
}

impl Paged<'_> {
    /// Asks for the call's pages one after another (see [`pages::fetch`]), under the cost
    /// cap, and prints the rows of every page as one result. A page that fails after the
    /// first, or the cost cap, stops the paging: the rows of the pages before it are printed,
    /// and the command ends in that failure, or exits 7.
    fn send(&self, shell: &mut Shell, shape: &Shape, started: Instant) -> Result<(), Failure> {
        let (settings, credentials) = workflow::settings(shell, &self.options)?;
        let sandbox = shell.options().sandbox;
        let client = credentials::connect(shell, credentials, sandbox)?;
        shell.note(&format!(
            "asking for {} rows in pages of up to {PAGE}",
            self.paging.wanted()
        ));
        let fetched = pages::fetch(
            &client,
            self.path,
            self.paging,
            settings.cost_cap,
            self.retry_lost,
        );
        let pages = shell.block_on(fetched)??;
        let Some(first) = pages.responses.first() else {
            return Err(Failure::unexpected("the paging sent no request"));
        };

        let tasks = first.tasks().len();
        let failed = first.failed_tasks().count();
        let summary = format!(
            "{} {} · {}{}",
            first.status_code(),
            first.status_message(),
            output::counted(pages.responses.len(), "page"),
            output::summary_tail(
                failed,
                usize::try_from(pages.rows).unwrap_or(usize::MAX),
                pages.cost,
                started.elapsed()
            )
        );
        let failure = match first.check() {
            Err(error) => Some(Failure::from(&error).of_tasks(failed, tasks)),
            Ok(()) if pages.capped => Some(self.cost_cap_failure(&pages, settings.cost_cap)),
            Ok(()) => pages.stopped,
        };
        let printed = if self.options.raw {
            let raw = pages.responses.into_iter().map(Response::into_raw);
            shape.print(shell, Value::Array(raw.collect()))
        } else if failed > 0 && failed == tasks {
            Ok(())
        } else {
            let results = pages::merged(pages.responses, self.paging.token());
            shape.print(shell, Value::Array(results))
        };
        shell.note(&summary);
        output::conclude(shell, failure, printed)
    }

    /// The failure of a call whose paging the cost cap stopped.
    fn cost_cap_failure(&self, pages: &Pages, cost_cap: f64) -> Failure {
        let rest = match self.paging.token() {
            None => format!(
                "for the rows left with offset={}",
                self.paging.offset_after(pages.rows)
            ),
            Some(token) => format!(
                "for the rows after these with the {} the result carries",
                token.name()
            ),
        };
        Failure::new(
            FailureKind::CostCap,
            format!(
                "the cost cap of {} USD was reached after {}, which cost {} USD: {} of the {} \
                 rows asked for were fetched",
                output::cost(cost_cap),
                output::counted(pages.responses.len(), "page"),
                output::cost(pages.cost.unwrap_or_default()),
                pages.rows,
                self.paging.wanted()
            ),
        )
        .with_hint(format!("Ask again with a higher --max-cost, or {rest}."))
    }
}

/// The warning for a path the catalogue does not hold, naming the nearest path it does.
fn not_in_catalogue(catalogue: &Catalogue, path: &str) -> String {
    let warning = format!(
        "{path} is not in the catalogue: it is sent as given, and its parameters are not checked"
    );
    match suggest::paths(catalogue, path, 1).first() {
        Some(nearest) => format!("{warning} (did you mean {nearest}?)"),
        None => warning,
    }
}

/// Prints the request `--dry-run` would have sent: its method, the path and full URL it
/// goes to, and its body (`null` for a GET).
fn dry_run(shell: &mut Shell, shape: &Shape, request: &Request) -> Result<(), Failure> {
    let printed = planned(shell, request)?;
    shape.print(shell, printed)
}

/// A request as `--dry-run` prints it.
fn planned(shell: &Shell, request: &Request) -> Result<Value, Failure> {
    // The URL depends on the host and never on the credentials, which a dry run does not
    // need, and the client itself is never built.
    let url = shell.client("", "").url(&request.path)?;
    Ok(json!({
        "method": request.method.as_str(),
        "path": normalise_path(&request.path),
        "url": url,
        "body": request.body,
    }))
}

/// The tasks of a bulk run: each line of the input over the task the `name=value`
/// parameters make (`base`, the body built from them), a repeated one left out with a note.
///
/// Everything is checked before anything is sent: the endpoint takes a POST body, each line
/// is a JSON object, and on an endpoint in the catalogue each of its fields is a parameter
/// of the body.
fn bulk_tasks(
    shell: &mut Shell,
    endpoint: Option<&Endpoint>,
    source: &str,
    base: Option<Value>,
) -> Result<Tasks, Failure> {
    let base = match base {
        Some(Value::Array(mut tasks)) => match tasks.pop() {
            Some(Value::Object(task)) if tasks.is_empty() => task,
            _ => Map::new(),
        },
        Some(_) => Map::new(),
        None => {
            return Err(Failure::usage(
                "--input sends each line as a task in a POST body, and this endpoint is \
                 sent as a GET request",
            ));
        }
    };
    let text = bulk::read(shell, source)?;
    let lines = bulk::objects(&text)?;
    if let Some(endpoint) = endpoint {
        lines
            .iter()
            .try_for_each(|line| check_line(endpoint, line))?;
    }
    let (tasks, repeated) = bulk::tasks(&base, lines);
    if tasks.is_empty() {
        return Err(Failure::usage("the input holds no task"));
    }
    if repeated > 0 {
        shell.note(&bulk::repeated_note(repeated));
    }
    Ok(Tasks {
        inputs: tasks.iter().cloned().map(Value::Object).collect(),
        tasks,
        bulk: true,
    })
}

/// Checks that each field of a line of the input is a parameter of the endpoint's body.
fn check_line(endpoint: &Endpoint, line: &Line) -> Result<(), Failure> {
    for name in line.task.keys() {
        let in_body = endpoint
            .parameter(name)
            .is_some_and(|parameter| parameter.location == ParameterLocation::Body);
        if !in_body {
            let unknown = request::unknown_parameter(endpoint, name);
            let failure = Failure::usage(format!(
                "line {} of the input: {}",
                line.number,
                unknown.message()
            ));
            return Err(match unknown.hint() {
                Some(hint) => failure.with_hint(hint),
                None => failure,
            });
        }
    }
    Ok(())
}

/// Prints the requests a bulk run would send instead of sending them: one task post per
/// batch on a task-post endpoint (`queued`), one Live request per task otherwise.
fn bulk_dry_run(
    shell: &mut Shell,
    shape: &Shape,
    request: &Request,
    tasks: Tasks,
    queued: bool,
) -> Result<(), Failure> {
    let size = if queued { bulk::POST_BATCH } else { 1 };
    let mut planned_requests = Vec::new();
    let mut tasks = tasks.tasks.into_iter().map(Value::Object).peekable();
    while tasks.peek().is_some() {
        let body = Value::Array(tasks.by_ref().take(size).collect());
        let one = Request {
            body: Some(body),
            ..request.clone()
        };
        planned_requests.push(planned(shell, &one)?);
    }
    shape.print(shell, Value::Array(planned_requests))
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

/// The tasks a task-post call queued: the id of each, and its tag when it has one.
fn task_ids(response: &Response) -> Value {
    let queued = response.successful_tasks().filter_map(|task| {
        let mut queued = Map::new();
        queued.insert("id".to_owned(), task.id()?.into());
        if let Some(tag) = task.data().get("tag").filter(|tag| !tag.is_null()) {
            queued.insert("tag".to_owned(), tag.clone());
        }
        Some(Value::Object(queued))
    });
    Value::Array(queued.collect())
}
