//! Bulk input: many tasks from one command, read from `--input <FILE|->`.
//!
//! For `dfs api`, each line of the input is one task: a JSON object of its parameters,
//! merged over those given as `name=value` on the command line, so that the line's own value
//! wins where both set a field. A blank line is skipped, and a task repeated in the input is
//! sent once, with a note on stderr: DataForSEO limits duplicate tasks. Every line is read
//! and checked before anything is sent.
//!
//! On a task-post endpoint the tasks are posted [`POST_BATCH`] to a request and collected
//! through the Standard workflow ([`crate::workflow`]). On any other endpoint each task is
//! one Live request, and several are sent at once ([`live`]).
//!
//! Either way the run is recorded in the ledger, and its rows stream to stdout as NDJSON in
//! the order the tasks complete ([`Sink`]): each row is an item of a task's result, or the
//! result itself when it has no items, with the task's input under [`INPUT_KEY`].
//!
//! A bulk run is held to its cost cap (see [`crate::workflow`] and [`Sender::has_room`]):
//! once the cost the API reported reaches it, no further request is sent, and the command
//! exits 7 with the run id and the command that sends the rest.
//!
//! Nothing paid for is lost when some tasks fail: the rows of the others are printed as
//! usual, each failed task is one line on stderr with its input, API code and message, and
//! the command exits 5. When every task fails it exits with the code of that failure.

use std::collections::HashSet;
use std::fs;
use std::time::Instant;

use dataforseo_client::catalogue::{Catalogue, Kind};
use dataforseo_client::{Client, Method, Response, Task};
use serde_json::{Map, Value};
use tokio::task::{JoinError, JoinSet};

use crate::cli::Format;
use crate::failure::Failure;
use crate::ledger::{Ledger, NewRun, Run, RunStatus, TaskRecord, TaskStatus};
use crate::output::{self, RowFormat, counted, items_in, summary_tail};
use crate::polished::{self, Spec};
use crate::request::{self, Request};
use crate::shape::Shape;
use crate::shell::{self, Shell};
use crate::workflow::{self, Options};
use crate::{credentials, lost};

/// The most tasks one task post carries: the API's limit.
pub const POST_BATCH: usize = 100;

/// The key under which each row of a bulk run carries the input it belongs to.
pub const INPUT_KEY: &str = "input";

/// The key under which a row that is not an object is carried beside its input.
const VALUE_KEY: &str = "value";

/// The text of the input `--input` names: the file at this path, or stdin for `-`.
pub fn read(shell: &mut Shell, source: &str) -> Result<String, Failure> {
    if source == "-" {
        return shell.read_stdin();
    }
    fs::read_to_string(source)
        .map_err(|error| Failure::usage(format!("cannot read the input {source}: {error}")))
}

/// One line of the input: its number, counted from 1, and the task object it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub number: usize,
    pub task: Map<String, Value>,
}

/// The task objects of the input's lines, a blank line skipped. A line that is not a JSON
/// object is a usage error that names it.
pub fn objects(text: &str) -> Result<Vec<Line>, Failure> {
    let mut lines = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str(line) {
            Ok(Value::Object(task)) => lines.push(Line { number, task }),
            Ok(_) => return Err(not_an_object(number, "it is JSON of another kind")),
            Err(error) => return Err(not_an_object(number, &error.to_string())),
        }
    }
    Ok(lines)
}

/// The failure for a line of the input that is not a JSON object.
fn not_an_object(number: usize, reason: &str) -> Failure {
    Failure::usage(format!(
        "line {number} of the input is not a JSON object: {reason}"
    ))
    .with_hint(
        "Give one task per line, as a JSON object of its parameters, such as \
         {\"keyword\":\"rust cli\"}.",
    )
}

/// The tasks of a bulk run: each line's object over `base`, in the order of the lines, and
/// how many lines repeated a task already there, which are left out.
pub fn tasks(base: &Map<String, Value>, lines: Vec<Line>) -> (Vec<Map<String, Value>>, usize) {
    let mut seen = HashSet::new();
    let mut tasks = Vec::with_capacity(lines.len());
    let mut repeated = 0;
    for line in lines {
        let mut task = base.clone();
        task.extend(line.task);
        if seen.insert(canonical(&task)) {
            tasks.push(task);
        } else {
            repeated += 1;
        }
    }
    (tasks, repeated)
}

