//! The Standard task workflow: post the tasks, record the run in the ledger, wait for the
//! tasks, and collect their results.
//!
//! `dfs api <…/task_post> --wait` runs it, and so does `--input` on a task-post endpoint.
//! The run is recorded before anything is posted, its id goes on stderr before any waiting,
//! and every task is tagged with it unless the caller tagged the task. The tasks are posted
//! [`POST_BATCH`] to a request. The results come from the endpoint's `task_get` sibling (its
//! `advanced` variant unless another is asked for), several asked for at once, trimmed
//! unless `--full` is given. A single call prints them as a Live call prints its results; a
//! bulk run streams their rows as each task completes (see [`crate::bulk`]).
//!
//! Waiting is bounded by the wait limit: 100 seconds unless the config file or a flag sets
//! another. At the limit the command prints what it collected, the run id and the command
//! that collects the rest, and exits 6. Nothing is lost: the ledger holds the task ids, and
//! fetching a result again is free.
//!
//! Each task's result endpoint is asked for its result directly, and answers `40601` or
//! `40602` while the task is still queued. The readiness list (`tasks_ready`) is not used: it
//! stops listing a task once the task is collected, keeps 3 days and 1,000 tasks, and on the
//! sandbox lists dummy tasks, while asking for a result is free and always answers.
//!
//! Posting is bounded by the cost cap: 1 USD unless the config file or `--max-cost` sets
//! another. The first post of a run always goes; each later one goes only while the cost the
//! API reported for the run stays below the cap, so a run passes its cap by at most one
//! post. A run the cap stops is collected as far as it was posted, and the command exits 7
//! with the run id, its cost, the cap and the command that goes on under a higher one.
//!
//! `dfs runs resume` collects a recorded run the same way: it fetches every result again,
//! those printed before included, from the host the run posted to. It posts nothing a run
//! posted before: only the inputs a run stopped at its cost cap never sent, under the cap
//! in force then.

use std::collections::HashSet;
use std::time::{Duration, Instant as StdInstant, SystemTime};

use clap::Args;
use dataforseo_client::catalogue::{Catalogue, Endpoint, Kind, placeholder};
use dataforseo_client::{Client, Error, Response, Task, trimmed_path};
use serde_json::{Map, Value};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::bulk::{POST_BATCH, Sink, batches, finished};
use crate::config::{
    Config, ConfigFile, DEFAULT_CONCURRENCY, DEFAULT_COST_CAP, DEFAULT_WAIT_LIMIT, MAX_CONCURRENCY,
    named_profile, parse_max_cost,
};
use crate::credentials::{self, Credentials};
use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::ledger::{Ledger, NewRun, Run, RunStatus, TaskRecord, TaskStatus};
use crate::lost;
use crate::output::{self, counted, items_in, summary_tail};
use crate::polished::Spec;
use crate::shape::Shape;
use crate::shell::{self, Reporter, Shell};

/// How long to wait between two rounds of asking for the results of queued tasks.
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// The status codes of a task that is not ready yet: handed to a worker, and in the queue.
const QUEUED_CODES: [u32; 2] = [40601, 40602];

/// The status code of a task whose results the API no longer holds.
const EXPIRED_CODE: u32 = 40403;

/// Whether a status code says that the task failed for good, so that asking for its result
/// again gives the same answer: the search engine or the task's execution failed (40101,
/// 40103), the task was deleted (40105), a model or the target page ran out of time (40107,
/// 50401, 50402), the target was unfit (40404 to 40408), or a field of the task was invalid
/// (405xx).
///
/// Any other refusal is about the request rather than the task, such as the credentials,
/// the balance, the IP address, the path, or a task id another account posted (40401), or
/// says the API is in trouble: it stops the collection and leaves the task to a resume.
const fn failed_for_good(code: u32) -> bool {
    matches!(
        code,
        40101 | 40103 | 40105 | 40107 | 40404..=40408 | 40500..=40599 | 50401 | 50402
    )
}

/// The result variant collected unless another is asked for.
const DEFAULT_VARIANT: &str = "advanced";

/// The endpoints a run goes through: the one its tasks are posted to, and the one their
/// results come from.
#[derive(Debug, Clone, Copy)]
pub struct Plan<'a> {
    post: &'a Endpoint,
    results: &'a Endpoint,
}

impl<'a> Plan<'a> {
    /// The plan for a call to `path`, collecting the results `variant` names (`advanced`
    /// when it names none and the endpoint has it, its first results otherwise).
    ///
    /// A usage error when `path` is not a task-post endpoint of the catalogue, when the
    /// endpoint has no task-result sibling, or when it has no variant of that name.
    pub fn new(
        catalogue: &'a Catalogue,
        path: &str,
        variant: Option<&str>,
    ) -> Result<Self, Failure> {
        let Some(post) = catalogue
            .get(path)
            .filter(|endpoint| endpoint.kind() == Kind::TaskPost)
        else {
            return Err(Failure::usage(format!(
                "--wait runs the task workflow, which starts at a task_post endpoint, and \
                 {path} is not one"
            ))
            .with_hint("Call it without --wait, or find its task_post path with `dfs search`."));
        };
        let siblings = catalogue.results_of(post);
        if siblings.is_empty() {
            return Err(Failure::usage(format!(
                "{} has no task_get endpoint in the catalogue to collect results from",
                post.path()
            ))
            .with_hint(
                "Post without --wait, and fetch the results with `dfs api` on its endpoint.",
            ));
        }
        let variants: Vec<String> = siblings.iter().map(|results| variant_of(results)).collect();
        let position = |name: &str| variants.iter().position(|variant| variant == name);
        let chosen = match variant {
            Some(name) => position(name).ok_or_else(|| unknown_variant(post, name, &variants))?,
            None => position(DEFAULT_VARIANT).unwrap_or(0),
        };
        Ok(Self {
            post,
            results: siblings[chosen],
        })
    }
}

