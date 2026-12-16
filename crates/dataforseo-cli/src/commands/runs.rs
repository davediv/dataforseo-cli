//! `dfs runs`: the runs the ledger keeps, and collecting them again.
//!
//! `list` shows the runs, newest first; `show` prints one run's record; `resume` collects a
//! run's results; `prune` deletes old runs. Runs older than 30 days are deleted on their
//! own, because the API no longer holds their results.
//!
//! Resume fetches again every result that is ready, those printed before included, so that
//! one command always yields the run's complete output. It asks the host the run posted
//! to, waits for tasks still queued under the same wait limit as `dfs api --wait`, and can
//! be repeated until the run is complete. It pays for nothing it paid for before: it posts
//! only the inputs a run stopped at its cost cap never sent, under the cap in force then
//! (`--max-cost`), and a Live run sends only those.

use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::clock::timestamp;
use crate::config::parse_max_cost;
use crate::failure::Failure;
use crate::ledger::{Ledger, Run};
use crate::output::{self, RowFormat, counted};
use crate::polished;
use crate::shape::{Shape, ShapeArgs};
use crate::shell::Shell;
use crate::workflow::{self, Limits, Options};

/// What `dfs runs` does.
#[derive(Debug, Subcommand)]
pub enum RunsCommand {
    /// List the runs, newest first: id, endpoint, status, task count, cost and start time
    List,
    /// Show one run's record: its endpoint, inputs, task ids, status, cost and times
    Show {
        /// The run's id
        id: String,
    },
    /// Collect a run's results: every result that is ready, those printed before included.
    /// It pays for nothing it paid for before: a run its cost cap stopped sends only the
    /// inputs it never sent
    Resume(ResumeArgs),
    /// Delete the runs started at least a given time ago
    Prune {
        /// How old a run must be to go: a number of days, or a number followed by d, h, m or
        /// s, such as 7d or 12h
        #[arg(long, value_name = "AGE", value_parser = parse_age)]
        older_than: Duration,
    },
}

/// The flags of `dfs runs resume`.
#[derive(Debug, Args)]
#[command(after_help = "Examples:\n  \
    dfs runs resume mj3x9k2fq7a1\n  \
    dfs runs resume mj3x9k2fq7a1 --wait-limit 300 --fields title,url\n  \
    dfs runs resume mj3x9k2fq7a1 --max-cost 5")]
pub struct ResumeArgs {
    /// The run's id, as `dfs runs list` shows it
    pub id: String,

    /// Print each task's whole response, as the API sent it, instead of its results
    #[arg(long)]
    pub raw: bool,

    /// Collect the complete results instead of the trimmed ones
    #[arg(long)]
    pub full: bool,

    /// The most seconds to wait for tasks still queued. The wait-limit setting, 100 unless
    /// it is set, applies otherwise
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    pub wait_limit: Option<u64>,

    /// The most the whole run may cost, in USD, the cost of what it sent before included.
    /// A run the cost cap stopped posts the inputs it never sent while its cost is below
    /// this. The cost-cap setting, 1 unless it is set, applies otherwise
    #[arg(long, value_name = "USD", value_parser = parse_max_cost)]
    pub max_cost: Option<f64>,

    #[command(flatten)]
    pub shape: ShapeArgs,
}

/// Runs `dfs runs`.
pub fn execute(command: RunsCommand, shell: &mut Shell) -> Result<(), Failure> {
    match command {
        RunsCommand::List => list(shell),
        RunsCommand::Show { id } => show(shell, &id),
        RunsCommand::Resume(args) => resume(shell, args),
        RunsCommand::Prune { older_than } => prune(shell, older_than),
    }
}

/// Prints one row per run, newest first: a table on a terminal, data otherwise.
fn list(shell: &mut Shell) -> Result<(), Failure> {
    let rows: Vec<Value> = shell.ledger()?.list()?.iter().map(row).collect();
    if !shell.readable() {
        return output::data(shell, Value::Array(rows));
    }
    if rows.is_empty() {
        shell.note("No runs.");
        return Ok(());
    }
    output::print_rows(shell, RowFormat::Table, rows, None)
}

