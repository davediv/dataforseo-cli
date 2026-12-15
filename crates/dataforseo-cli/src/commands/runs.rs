//! `dfs runs`: the runs of queued tasks that the ledger keeps, and collecting them again.
//!
//! `list` shows the runs, newest first; `show` prints one run's record; `resume` collects a
//! run's results; `prune` deletes old runs. Runs older than 30 days are deleted on their
//! own, because the API no longer holds their results.
//!
//! Resume never posts and never pays: it fetches again every result that is ready, those
//! printed before included, so that one command always yields the run's complete output.
//! It asks the host the run posted to, waits for tasks still queued under the same wait
//! limit as `dfs api --wait`, and can be repeated until the run is complete.

use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::commands::api::counted;
use crate::credentials;
use crate::failure::Failure;
use crate::ledger::{Ledger, Run, RunStatus};
use crate::output::{self, RowFormat};
use crate::shape::{Shape, ShapeArgs};
use crate::shell::Shell;
use crate::workflow::{self, Collector, Options, Report};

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
    /// It never posts and costs nothing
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
    dfs runs resume mj3x9k2fq7a1 --wait-limit 300 --fields title,url")]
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
        "status": run.status.name(),
        "tasks": run.tasks.len(),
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
    let mut run = find(&ledger, &args.id)?;
    if run.status == RunStatus::Expired {
        return Err(workflow::expired_failure(&run.id));
    }
    if run.results.is_empty() {
        return Err(Failure::unexpected(format!(
            "run {} records no endpoint to collect its results from",
            run.id
        )));
    }
    let limit = workflow::wait_limit(shell, args.wait_limit)?;
    let client = credentials::client_for(shell, run.sandbox)?;
    let collector = Collector {
        client: &client,
        ledger: &ledger,
        options: Options {
            raw: args.raw,
            full: args.full,
            wait_limit: args.wait_limit,
        },
        poll: workflow::poll_interval(shell),
    };
    let deadline = tokio::time::Instant::from_std(started + limit);
    let collection = shell.block_on(collector.collect(&mut run, deadline, false))??;
    let report = Report {
        limit,
        elapsed: started.elapsed(),
        resume: workflow::resume_command(shell, &run.id),
    };
    workflow::finish(shell, &shape, &run, collection, &report)
}

/// Deletes the runs started at least `older_than` ago, and prints their ids.
fn prune(shell: &mut Shell, older_than: Duration) -> Result<(), Failure> {
    let removed = shell.ledger()?.prune(older_than)?;
    shell.note(&format!("removed {}", counted(removed.len(), "run")));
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
    let seconds_per = match unit {
        "d" => 24 * 60 * 60,
        "h" => 60 * 60,
        "m" => 60,
        "s" => 1,
        _ => return Err(format!("{text:?} is not an age such as 7d, 12h, 30m or 7")),
    };
    let number: u64 = number
        .parse()
        .map_err(|_| format!("{text:?} is not an age such as 7d, 12h, 30m or 7"))?;
    Ok(Duration::from_secs(number.saturating_mul(seconds_per)))
}

/// A time in seconds since the Unix epoch as a UTC timestamp, such as
/// `2026-12-15T06:07:03Z`.
fn timestamp(seconds: u64) -> String {
    let (days, second) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil_date(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second / 3600,
        second % 3600 / 60,
        second % 60
    )
}

/// The year, month and day of a number of days since 1970-01-01, in the proleptic
/// Gregorian calendar (Howard Hinnant's `civil_from_days`).
fn civil_date(days: u64) -> (u64, u64, u64) {
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_utc_dates_and_times() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_704_067_199), "2023-12-31T23:59:59Z");
        assert_eq!(timestamp(1_797_314_823), "2026-12-15T06:07:03Z");
    }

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