/// The failure for a task-post endpoint without the variant of results asked for.
fn unknown_variant(post: &Endpoint, variant: &str, variants: &[String]) -> Failure {
    let named: Vec<&str> = variants
        .iter()
        .map(String::as_str)
        .filter(|variant| !variant.is_empty())
        .collect();
    let failure = Failure::usage(format!(
        "{} has no {variant} results to collect",
        post.path()
    ));
    if named.is_empty() {
        failure.with_hint("Leave out --result: it has one kind of result.")
    } else {
        failure.with_hint(format!("Use --result with one of: {}.", named.join(", ")))
    }
}

/// The variant of a task-result endpoint: what its path says between `task_get` and the task
/// id, such as `advanced` or `html`. Empty for an endpoint with one kind of result.
fn variant_of(results: &Endpoint) -> String {
    let segments: Vec<&str> = results
        .path()
        .split('/')
        .skip_while(|segment| *segment != "task_get")
        .skip(1)
        .filter(|segment| placeholder(segment).is_none())
        .collect();
    segments.join("/")
}

/// How a run of the workflow prints, collects and waits.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Print each task's whole response instead of its results.
    pub raw: bool,
    /// `--full`: the complete result, not the trimmed one, and for a polished command not
    /// its compact rows.
    pub full: bool,
    /// The wait limit `--wait-limit` gives, in seconds.
    pub wait_limit: Option<u64>,
    /// `--concurrency` and `--max-cost`.
    pub limits: Limits,
    /// The polished command the run belongs to, which the ledger records. None for a
    /// generic call.
    pub command: Option<&'static Spec>,
}

/// The flags that bound a run's requests: how many go at once, and the most the run may
/// cost.
#[derive(Debug, Clone, Copy, Default, Args)]
pub struct Limits {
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
}

impl Options {
    /// The polished command whose compact rows a run prints: none for a generic call, with
    /// `--raw`, or with `--full`.
    pub fn compact_command(&self) -> Option<&'static Spec> {
        self.command.filter(|_| !self.full && !self.raw)
    }

    /// Whether to collect the complete result: with `--full`, and always for a polished
    /// command, whose compact rows are projected from it.
    fn complete(&self) -> bool {
        self.full || self.command.is_some()
    }
}

/// Tasks to send, each with the position of the input it covers.
pub type Work = Vec<(usize, Map<String, Value>)>;

/// What a run posts.
#[derive(Debug, Clone, PartialEq)]
pub struct Tasks {
    /// The task each input is posted as, which the ledger records as the input (see
    /// [`Run::inputs`]).
    pub tasks: Vec<Map<String, Value>>,
    /// Whether the inputs came from `--input`. See [`Run::bulk`].
    pub bulk: bool,
}

impl Tasks {
    /// The tasks of a request body: the objects of its list, or the body itself when it is
    /// one object.
    pub fn of_body(body: Option<Value>) -> Result<Self, Failure> {
        Ok(Self {
            tasks: tasks_of(body)?,
            bulk: false,
        })
    }

    /// The inputs the ledger records: each task as it is posted, before its tag.
    pub fn inputs(&self) -> Vec<Value> {
        self.tasks.iter().cloned().map(Value::Object).collect()
    }
}

/// What a run reads from its flags and the config file, besides the credentials.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// The longest the run waits for its tasks.
    pub limit: Duration,
    /// How many requests it sends at once.
    pub concurrency: usize,
    /// The most it may cost, in USD: once the cost reported for it reaches this, it sends
    /// no further request.
    pub cost_cap: f64,
}

/// Runs the workflow for `tasks`, posted to `plan`'s task-post endpoint: records the run,
/// posts its tasks, waits for them and prints their results. `started` is when the command
/// started: the wait limit counts from it.
pub fn run(
    shell: &mut Shell,
    shape: &Shape,
    plan: Plan<'_>,
    tasks: Tasks,
    options: Options,
    started: StdInstant,
) -> Result<(), Failure> {
    let inputs = tasks.inputs();
    let Tasks { mut tasks, bulk } = tasks;
    let (settings, credentials) = settings(shell, &options)?;
    let sandbox = shell.options().sandbox;
    let client = credentials::connect(shell, credentials, sandbox)?;
    let ledger = shell.ledger()?;

    // The caller's own tag, when they gave one, tags the run; the run id does otherwise.
    let tag = tasks
        .iter()
        .find_map(|task| task.get("tag").and_then(Value::as_str))
        .map(str::to_owned);
    let run = ledger.create(NewRun {
        endpoint: plan.post.path().to_owned(),
        results: plan.results.path().to_owned(),
        sandbox,
        inputs,
        tag,
        bulk,
        command: options.command.map(|spec| spec.name.to_owned()),
    })?;
    for task in &mut tasks {
        tag_task(task, &run.tag);
    }

    shell.note(&format!(
        "run {}: posting {} to {}, then waiting up to {} s for the results",
        run.id,
        counted(tasks.len(), "task"),
        plan.post.path(),
        settings.limit.as_secs()
    ));
    let poster = Poster::new(shell, &client, &ledger, plan.post, &run, settings.cost_cap);
    let collector = Collector::new(shell, &client, &ledger, options, settings, started);
    let work = tasks.into_iter().enumerate().collect();
    post_and_collect(shell, shape, run, Some((poster, work)), collector, true)
}