/// A run as `dfs runs list` shows it.
fn row(run: &Run) -> Value {
    json!({
        "id": run.id,
        "endpoint": run.endpoint,
        "status": run.status,
        "task_count": run.tasks.len(),
        "cost": run.cost,
        "started_at": timestamp(run.started_at),
    })
}

/// Prints a run's whole record, its times as UTC timestamps.
fn show(shell: &mut Shell, id: &str) -> Result<(), Failure> {
    let run = find(&shell.ledger()?, id)?;
    let mut record = serde_json::to_value(&run)
        .map_err(|error| Failure::unexpected(format!("cannot show run {id}: {error}")))?;
    record["started_at"] = timestamp(run.started_at).into();
    record["updated_at"] = timestamp(run.updated_at).into();
    output::record(shell, record)
}

/// Collects a run's results again, and prints them as `dfs api --wait` does.
fn resume(shell: &mut Shell, args: ResumeArgs) -> Result<(), Failure> {
    let started = Instant::now();
    let shape = Shape::new(&args.shape)?;
    let ledger = shell.ledger()?;
    let run = find(&ledger, &args.id)?;
    // A polished command's run prints its compact rows, as the command did, unless --full
    // asks for the complete results.
    let options = Options {
        raw: args.raw,
        full: args.full,
        wait_limit: args.wait_limit,
        limits: Limits {
            concurrency: None,
            max_cost: args.max_cost,
        },
        command: run.command.as_deref().and_then(polished::find),
    };
    workflow::resume(shell, &shape, &ledger, run, options, started)
}

/// Deletes the runs started at least `older_than` ago, and prints their ids.
fn prune(shell: &mut Shell, older_than: Duration) -> Result<(), Failure> {
    let removed = shell.ledger()?.prune(older_than)?;
    shell.note(&format!("Removed {}.", counted(removed.len(), "run")));
    let readable = || removed.iter().map(|id| format!("{id}\n")).collect();
    output::print(shell, readable, || json!(removed))
}

/// The run with this id; a usage error when the ledger has none.
fn find(ledger: &Ledger, id: &str) -> Result<Run, Failure> {
    ledger.get(id)?.ok_or_else(|| {
        Failure::usage(format!("there is no run {id}"))
            .with_hint("See the runs there are with `dfs runs list`.")
    })
}

/// An age as `--older-than` takes it: a whole number of days, or a whole number followed by
/// `d`, `h`, `m` or `s`.
fn parse_age(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let (number, unit) = match text.find(|c: char| !c.is_ascii_digit()) {
        Some(at) => text.split_at(at),
        None => (text, "d"),
    };
    let invalid = || format!("{text:?} is not an age such as 7d, 12h, 30m or 7");
    let seconds_per = match unit {
        "d" => 24 * 60 * 60,
        "h" => 60 * 60,
        "m" => 60,
        "s" => 1,
        _ => return Err(invalid()),
    };
    let number: u64 = number.parse().map_err(|_| invalid())?;
    Ok(Duration::from_secs(number.saturating_mul(seconds_per)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_age_is_days_unless_it_names_its_unit() {
        let day = 24 * 60 * 60;
        assert_eq!(parse_age("7"), Ok(Duration::from_secs(7 * day)));
        assert_eq!(parse_age("7d"), Ok(Duration::from_secs(7 * day)));
        assert_eq!(parse_age("12h"), Ok(Duration::from_secs(12 * 60 * 60)));
        assert_eq!(parse_age("30m"), Ok(Duration::from_secs(30 * 60)));
        assert_eq!(parse_age("0s"), Ok(Duration::ZERO));
        for wrong in ["", "d", "7w", "-1d", "1.5d", "seven"] {
            assert!(parse_age(wrong).is_err(), "{wrong}");
        }
    }
}