/// A task as JSON text with the keys of every object in order, so that two tasks that
/// differ only in the order of their fields read the same.
fn canonical(task: &Map<String, Value>) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(fields) => {
                let mut keys: Vec<&String> = fields.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key.clone(), sorted(&fields[key])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(&Value::Object(task.clone())).to_string()
}

/// The note on stderr for the lines left out because they repeated a task.
pub fn repeated_note(repeated: usize) -> String {
    format!(
        "left out {} of the input: each task is sent once",
        counted(repeated, "repeated line")
    )
}

/// Where a run's results go as its tasks complete.
///
/// A single call gathers every task's results and prints them at the end, in the order of
/// the tasks, as one document. A bulk run prints each row as one line of NDJSON as soon as
/// its task completes, the row carrying its input; with `--format` naming another format, it
/// gathers the rows and prints them at the end in that format.
pub struct Sink<'a> {
    shell: &'a mut Shell,
    shape: &'a Shape,
    mode: Mode,
    /// The polished command whose compact rows to print, if any: each row is projected to
    /// its compact form, and carries its input as the value the command was given.
    compact: Option<&'static Spec>,
    /// The first failure to print. The run goes on, since its tasks are paid for, and the
    /// failure is reported once it is over.
    unprinted: Option<Failure>,
}

/// How a [`Sink`] prints.
enum Mode {
    /// Each task's output kept with its position, and all of it printed at the end, in that
    /// order, as one document.
    Whole(Vec<(usize, Vec<Value>)>),
    /// Each row printed as one line of NDJSON as soon as it comes.
    Streamed,
    /// Each row kept, and every row printed at the end in the format `--format` names.
    Gathered(Vec<Value>),
}

impl<'a> Sink<'a> {
    /// The sink of a run: rows for a bulk run, the whole document otherwise.
    pub fn of_run(shell: &'a mut Shell, shape: &'a Shape, bulk: bool) -> Self {
        let mode = if !bulk {
            Mode::Whole(Vec::new())
        } else if matches!(shell.options().format, None | Some(Format::Ndjson)) {
            Mode::Streamed
        } else {
            Mode::Gathered(Vec::new())
        };
        Self {
            shell,
            shape,
            mode,
            compact: None,
            unprinted: None,
        }
    }

    /// The same sink printing the compact rows of `command`, when there is one.
    pub fn compact(mut self, command: Option<&'static Spec>) -> Self {
        self.compact = command;
        self
    }

    /// Takes the results of a task: `position` orders them in a single call's document, and
    /// each row of a bulk run carries `input`.
    pub fn task(&mut self, position: usize, input: Option<&Value>, results: Vec<Value>) {
        if let Mode::Whole(outputs) = &mut self.mode {
            outputs.push((position, results));
            return;
        }
        let input = input.map(|input| match self.compact {
            Some(spec) => spec.input_of(input),
            None => input.clone(),
        });
        for row in output::rows(Value::Array(results)) {
            let row = match self.compact {
                Some(spec) => spec.compact(&row),
                None => row,
            };
            let row = match &input {
                Some(input) => with_input(input, row),
                None => row,
            };
            match self.shape.apply_row(row) {
                Ok(values) => values.into_iter().for_each(|value| self.emit(value)),
                Err(failure) => self.fail(failure),
            }
        }
    }

    /// Takes a task's whole response, as `--raw` prints it: one line of a bulk run.
    pub fn raw(&mut self, position: usize, response: Value) {
        if let Mode::Whole(outputs) = &mut self.mode {
            outputs.push((position, vec![response]));
            return;
        }
        match self.shape.apply_row(response) {
            Ok(values) => values.into_iter().for_each(|value| self.emit(value)),
            Err(failure) => self.fail(failure),
        }
    }

    /// Prints one value of a bulk run, or keeps it to print at the end.
    fn emit(&mut self, value: Value) {
        if self.unprinted.is_some() {
            return;
        }
        match &mut self.mode {
            Mode::Streamed => {
                if let Err(failure) = self.shell.write_data(&format!("{value}\n")) {
                    self.fail(failure);
                }
            }
            Mode::Gathered(rows) => rows.push(value),
            // `task` and `raw` keep a single call's output whole, by position.
            Mode::Whole(_) => {}
        }
    }