/// Posts `posting`'s tasks, when there are any, then collects `run`, prints its results as
/// they come, and concludes it ([`finish`]). With `wait_first`, one poll interval passes
/// before the first round of asking, as after posting.
fn post_and_collect(
    shell: &mut Shell,
    shape: &Shape,
    mut run: Run,
    posting: Option<(Poster<'_>, Work)>,
    collector: Collector<'_>,
    wait_first: bool,
) -> Result<(), Failure> {
    let (settings, started) = (collector.settings, collector.started);
    let mut sink = Sink::of_run(shell, shape, run.bulk, &collector.options);
    let collection = shell::block_on(async {
        if let Some((poster, work)) = posting {
            poster.post(&mut run, work).await?;
        }
        collector.collect(&mut run, wait_first, &mut sink).await
    })?;
    let printed = sink.finish();
    finish(shell, &run, collection?, printed, settings, started)
}

/// Tags a task with `tag`, unless the caller tagged it.
fn tag_task(task: &mut Map<String, Value>, tag: &str) {
    if task.get("tag").is_none_or(Value::is_null) {
        task.insert("tag".to_owned(), tag.into());
    }
}

/// Collects a recorded run again and prints its results as [`run`] does: every result that
/// is ready, those printed before included, from the host the run posted to. A run its cost
/// cap stopped first posts the inputs it never sent, under the cap in force now; a Live run
/// sends them (see [`crate::bulk::resume`]). `started` is when the command started: the
/// wait limit counts from it.
pub fn resume(
    shell: &mut Shell,
    shape: &Shape,
    ledger: &Ledger,
    mut run: Run,
    options: Options,
    started: StdInstant,
) -> Result<(), Failure> {
    if run.status == RunStatus::Expired {
        return Err(expired_failure(&run.id));
    }
    let capped = run.status == RunStatus::StoppedAtCostCap;
    if run.results.is_empty() && capped {
        return crate::bulk::resume(shell, shape, ledger, run, &options, started);
    }
    if run.results.is_empty() {
        return Err(Failure::usage(format!(
            "run {} has no results to collect: its tasks went to {}, which answers at once \
             and keeps no results",
            run.id, run.endpoint
        )));
    }
    if run.tasks.is_empty() {
        // Its post got no reply: the tasks it may have made are unknown, and the run is kept
        // as it is to say so.
        return Err(Failure::usage(format!(
            "run {} has no task to collect: its post got no reply",
            run.id
        ))
        .with_hint(format!(
            "Any task the API made for it carries tag {}: look for it among the endpoint's \
             ready tasks.",
            run.tag
        )));
    }
    let (settings, credentials) = settings(shell, &options)?;
    let client = credentials::connect(shell, credentials, run.sandbox)?;
    let mut unposted = if capped {
        unposted_tasks(&run)?
    } else {
        Vec::new()
    };
    for (_, task) in &mut unposted {
        tag_task(task, &run.tag);
    }
    let posting = if unposted.is_empty() {
        None
    } else {
        let post = Catalogue::embedded().get(&run.endpoint).ok_or_else(|| {
            Failure::unexpected(format!("{} is not in the catalogue", run.endpoint))
        })?;
        shell.note(&format!(
            "run {}: posting the {} it never sent, under a cost cap of {} USD",
            run.id,
            counted(unposted.len(), "input"),
            output::cost(settings.cost_cap)
        ));
        // Until the posting ends, the run is posting: should it stop on the way, a resume
        // does not post these inputs again, as some may have been paid for.
        run.status = RunStatus::Posting;
        ledger.save(&mut run)?;
        let poster = Poster::new(shell, &client, ledger, post, &run, settings.cost_cap);
        Some((poster, unposted))
    };
    let collector = Collector::new(shell, &client, ledger, options, settings, started);
    post_and_collect(shell, shape, run, posting, collector, false)
}

/// The settings and the credentials of a run, from one reading of the config file at most.
/// Each setting is the flag's, else the config file's, else its default: a wait limit of
/// 100 seconds, a concurrency of 5 (and never more than 30), and a cost cap of 1 USD.
pub fn settings(shell: &Shell, options: &Options) -> Result<(Settings, Credentials), Failure> {
    let Options {
        wait_limit,
        limits: Limits {
            concurrency,
            max_cost,
        },
        ..
    } = *options;
    let (config, credentials) = match credentials::from_env(shell.env()) {
        // Nothing is left to read from the file.
        Some(credentials)
            if wait_limit.is_some() && concurrency.is_some() && max_cost.is_some() =>
        {
            (Config::default(), credentials)
        }
        Some(credentials) => (ConfigFile::open(shell)?.1, credentials),
        None => {
            let (_, config, profile) = ConfigFile::open(shell)?;
            let credentials = credentials::of_profile(&config, profile)?;
            (config, credentials)
        }
    };
    let seconds = wait_limit
        .or(config.wait_limit)
        .unwrap_or(DEFAULT_WAIT_LIMIT);
    let concurrency = concurrency
        .or(config.concurrency)
        .unwrap_or(DEFAULT_CONCURRENCY)
        .clamp(1, MAX_CONCURRENCY);
    let settings = Settings {
        limit: Duration::from_secs(seconds),
        concurrency: usize::try_from(concurrency).unwrap_or(1),
        cost_cap: max_cost.or(config.cost_cap).unwrap_or(DEFAULT_COST_CAP),
    };
    Ok((settings, credentials))
}

/// The inputs a run never sent, each with the task it is sent as: those its cost cap
/// stopped it before.
pub fn unposted_tasks(run: &Run) -> Result<Work, Failure> {
    run.unposted_inputs()
        .into_iter()
        .map(|input| match run.inputs.get(input) {
            Some(Value::Object(task)) => Ok((input, task.clone())),
            _ => Err(Failure::unexpected(format!(
                "run {} records an input that is not a task object",
                run.id
            ))),
        })
        .collect()
}

/// Whether a run that has spent `spent` USD may send one more request under `cost_cap`:
/// its `first` request always goes, and a later one while the cost is below the cap.
pub fn may_send(first: bool, spent: f64, cost_cap: f64) -> bool {
    first || spent < cost_cap
}

/// The command that collects a run again. It names the profile `--profile` or
/// `DATAFORSEO_PROFILE` chose, because the run's tasks can only be fetched by the account
/// that posted them, and another shell may not set that variable.
fn resume_command(shell: &Shell, id: &str) -> String {
    match named_profile(shell) {
        Some(profile) => format!("dfs runs resume {id} --profile {profile}"),
        None => format!("dfs runs resume {id}"),
    }
}

/// The task objects of a request body: the objects of its list, or the body itself when it
/// is one object.
fn tasks_of(body: Option<Value>) -> Result<Vec<Map<String, Value>>, Failure> {
    let not_tasks =
        || Failure::usage("with --wait, the request body must be a list of task objects");
    let tasks = match body {
        Some(Value::Array(items)) => items
            .into_iter()
            .map(|item| match item {
                Value::Object(task) => Ok(task),
                _ => Err(not_tasks()),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(Value::Object(task)) => vec![task],
        _ => return Err(not_tasks()),
    };
    if tasks.is_empty() {
        return Err(Failure::usage("the request body holds no task to post"));
    }
    Ok(tasks)
}

/// The hint that names `command`, which collects a run again, at no cost.
fn resume_hint(command: &str) -> String {
    format!("Collect the rest later, at no cost, with `{command}`.")
}

/// Posts a run's tasks.
struct Poster<'a> {
    client: &'a Client,
    ledger: &'a Ledger,
    reporter: Reporter,
    /// The task-post endpoint.
    path: &'a str,
    /// The task list of the endpoint's family, which the lost-reply check reads.
    task_list: Option<&'static Endpoint>,
    /// The command that collects the run again.
    resume: String,
    /// The run's cost cap, in USD.
    cost_cap: f64,
}

impl<'a> Poster<'a> {
    /// The poster of `run`'s tasks to `post`, under `cost_cap`.
    fn new(
        shell: &Shell,
        client: &'a Client,
        ledger: &'a Ledger,
        post: &'a Endpoint,
        run: &Run,
        cost_cap: f64,
    ) -> Self {
        Self {
            client,
            ledger,
            reporter: shell.reporter(),
            path: post.path(),
            task_list: lost::task_list_of(post),
            resume: resume_command(shell, &run.id),
            cost_cap,
        }
    }

    /// Posts `work`, each task with the position of the input it covers, [`POST_BATCH`] to a
    /// request, and records in the run each task the API accepted, which input it covers,
    /// and what it cost.
    ///
    /// The run's first post always goes; a later one only while the run's cost is below the
    /// cap. When the cap stops the posting, the run is [`RunStatus::StoppedAtCostCap`], and
    /// what it posted is collected as usual.
    ///
    /// A post that fails stops the posting; a post that got no reply first goes through the
    /// lost-reply check ([`Poster::post_batch`]). When no task was posted before the failure,
    /// the run is deleted; otherwise it is kept with the tasks it has, to be collected by a
    /// resume. When the API accepted no task at all there is nothing to collect: the run is
    /// deleted, and the first task's failure returned.
    async fn post(&self, run: &mut Run, work: Work) -> Result<(), Failure> {
        let mut first_failure = None;
        let mut capped = false;
        for batch in batches(work, POST_BATCH) {
            if !may_send(run.tasks.is_empty(), run.cost, self.cost_cap) {
                capped = true;
                break;
            }
            let (positions, batch) = batch.into_iter().unzip();
            let failure = self.post_batch(run, positions, batch).await?;
            first_failure = first_failure.or(failure);
            self.ledger.save(run)?;
        }
        if run.failed_tasks().count() == run.tasks.len() {
            report_failed_tasks(&self.reporter, run);
            self.ledger.delete(&run.id)?;
            return Err(match first_failure {
                Some(first) => Failure::from(&first),
                None => Failure::unexpected("the API accepted the request but created no task"),
            });
        }
        run.status = if capped {
            RunStatus::StoppedAtCostCap
        } else {
            RunStatus::Waiting
        };
        self.ledger.save(run)
    }

    /// Posts one batch, whose tasks cover the inputs at `positions`, and records the tasks
    /// the API made. Returns the first task failure of the answer, if any.
    ///
    /// When the reply is lost, the tasks the task list holds for the batch are recorded as
    /// posted, and only the others are posted again, once (see [`crate::lost`]).
    async fn post_batch(
        &self,
        run: &mut Run,
        mut positions: Vec<usize>,
        mut batch: Vec<Map<String, Value>>,
    ) -> Result<Option<Error>, Failure> {
        let mut posted_again = false;
        loop {
            let since = SystemTime::now();
            let body = Value::Array(batch.iter().cloned().map(Value::Object).collect());
            let error = match self.client.post(self.path, &body).await {
                Ok(response) => {
                    record_posted(run, &positions, &response);
                    return Ok(response.check().err());
                }
                Err(error) => error,
            };
            if !lost::is_lost_reply(&error) {
                return Err(self.unposted(run, &error));
            }
            let missing = self.look_up(run, &positions, &batch, since).await?;
            if missing.is_empty() {
                return Ok(None);
            }
            if posted_again {
                return Err(self.unresolved(
                    run,
                    &format!(
                        "posting {} again got no reply either",
                        counted(missing.len(), "task")
                    ),
                ));
            }
            posted_again = true;
            positions = missing.iter().map(|&at| positions[at]).collect();
            batch = missing.iter().map(|&at| batch[at].clone()).collect();
            self.reporter.warn(&format!(
                "run {}: posting again the {} the API did not make",
                run.id,
                counted(batch.len(), "task")
            ));
        }
    }

    /// Records in the run the tasks the task list holds for a batch whose reply was lost,
    /// and returns the positions in the batch of those it does not hold, which may be
    /// posted again. `since` is when the batch was posted.
    ///
    /// When the task list cannot be read, or what it holds cannot be told apart, nothing may
    /// be posted again: the failure (exit 8) names the run, to be inspected or resumed.
    async fn look_up(
        &self,
        run: &mut Run,
        positions: &[usize],
        batch: &[Map<String, Value>],
        since: SystemTime,
    ) -> Result<Vec<usize>, Failure> {
        self.reporter.warn(&format!(
            "run {}: a post of {} got no reply; looking its tasks up in the task list before \
             posting again",
            run.id,
            counted(batch.len(), "task")
        ));
        let Some(task_list) = self.task_list else {
            return Err(self.unresolved(run, "the endpoint's family has no task list to look in"));
        };
        // The task list is searched by the run's tag: a task tagged otherwise by the caller
        // would not be found there, and would be posted, and paid for, again.
        let run_tag = Some(run.tag.as_str());
        if batch
            .iter()
            .any(|task| task.get("tag").and_then(Value::as_str) != run_tag)
        {
            return Err(self.unresolved(
                run,
                "its tasks carry tags of their own, by which the task list cannot be searched",
            ));
        }
        let listed = match lost::tagged(self.client, task_list.path(), &run.tag, since).await {
            Ok(listed) => listed,
            Err(error) => {
                let reason = format!("the task list cannot be read: {}", error.message());
                return Err(self.unresolved(run, &reason));
            }
        };
        let known: HashSet<&str> = run.tasks.iter().map(|task| task.id.as_str()).collect();
        let listed = listed
            .into_iter()
            .filter(|found| !known.contains(found.id.as_str()))
            .collect();
        let Some(found) = lost::match_batch(batch, listed, run.tag == run.id) else {
            return Err(self.unresolved(
                run,
                "the tasks the task list holds for its tag cannot be told apart",
            ));
        };
        for (at, listed) in found.adopted {
            let mut record = TaskRecord::queued(listed.id, [positions[at]]);
            record.cost = listed.cost;
            run.cost += listed.cost.unwrap_or_default();
            run.tasks.push(record);
        }
        self.ledger.save(run)?;
        Ok(found.missing)
    }

    /// The failure of a post that failed for a reason other than a lost reply. When the run
    /// has no task yet, nothing was posted, and it is deleted; otherwise it is kept, to be
    /// collected by a resume.
    fn unposted(&self, run: &mut Run, error: &Error) -> Failure {
        let failure = Failure::from(error);
        if run.tasks.is_empty() {
            if let Err(unrecorded) = self.ledger.delete(&run.id) {
                self.reporter.warn(unrecorded.message());
            }
            return failure;
        }
        if let Err(unrecorded) = self.ledger.save(run) {
            self.reporter.warn(unrecorded.message());
        }
        failure.with_hint(resume_hint(&self.resume))
    }

    /// The failure of a post whose reply was lost when the lost-reply check cannot tell what
    /// the API made, for `reason`: nothing is posted again, and the run is kept as it is.
    fn unresolved(&self, run: &mut Run, reason: &str) -> Failure {
        if let Err(unrecorded) = self.ledger.save(run) {
            self.reporter.warn(unrecorded.message());
        }
        Failure::new(
            FailureKind::Network,
            format!(
                "run {}: a post got no reply and {reason}, so nothing is posted again: no task \
                 is paid for twice",
                run.id
            ),
        )
        .with_hint(format!(
            "See what the run holds with `dfs runs show {id}`, and collect the tasks it posted \
             with `{resume}`. Any task the API made for it carries tag {tag}.",
            id = run.id,
            resume = self.resume,
            tag = run.tag
        ))
    }
}

/// Records in the run the tasks one post created, and what they cost. The post's tasks
/// cover the inputs at `positions`, one each, in order.
fn record_posted(run: &mut Run, positions: &[usize], response: &Response) {
    for (&input, task) in positions.iter().zip(response.tasks()) {
        if let Some(id) = task.id() {
            run.tasks.push(task_record(id, input, task));
        }
    }
    run.cost += response.total_cost().unwrap_or_default();
}

/// The ledger's record of a task the API answered, with id `id`, covering the input at
/// `input`: queued, or failed with the API's message.
pub fn task_record(id: &str, input: usize, task: &Task) -> TaskRecord {
    let mut record = TaskRecord::queued(id, [input]);
    record.status_code = task.status_code();
    record.cost = task.cost();
    if let Some(error) = task.error() {
        record.status = TaskStatus::Failed;
        record.message = Some(error.message().to_owned());
    }
    record
}

/// Fetches the results of a run's tasks, waiting for those still queued.
struct Collector<'a> {
    client: &'a Client,
    ledger: &'a Ledger,
    options: Options,
    /// How long to wait between two rounds of asking.
    poll: Duration,
    /// The run's settings: how many results to ask for at once, the wait limit and the
    /// cost cap.
    settings: Settings,
    /// When the command started: the wait limit counts from it.
    started: StdInstant,
    /// When to stop waiting: the wait limit.
    deadline: Instant,
}

/// What collecting a run's tasks gave.
#[derive(Debug, Default)]
struct Collection {
    /// How many tasks were fetched.
    fetched: usize,
    /// The rows their results hold.
    items: usize,
    /// A failure that stopped the collection early, such as a network failure.
    stopped: Option<Failure>,
}

/// What asking a task's result endpoint gave.
enum Fetched {
    /// The result.
    Ready(Response),
    /// The task is still queued, with this code.
    Queued(u32),
    /// The task failed for good.
    Failed(Error),
    /// The API no longer holds the task's result.
    Expired,
    /// The request failed in a way that says nothing of the task, such as a network failure
    /// or a refusal of the account: a resume asks again.
    Stopped(Error),
}

impl Fetched {
    /// What an answer says, whatever its shape: a complete response holds the task's
    /// status in its one task, and a trimmed one, which has no envelope, at its top level.
    fn of(answer: Result<Response, Error>) -> Self {
        let error = match answer {
            Ok(response) => match response.tasks().first().and_then(Task::error) {
                Some(error) => error.clone(),
                None => return Self::Ready(response),
            },
            Err(error) => error,
        };
        match error.api_code() {
            Some(EXPIRED_CODE) => Self::Expired,
            Some(code) if QUEUED_CODES.contains(&code) => Self::Queued(code),
            Some(code) if failed_for_good(code) => Self::Failed(error),
            _ => Self::Stopped(error),
        }
    }
}

impl<'a> Collector<'a> {
    /// A collector that asks `client` and records in `ledger` until the wait limit of
    /// `settings`, counted from `started`.
    fn new(
        shell: &Shell,
        client: &'a Client,
        ledger: &'a Ledger,
        options: Options,
        settings: Settings,
        started: StdInstant,
    ) -> Self {
        Self {
            client,
            ledger,
            options,
            poll: shell.env().poll_interval().unwrap_or(POLL_INTERVAL),
            deadline: Instant::from_std(started + settings.limit),
            settings,
            started,
        }
    }

    /// Fetches the result of every task of `run` that has not failed, a task collected
    /// before included, until each is fetched or failed or the deadline comes, and hands
    /// each result to `sink` as it comes. Several results are asked for at once, as many as
    /// the concurrency allows. A request still running at the deadline is dropped: fetching
    /// a result again is free. The run's record follows each task collected or failed, and
    /// its status says where it ended. When the API says a task's results have expired, the
    /// run is marked expired and the collection stops.
    ///
    /// With `wait_first`, one interval passes before the first round, as after posting, when
    /// no task can be ready yet.
    async fn collect(
        &self,
        run: &mut Run,
        wait_first: bool,
        sink: &mut Sink<'_>,
    ) -> Result<Collection, Failure> {
        let deadline = self.deadline;
        let trimmed = !self.options.complete()
            && Catalogue::embedded()
                .get(&run.results)
                .is_some_and(Endpoint::has_trimmed_response);
        let capped = run.status == RunStatus::StoppedAtCostCap;
        let mut fetched = vec![false; run.tasks.len()];
        let mut collection = Collection::default();
        let mut wait = wait_first;
        let mut expired = false;
        'rounds: loop {
            if wait {
                sleep_until((Instant::now() + self.poll).min(deadline)).await;
            }
            wait = true;
            let mut changed = false;
            let mut waiting = pending(run, &fetched).into_iter();
            let mut asking = JoinSet::new();
            loop {
                while asking.len() < self.settings.concurrency && Instant::now() < deadline {
                    let Some(index) = waiting.next() else { break };
                    let client = self.client.clone();
                    let path = result_path(&run.results, &run.tasks[index].id, trimmed);
                    asking.spawn(async move { (index, client.get(&path).await) });
                }
                // The requests still running at the deadline are dropped with `asking`.
                let Ok(joined) = timeout_at(deadline, asking.join_next()).await else {
                    break 'rounds;
                };
                let Some(joined) = joined else { break };
                let (index, answer) = finished(joined);
                let task = &run.tasks[index];
                match Fetched::of(answer) {
                    Fetched::Ready(response) => {
                        collection.items += items_in(&response);
                        collection.fetched += 1;
                        fetched[index] = true;
                        changed |= task.status != TaskStatus::Collected;
                        sink.response(index, recorded_input(&run.inputs, task), response);
                        run.tasks[index].status = TaskStatus::Collected;
                    }
                    // Not worth a write of its own: the last save records it.
                    Fetched::Queued(code) => run.tasks[index].status_code = Some(code),
                    Fetched::Failed(error) => {
                        changed = true;
                        let task = &mut run.tasks[index];
                        task.status = TaskStatus::Failed;
                        task.status_code = error.api_code();
                        task.message = Some(error.message().to_owned());
                    }
                    Fetched::Expired => {
                        expired = true;
                        collection.stopped = Some(expired_failure(&run.id));
                        break 'rounds;
                    }
                    Fetched::Stopped(error) => {
                        collection.stopped = Some(Failure::from(&error));
                        break 'rounds;
                    }
                }
            }
            if pending(run, &fetched).is_empty() || Instant::now() >= deadline {
                break;
            }
            if changed {
                self.ledger.save(run)?;
            }
        }

        run.status = if expired {
            RunStatus::Expired
        } else if capped {
            // The inputs it never sent wait for a resume under a higher cap.
            RunStatus::StoppedAtCostCap
        } else if !run.unposted_inputs().is_empty() {
            // A post failed before these inputs went: the run stays where its posting
            // stopped, and they are not posted again (see [`unsent_failure`]).
            RunStatus::Posting
        } else if pending(run, &fetched).is_empty() {
            RunStatus::Complete
        } else if run
            .tasks
            .iter()
            .any(|task| task.status == TaskStatus::Collected)
        {
            RunStatus::PartlyCollected
        } else {
            RunStatus::Waiting
        };
        self.ledger.save(run)?;
        Ok(collection)
    }
}