    /// Keeps the first failure to print, and stops printing.
    fn fail(&mut self, failure: Failure) {
        self.unprinted.get_or_insert(failure);
    }

    /// Prints what is left to print, and returns the first failure to print, if any.
    pub fn finish(self) -> Result<(), Failure> {
        if let Some(failure) = self.unprinted {
            return Err(failure);
        }
        match self.mode {
            Mode::Streamed => Ok(()),
            Mode::Whole(mut outputs) => {
                if outputs.is_empty() {
                    return Ok(());
                }
                outputs.sort_by_key(|(position, _)| *position);
                let whole = outputs.into_iter().flat_map(|(_, output)| output).collect();
                match self.compact {
                    Some(spec) => {
                        let rows = output::rows(Value::Array(whole))
                            .iter()
                            .map(|row| spec.compact(row))
                            .collect();
                        polished::print_compact(self.shell, self.shape, rows, &spec.columns())
                    }
                    None => self.shape.print(self.shell, Value::Array(whole)),
                }
            }
            Mode::Gathered(rows) => match RowFormat::of(self.shell.options().format) {
                Some(format) => output::print_rows(self.shell, format, rows, self.shape.columns()),
                None => output::json(self.shell, &Value::Array(rows)),
            },
        }
    }
}

/// A row with the input it belongs to under [`INPUT_KEY`], first. A row that is not an
/// object goes under [`VALUE_KEY`] beside it.
fn with_input(input: &Value, row: Value) -> Value {
    let mut fields = Map::new();
    fields.insert(INPUT_KEY.to_owned(), input.clone());
    match row {
        Value::Object(row) => {
            for (key, value) in row {
                // The input is the CLI's: a field of the same name in the row stays out.
                fields.entry(key).or_insert(value);
            }
        }
        other => {
            fields.insert(VALUE_KEY.to_owned(), other);
        }
    }
    Value::Object(fields)
}

/// Prints the requests a bulk run would send instead of sending them: `request` with each
/// `batch` of tasks as its body, in order.
pub fn dry_run(
    shell: &mut Shell,
    shape: &Shape,
    request: &Request,
    tasks: Vec<Map<String, Value>>,
    batch: usize,
) -> Result<(), Failure> {
    let mut planned = Vec::new();
    let mut tasks = tasks.into_iter().map(Value::Object).peekable();
    while tasks.peek().is_some() {
        let body = Value::Array(tasks.by_ref().take(batch).collect());
        let one = Request {
            body: Some(body),
            ..request.clone()
        };
        planned.push(request::planned(shell, &one)?);
    }
    shape.print(shell, Value::Array(planned))
}

/// What a request spawned onto the runtime gave. A panic inside it goes on unwinding here,
/// where the command reports it.
pub fn finished<T>(joined: Result<T, JoinError>) -> T {
    joined.unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
}

/// A bulk run on an endpoint that answers at once: each task is one Live request.
#[derive(Debug)]
pub struct Live {
    /// The path each request goes to: the endpoint's. It asks for the complete response,
    /// whose cost the cost cap counts, unless the path asks for the trimmed one itself.
    pub path: String,
    /// The endpoint as the ledger records it.
    pub endpoint: String,
    /// Each input as the ledger records it.
    pub inputs: Vec<Value>,
    /// The task each input is sent as, in the same order.
    pub tasks: Vec<Map<String, Value>>,
    /// Print each request's whole response instead of its results.
    pub raw: bool,
    /// How many requests `--concurrency` sends at once.
    pub concurrency: Option<u32>,
    /// The cost cap `--max-cost` gives, in USD.
    pub max_cost: Option<f64>,
    /// Send a request whose reply was lost once more: a Live call leaves nothing behind on
    /// the API's side (see [`crate::lost`]).
    pub retry_lost: bool,
    /// The polished command the run belongs to. See [`Options::command`].
    pub command: Option<&'static Spec>,
    /// Print the command's compact rows. See [`Options::compact`].
    pub compact: bool,
}

/// Sends a bulk run's tasks as Live requests, as many at once as the concurrency and the
/// cost cap allow (see [`Sender::send`]), records the run in the ledger, and prints each
/// task's rows as its answer comes.
///
/// A request that fails as a whole, such as one the network loses, stops the run: no request
/// is sent after it, those already sent are still printed, and the run ends in its failure.
/// Each task the API failed is reported on stderr with its input, and ends the run in a
/// failure of its own when every task failed (exit 4), a partial failure otherwise (exit 5).
/// A run the cost cap stops ends in exit 7, and `dfs runs resume` sends the rest
/// ([`resume`]).
pub fn live(shell: &mut Shell, shape: &Shape, live: Live, started: Instant) -> Result<(), Failure> {
    let options = Options {
        raw: live.raw,
        full: false,
        wait_limit: None,
        concurrency: live.concurrency,
        max_cost: live.max_cost,
        command: live.command,
        compact: live.compact,
    };
    let (settings, credentials) = workflow::settings(shell, &options)?;
    let sandbox = shell.options().sandbox;
    let client = credentials::connect(shell, credentials, sandbox)?;
    let ledger = shell.ledger()?;
    let run = ledger.create(NewRun {
        endpoint: live.endpoint,
        results: String::new(),
        sandbox,
        inputs: live.inputs,
        tag: None,
        bulk: true,
        command: live.command.map(|spec| spec.name.to_owned()),
    })?;
    shell.note(&format!(
        "run {}: sending {} to {}, {} at a time",
        run.id,
        counted(live.tasks.len(), "task"),
        run.endpoint,
        settings.concurrency
    ));
    let sender = Sender {
        client: &client,
        ledger: &ledger,
        path: &live.path,
        raw: live.raw,
        concurrency: settings.concurrency,
        cost_cap: settings.cost_cap,
        retry_lost: live.retry_lost,
        compact: options.compact_rows(),
    };
    let work = live.tasks.into_iter().enumerate().collect();
    sender.run(shell, shape, run, work, started)
}

/// Goes on with a bulk run of Live requests that its cost cap stopped: sends the inputs it
/// never sent, under the cap in force now, and prints their rows. The rows of the inputs
/// sent before are not printed again: a Live call keeps no results to fetch.
pub fn resume(
    shell: &mut Shell,
    shape: &Shape,
    ledger: &Ledger,
    run: Run,
    options: &Options,
    started: Instant,
) -> Result<(), Failure> {
    let (settings, credentials) = workflow::settings(shell, options)?;
    let client = credentials::connect(shell, credentials, run.sandbox)?;
    let mut work = Vec::new();
    for input in run.unposted_inputs() {
        let Some(Value::Object(task)) = run.inputs.get(input) else {
            return Err(Failure::unexpected(format!(
                "run {} records an input that is not a task object",
                run.id
            )));
        };
        work.push((input, task.clone()));
    }
    shell.note(&format!(
        "run {}: sending the {} it never sent to {}, under a cost cap of {} USD; the rows of \
         those sent before are not kept, as a Live call keeps no results",
        run.id,
        counted(work.len(), "input"),
        run.endpoint,
        output::cost(settings.cost_cap)
    ));
    let path = run.endpoint.clone();
    let sender = Sender {
        client: &client,
        ledger,
        path: &path,
        raw: options.raw,
        concurrency: settings.concurrency,
        cost_cap: settings.cost_cap,
        retry_lost: Catalogue::embedded()
            .get(&run.endpoint)
            .is_some_and(|endpoint| endpoint.kind() == Kind::Live),
        compact: options.compact_rows(),
    };
    sender.run(shell, shape, run, work, started)
}

/// Sends the Live requests of a bulk run.
struct Sender<'a> {
    client: &'a Client,
    ledger: &'a Ledger,
    path: &'a str,
    raw: bool,
    concurrency: usize,
    /// The run's cost cap, in USD.
    cost_cap: f64,
    retry_lost: bool,
    /// The polished command whose compact rows to print, if any.
    compact: Option<&'static Spec>,
}