/// The input a task covers, as the run records it: the first, when it covers several.
fn recorded_input<'r>(inputs: &'r [Value], task: &TaskRecord) -> Option<&'r Value> {
    task.inputs.first().and_then(|&input| inputs.get(input))
}

/// The failure of a run whose results the API no longer holds.
fn expired_failure(id: &str) -> Failure {
    Failure::new(
        FailureKind::ApiRejection,
        format!("the results of run {id} have expired: the API keeps them for 30 days"),
    )
    .with_api_code(EXPIRED_CODE)
    .with_hint("Send the request again for new results, which costs again.")
}

/// The positions of the run's tasks that have neither failed nor been fetched, in order.
fn pending(run: &Run, fetched: &[bool]) -> Vec<usize> {
    run.tasks
        .iter()
        .zip(fetched)
        .enumerate()
        .filter(|(_, (task, fetched))| task.status != TaskStatus::Failed && !**fetched)
        .map(|(index, _)| index)
        .collect()
}

/// The path that fetches a task's result: the task-result endpoint's, with the task id in
/// place of its placeholder, trimmed when asked.
fn result_path(results: &str, id: &str, trimmed: bool) -> String {
    let path = results
        .split('/')
        .map(|segment| {
            if placeholder(segment).is_some() {
                id
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    if trimmed { trimmed_path(&path) } else { path }
}

/// Ends a run once its results are printed (`printed` says how that went): the run's
/// summary goes on stderr, then the failure the run ended in, if any. Expired results end it
/// as rejected (exit 4); a failure that stopped the collection, such as a network failure,
/// as that failure, with the resume command in its hint; tasks still queued at the wait
/// limit `limit` (exit 6); failed tasks, each reported on stderr with its input, in a
/// failure of their own when every task failed (exit 4) or a partial failure (exit 5).
fn finish(
    shell: &Shell,
    run: &Run,
    collection: Collection,
    printed: Result<(), Failure>,
    settings: Settings,
    started: StdInstant,
) -> Result<(), Failure> {
    let tasks = run.tasks.len();
    let failed = run.failed_tasks().count();
    let pending = tasks - failed - collection.fetched;
    let summary = format!(
        "run {} · {} of {} collected{}",
        run.id,
        collection.fetched,
        counted(tasks, "task"),
        summary_tail(failed, collection.items, Some(run.cost), started.elapsed())
    );

    report_failed_tasks(&shell.reporter(), run);
    shell.note(&summary);
    let resume = resume_hint(&resume_command(shell, &run.id));
    let failure = if run.status == RunStatus::Expired {
        // Nothing is left to collect, so no resume is offered.
        collection.stopped
    } else if let Some(stopped) = collection.stopped {
        let hint = match stopped.hint() {
            Some(hint) => format!("{hint} {resume}"),
            None => resume,
        };
        Some(stopped.with_hint(hint))
    } else if run.status == RunStatus::StoppedAtCostCap {
        Some(cost_cap_failure(shell, run, settings.cost_cap))
    } else if pending > 0 {
        Some(
            Failure::new(
                FailureKind::WaitLimit,
                format!(
                    "the wait limit of {} s was reached with {pending} of {} not ready yet \
                     (run {})",
                    settings.limit.as_secs(),
                    counted(tasks, "task"),
                    run.id
                ),
            )
            .with_hint(resume),
        )
    } else if run.status == RunStatus::Posting {
        Some(unsent_failure(run))
    } else {
        tasks_failure(run)
    };
    output::conclude(shell, failure, printed)
}

/// The failure of a run a failed post stopped before every input was sent. Those inputs
/// are not posted again: the post may have made tasks the run never heard of, and posting
/// them again could pay for them twice.
fn unsent_failure(run: &Run) -> Failure {
    Failure::new(
        FailureKind::PartialFailure,
        format!(
            "run {}: {} of {} were never sent, as a post failed before them",
            run.id,
            run.unposted_inputs().len(),
            counted(run.inputs.len(), "input")
        ),
    )
    .with_hint(format!(
        "See which with `dfs runs show {}`, and send them in a new run if you still need them.",
        run.id
    ))
}

/// The failure a run's failed tasks end it in, when it has any: the first one's, as a
/// partial failure unless every task failed (see [`Failure::of_tasks`]).
pub fn tasks_failure(run: &Run) -> Option<Failure> {
    let failed = run.failed_tasks().count();
    run.failed_tasks()
        .next()
        .map(|first| failure_of(first).of_tasks(failed, run.tasks.len()))
}

/// The failure of a run its cost cap stopped before every input was sent: it names the run,
/// its cost, the cap, and the command that goes on under a higher cap.
pub fn cost_cap_failure(shell: &Shell, run: &Run, cost_cap: f64) -> Failure {
    let unsent = run.unposted_inputs().len();
    Failure::new(
        FailureKind::CostCap,
        format!(
            "run {} reached its cost cap: it has cost {} USD, and the cap is {} USD; {unsent} \
             of {} were not sent",
            run.id,
            output::cost(run.cost),
            output::cost(cost_cap),
            counted(run.inputs.len(), "input")
        ),
    )
    .with_hint(format!(
        "What it sent is kept, and collected again at no cost. Send the rest with `{} \
         --max-cost <n>`, n being the most the whole run may cost, in USD.",
        resume_command(shell, &run.id)
    ))
}

/// Reports each failed task of a run on stderr with the input it covers, its API code and
/// its message (see [`Reporter::report_part`]), when the run has more than one input: a run
/// of one ends in that task's own failure.
pub fn report_failed_tasks(reporter: &Reporter, run: &Run) {
    if run.inputs.len() < 2 {
        return;
    }
    for task in run.failed_tasks() {
        let input = recorded_input(&run.inputs, task)
            .cloned()
            .unwrap_or_default();
        let failure = failure_of(task);
        let mut record = Map::new();
        record.insert("task_id".to_owned(), task.id.as_str().into());
        record.insert("input".to_owned(), input.clone());
        if let Some(code) = task.status_code {
            record.insert("api_code".to_owned(), code.into());
        }
        record.insert("message".to_owned(), failure.message().into());
        let text = format!("{} · {failure}", output::text_of(&input));
        reporter.report_part(&Value::Object(record), &text);
    }
}

/// The failure a failed task of the ledger stands for.
fn failure_of(task: &TaskRecord) -> Failure {
    let message = task
        .message
        .clone()
        .unwrap_or_else(|| format!("task {} failed", task.id));
    let failure = Failure::new(FailureKind::ApiRejection, message);
    match task.status_code {
        Some(code) => failure.with_api_code(code),
        None => failure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_path_carries_the_task_id_and_the_trimmed_suffix() {
        let results = "serp/google/organic/task_get/advanced/{id}";
        assert_eq!(
            result_path(results, "0123-ab", true),
            "serp/google/organic/task_get/advanced/0123-ab.ai"
        );
        assert_eq!(
            result_path(results, "0123-ab", false),
            "serp/google/organic/task_get/advanced/0123-ab"
        );
    }

    #[test]
    fn the_advanced_results_are_collected_unless_another_variant_is_asked_for() {
        let catalogue = Catalogue::embedded();
        let path = "serp/google/organic/task_post";

        let plan = Plan::new(catalogue, path, None).unwrap();
        assert_eq!(
            plan.results.path(),
            "serp/google/organic/task_get/advanced/{id}"
        );
        let plan = Plan::new(catalogue, path, Some("html")).unwrap();
        assert_eq!(
            plan.results.path(),
            "serp/google/organic/task_get/html/{id}"
        );

        let failure = Plan::new(catalogue, path, Some("fancy")).unwrap_err();
        assert_eq!(failure.exit_code(), 2);
        assert!(failure.hint().unwrap().contains("advanced"), "{failure}");
    }

    #[test]
    fn an_endpoint_with_one_kind_of_result_collects_that_one() {
        let catalogue = Catalogue::embedded();
        let path = "ai_optimization/chat_gpt/llm_responses/task_post";

        let plan = Plan::new(catalogue, path, None).unwrap();
        assert_eq!(
            plan.results.path(),
            "ai_optimization/chat_gpt/llm_responses/task_get/{id}"
        );
    }

    #[test]
    fn only_a_task_post_endpoint_with_results_runs_the_workflow() {
        let catalogue = Catalogue::embedded();
        for path in ["serp/google/organic/live/advanced", "on_page/task_post"] {
            let failure = Plan::new(catalogue, path, None).unwrap_err();
            assert_eq!(failure.exit_code(), 2, "{path}: {failure}");
        }
        let failure = Plan::new(catalogue, "x/task_post", None).unwrap_err();
        assert_eq!(failure.exit_code(), 2);
    }

    #[test]
    fn a_body_is_a_list_of_task_objects() {
        let tasks = tasks_of(Some(
            serde_json::json!([{"keyword": "a"}, {"keyword": "b"}]),
        ));
        assert_eq!(tasks.unwrap().len(), 2);
        assert_eq!(
            tasks_of(Some(serde_json::json!({"keyword": "a"})))
                .unwrap()
                .len(),
            1
        );
        for body in [
            Some(serde_json::json!([])),
            Some(serde_json::json!([1])),
            Some(serde_json::json!("a")),
            None,
        ] {
            assert_eq!(tasks_of(body).unwrap_err().exit_code(), 2);
        }
    }
}