/// What sending a bulk run's tasks gave.
#[derive(Default)]
struct Sent {
    /// The rows the answers held.
    items: usize,
    /// Whether an answer reported a cost: a trimmed one reports none.
    costed: bool,
    /// The failure of a whole request, such as a network failure, which stopped the run.
    stopped: Option<Failure>,
    /// Whether the cost cap stopped the run before every task was sent.
    capped: bool,
}

impl Sender<'_> {
    /// Sends `work`, each task with the input it covers, prints the rows, and concludes the
    /// run.
    fn run(
        &self,
        shell: &mut Shell,
        shape: &Shape,
        mut run: Run,
        work: Vec<(usize, Map<String, Value>)>,
        started: Instant,
    ) -> Result<(), Failure> {
        let mut sink = Sink::of_run(shell, shape, true).compact(self.compact);
        let sent = shell::block_on(self.send(&mut run, work, &mut sink))??;
        let printed = sink.finish();
        conclude(
            shell,
            self.ledger,
            run,
            sent,
            printed,
            self.cost_cap,
            started,
        )
    }

    /// Sends each task as one request, keeping as many in flight as the concurrency and the
    /// cost cap allow ([`Sender::has_room`]), until every task is sent, a request fails as
    /// a whole, or the cap is reached. Each answer is recorded in the run and its rows handed
    /// to `sink` as it comes.
    async fn send(
        &self,
        run: &mut Run,
        work: Vec<(usize, Map<String, Value>)>,
        sink: &mut Sink<'_>,
    ) -> Result<Sent, Failure> {
        let mut sent = Sent::default();
        let mut waiting = work.into_iter().peekable();
        let mut sending = JoinSet::new();
        // The largest cost one answer reported: what each request in flight may cost.
        let mut largest = None;
        loop {
            while sent.stopped.is_none()
                && sending.len() < self.concurrency
                && waiting.peek().is_some()
                && self.has_room(run, sending.len(), largest)
            {
                let Some((input, task)) = waiting.next() else {
                    break;
                };
                let client = self.client.clone();
                let path = self.path.to_owned();
                let retry_lost = self.retry_lost;
                sending.spawn(async move {
                    let body = Value::Array(vec![Value::Object(task)]);
                    let answer = if retry_lost {
                        lost::send_live(&client, Method::Post, &path, Some(&body)).await
                    } else {
                        client.post(&path, &body).await
                    };
                    (input, answer)
                });
            }
            let Some(joined) = sending.join_next().await else {
                break;
            };
            let (input, answer) = finished(joined);
            let response = match answer {
                Ok(response) => response,
                Err(error) => {
                    sent.stopped.get_or_insert_with(|| Failure::from(&error));
                    continue;
                }
            };
            sent.items += items_in(&response);
            let cost = response.total_cost();
            if let Some(cost) = cost {
                sent.costed = true;
                run.cost += cost;
            }
            largest = Some(cost.unwrap_or_default().max(largest.unwrap_or_default()));
            run.tasks.push(record_of(input, &response));
            if self.raw {
                sink.raw(input, response.into_raw());
            } else {
                sink.task(input, run.inputs.get(input), output::results(response));
            }
            self.ledger.save(run)?;
        }
        sent.capped = sent.stopped.is_none() && waiting.peek().is_some();
        Ok(sent)
    }

    /// Whether one more request may go, with `in_flight` requests not answered yet, so that
    /// the run passes its cost cap by at most one request's cost. The run's first request
    /// always goes, alone. After that a request goes while the run's cost, with each request
    /// in flight counted at the `largest` cost an answer reported, stays below the cap; until
    /// an answer has reported one, a request goes only when none is in flight.
    fn has_room(&self, run: &Run, in_flight: usize, largest: Option<f64>) -> bool {
        if run.tasks.is_empty() && in_flight == 0 {
            return true;
        }
        match largest {
            None => in_flight == 0 && run.cost < self.cost_cap,
            Some(largest) => run.cost + largest * (in_flight as f64) < self.cost_cap,
        }
    }
}

/// The ledger's record of the one task of a Live request's answer.
fn record_of(input: usize, response: &Response) -> TaskRecord {
    let task = response.tasks().first();
    let mut record = TaskRecord::queued(task.and_then(Task::id).unwrap_or_default(), [input]);
    record.status = TaskStatus::Collected;
    if let Some(task) = task {
        record.status_code = task.status_code();
        record.cost = task.cost();
        if let Some(error) = task.error() {
            record.status = TaskStatus::Failed;
            record.message = Some(error.message().to_owned());
        }
    }
    record
}

/// Records where a bulk run of Live requests ended, and prints its summary and the failure
/// it ended in, if any. A run the cost cap stopped is [`RunStatus::StoppedAtCostCap`], to be
/// resumed under a higher cap; one a failure stopped before every input was sent stays
/// posting.
fn conclude(
    shell: &Shell,
    ledger: &Ledger,
    mut run: Run,
    sent: Sent,
    printed: Result<(), Failure>,
    cost_cap: f64,
    started: Instant,
) -> Result<(), Failure> {
    let total = run.inputs.len();
    let unsent = run.unposted_inputs().len();
    run.status = if unsent == 0 {
        RunStatus::Complete
    } else if sent.capped {
        RunStatus::StoppedAtCostCap
    } else {
        RunStatus::Posting
    };
    ledger.save(&mut run)?;
    let failed: Vec<&TaskRecord> = run
        .tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Failed)
        .collect();
    workflow::report_failed_tasks(&shell.reporter(), &run);
    shell.note(&format!(
        "run {} · {} of {} sent{}",
        run.id,
        total - unsent,
        counted(total, "task"),
        summary_tail(
            failed.len(),
            sent.items,
            sent.costed.then_some(run.cost),
            started.elapsed()
        )
    ));
    let failure = sent
        .stopped
        .or_else(|| {
            (run.status == RunStatus::StoppedAtCostCap)
                .then(|| workflow::cost_cap_failure(shell, &run, cost_cap))
        })
        .or_else(|| {
            failed
                .first()
                .map(|first| workflow::failure_of(first).of_tasks(failed.len(), run.tasks.len()))
        });
    output::conclude(shell, failure, printed)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(fields) => fields,
            other => panic!("{other} is not an object"),
        }
    }

    #[test]
    fn each_line_is_one_task_object_and_blank_lines_are_skipped() {
        let lines = objects("{\"keyword\":\"a\"}\n\n  {\"keyword\":\"b\"}\r\n").unwrap();
        assert_eq!(
            lines,
            [
                Line {
                    number: 1,
                    task: object(json!({"keyword": "a"}))
                },
                Line {
                    number: 3,
                    task: object(json!({"keyword": "b"}))
                },
            ]
        );
    }

    #[test]
    fn a_line_that_is_not_an_object_is_named_by_its_number() {
        for text in [
            "{\"keyword\":\"a\"}\n[1]\n",
            "{\"keyword\":\"a\"}\nkeyword=b\n",
        ] {
            let failure = objects(text).unwrap_err();
            assert_eq!(failure.exit_code(), 2);
            assert!(failure.message().starts_with("line 2 "), "{failure}");
        }
    }

    #[test]
    fn a_line_wins_over_the_base_and_a_repeated_task_is_left_out() {
        let base = object(json!({"location_code": 2840, "language_code": "en"}));
        let lines = objects(
            "{\"keyword\":\"a\"}\n{\"keyword\":\"b\",\"language_code\":\"de\"}\n\
             {\"keyword\":\"a\"}\n{\"language_code\":\"de\",\"keyword\":\"b\"}\n",
        )
        .unwrap();

        let (tasks, repeated) = tasks(&base, lines);

        assert_eq!(repeated, 2);
        assert_eq!(
            tasks,
            [
                object(json!({"location_code": 2840, "language_code": "en", "keyword": "a"})),
                object(json!({"location_code": 2840, "language_code": "de", "keyword": "b"})),
            ]
        );
    }

    #[test]
    fn a_row_carries_its_input_first() {
        let input = json!({"keyword": "a"});
        assert_eq!(
            with_input(&input, json!({"rank": 1, "input": "theirs"})),
            json!({"input": {"keyword": "a"}, "rank": 1})
        );
        assert_eq!(
            with_input(&input, json!(5)),
            json!({"input": {"keyword": "a"}, "value": 5})
        );
        let row = with_input(&input, json!({"rank": 1}));
        assert_eq!(row.as_object().unwrap().keys().next().unwrap(), INPUT_KEY);
    }
}
