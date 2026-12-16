//! How commands print their data on stdout: readable text for a person, JSON for a
//! program, or the format `--format` names.
//!
//! Without `--format`, a terminal gets readable text (indented JSON from `dfs api`) and a
//! pipe gets JSON on one line. NDJSON, CSV and the table print one line per row (see
//! [`rows`]), with a nested value written as JSON text in its cell. Colour appears only on
//! a terminal that allows it.
//!
//! It also holds what the API commands share about the results they print: the rows of a
//! response, and the summary line they write on stderr after them.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anstyle::Style;
use dataforseo_client::{Response, Task};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::cli::Format;
use crate::failure::Failure;
use crate::shape::Shape;
use crate::shell::Shell;

/// The column that holds a row that is not an object, such as a number a filter gave.
pub const VALUE_COLUMN: &str = "value";

/// The style of a table's header on a colour terminal.
const HEADER_STYLE: Style = Style::new().bold();

/// Prints a command's output: for a person (a terminal, and no `--format`), the text
/// `readable` writes; otherwise the value `data` gives, in its format. Only the one that is
/// printed is made.
pub fn print(
    shell: &mut Shell,
    readable: impl FnOnce() -> String,
    data: impl FnOnce() -> Value,
) -> Result<(), Failure> {
    if shell.readable() {
        shell.write_data(&readable())
    } else {
        self::data(shell, data())
    }
}

/// Prints a command's data in the format `--format` names, JSON when none is given. The
/// row formats print the [`rows`] of the data.
pub fn data(shell: &mut Shell, value: Value) -> Result<(), Failure> {
    Shape::default().print(shell, value)
}

/// Prints a JSON document: indented on a terminal, compact on one line when piped.
pub fn json(shell: &mut Shell, value: &Value) -> Result<(), Failure> {
    let mut text = if shell.stdout_is_terminal() {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|error| Failure::unexpected(format!("cannot write JSON: {error}")))?;
    text.push('\n');
    shell.write_data(&text)
}

/// The rows of a command's data: the items of each result that has an `items` list, and
/// each result without one. A result whose `items` is null has no rows. A value that is
/// not a list is one result.
pub fn rows(value: Value) -> Vec<Value> {
    let results = match value {
        Value::Array(results) => results,
        other => vec![other],
    };
    let mut rows = Vec::new();
    for result in results {
        match result {
            Value::Object(mut fields) => match fields.get_mut("items") {
                Some(Value::Array(items)) => rows.append(items),
                Some(Value::Null) => {}
                _ => rows.push(Value::Object(fields)),
            },
            other => rows.push(other),
        }
    }
    rows
}

/// How many of the [`rows`] one result gives.
fn rows_in(result: &Value) -> usize {
    match result.get("items") {
        Some(Value::Array(items)) => items.len(),
        Some(Value::Null) => 0,
        _ => 1,
    }
}

/// The `result` of every task of a response that did not fail, in one list.
pub fn results(response: Response) -> Vec<Value> {
    let mut results = Vec::new();
    for task in response.into_tasks().into_iter().filter(Task::is_success) {
        match task.into_result() {
            Value::Array(items) => results.extend(items),
            Value::Null => {}
            other => results.push(other),
        }
    }
    results
}

/// The [`rows`] the results of a response's successful tasks hold.
pub fn items_in(response: &Response) -> usize {
    response
        .successful_tasks()
        .filter_map(|task| task.result().as_array())
        .flatten()
        .map(rows_in)
        .sum()
}

/// `count` and `noun`, plural unless the count is one: `1 task`, `0 items`.
pub fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// A cost in USD with up to six decimals and no trailing zeros: `0.002`, `0`.
pub fn cost(usd: f64) -> String {
    let text = format!("{usd:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// The summary line of a call, such as `20000 Ok. · 1 task · 100 items · 0.002 USD · 1.24 s`:
/// the response's status, its tasks, and [`summary_tail`].
fn response_summary(response: &Response, elapsed: Duration) -> String {
    let tasks = counted(response.tasks().len(), "task");
    summary_line(
        response,
        &tasks,
        items_in(response),
        response.total_cost(),
        elapsed,
    )
}

/// A summary line with the status of `response`, then `sent` (what was sent, such as
/// `3 pages`), its failed tasks, the rows, the cost and the time taken.
pub fn summary_line(
    response: &Response,
    sent: &str,
    items: usize,
    usd: Option<f64>,
    elapsed: Duration,
) -> String {
    format!(
        "{} {} · {sent}{}",
        response.status_code(),
        response.status_message(),
        summary_tail(response.failed_tasks().count(), items, usd, elapsed)
    )
}

/// The end of the summary line of a call: the tasks that failed, the rows, the actual cost
/// and the time taken, such as `, 1 failed · 100 items · 0.002 USD · 1.24 s`.
pub fn summary_tail(failed: usize, items: usize, usd: Option<f64>, elapsed: Duration) -> String {
    let mut tail = String::new();
    if failed > 0 {
        let _ = write!(tail, ", {failed} failed");
    }
    let usd = usd.map_or_else(
        || "no cost reported".to_owned(),
        |usd| format!("{} USD", cost(usd)),
    );
    let _ = write!(
        tail,
        " · {} · {usd} · {:.2} s",
        counted(items, "item"),
        elapsed.as_secs_f64()
    );
    tail
}

/// Whether every task of `response` failed: there is nothing to print but the failure.
pub fn all_failed(response: &Response) -> bool {
    let failed = response.failed_tasks().count();
    failed > 0 && failed == response.tasks().len()
}

/// The failure `response` ends a call in, when it reports one: its first error, as a
/// partial failure unless every task failed (see [`Failure::of_tasks`]).
pub fn response_failure(response: &Response) -> Option<Failure> {
    let failed = response.failed_tasks().count();
    response
        .check()
        .err()
        .map(|first| Failure::from(&first).of_tasks(failed, response.tasks().len()))
}

/// Prints the answer to one call and concludes it: the whole response with `raw`, nothing
/// when every task failed, and otherwise what `print` makes of it. The summary line goes to
/// stderr whatever printing made of the answer: the call is over and paid for.
pub fn answer(
    shell: &mut Shell,
    shape: &Shape,
    response: Response,
    raw: bool,
    started: Instant,
    print: impl FnOnce(&mut Shell, Response) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let summary = response_summary(&response, started.elapsed());
    let failure = response_failure(&response);
    let printed = if raw {
        shape.print(shell, response.into_raw())
    } else if all_failed(&response) {
        Ok(())
    } else {
        print(shell, response)
    };
    shell.note(&summary);
    conclude(shell, failure, printed)
}

/// Prints the values `--jq` gave: one JSON document each, or for a row format the rows they
/// hold.
pub fn values(
    shell: &mut Shell,
    format: Option<RowFormat>,
    values: Vec<Value>,
) -> Result<(), Failure> {
    match format {
        None => values.iter().try_for_each(|value| json(shell, value)),
        Some(format) => {
            let rows = values.into_iter().flat_map(rows).collect();
            print_rows(shell, format, rows, None)
        }
    }
}

/// How a call ends once its output is printed: its failure when it has one, whatever
/// printing made of it (a print error then is only a warning); otherwise the print's
/// outcome.
pub fn conclude(
    shell: &Shell,
    failure: Option<Failure>,
    printed: Result<(), Failure>,
) -> Result<(), Failure> {
    match (failure, printed) {
        (Some(failure), Err(unprinted)) => {
            shell.warn(unprinted.message());
            Err(failure)
        }
        (Some(failure), Ok(())) => Err(failure),
        (None, printed) => printed,
    }
}

/// A format that prints rows, one line each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowFormat {
    /// One JSON object per line
    Ndjson,
    /// Comma-separated values under a header
    Csv,
    /// Aligned columns under a header
    Table,
}

impl RowFormat {
    /// The row format `--format` names; `None` for JSON, given or by default.
    pub fn of(format: Option<Format>) -> Option<Self> {
        match format? {
            Format::Json => None,
            Format::Ndjson => Some(Self::Ndjson),
            Format::Csv => Some(Self::Csv),
            Format::Table => Some(Self::Table),
        }
    }
}

/// Prints rows in `format`. `columns` fixes the columns of CSV and the table and their
/// order; without it, they are the keys of the rows in the order they first appear.
pub fn print_rows(
    shell: &mut Shell,
    format: RowFormat,
    rows: Vec<Value>,
    columns: Option<&[String]>,
) -> Result<(), Failure> {
    let columns = || columns.map_or_else(|| columns_of(&rows), <[String]>::to_vec);
    let text = match format {
        RowFormat::Ndjson => ndjson(&rows),
        RowFormat::Csv => csv(&columns(), &rows),
        RowFormat::Table => table(&columns(), &rows, shell.stdout_is_coloured()),
    };
    shell.write_data(&text)
}

/// Every key of the rows that are objects, in the order they first appear, and
/// [`VALUE_COLUMN`] last when a row is not an object.
fn columns_of(rows: &[Value]) -> Vec<String> {
    let mut columns = Vec::new();
    let mut seen = HashSet::new();
    let mut has_value = false;
    for row in rows {
        match row {
            Value::Object(fields) => {
                for key in fields.keys() {
                    if seen.insert(key.as_str()) {
                        columns.push(key.clone());
                    }
                }
            }
            _ => has_value = true,
        }
    }
    if has_value && !seen.contains(VALUE_COLUMN) {
        columns.push(VALUE_COLUMN.to_owned());
    }
    columns
}

/// A row's cell in `column`: the row's field, or the row itself in [`VALUE_COLUMN`] when
/// it is not an object.
fn cell<'a>(row: &'a Value, column: &str) -> Option<&'a Value> {
    match row {
        Value::Object(fields) => fields.get(column),
        other if column == VALUE_COLUMN => Some(other),
        _ => None,
    }
}

/// One JSON document per line.
fn ndjson(rows: &[Value]) -> String {
    let mut text = String::new();
    for row in rows {
        // Writing to a String cannot fail.
        let _ = writeln!(text, "{row}");
    }
    text
}

/// CSV with a header row. A field holding a comma, a quote or a line break is quoted;
/// nothing is written for null, and a nested value is written as JSON text.
fn csv(columns: &[String], rows: &[Value]) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let mut text = String::new();
    csv_line(&mut text, columns.iter().map(String::as_str));
    for row in rows {
        let fields = columns.iter().map(|column| match cell(row, column) {
            None | Some(Value::Null) => String::new(),
            Some(value) => text_of(value),
        });
        csv_line(&mut text, fields);
    }
    text
}

/// Appends one CSV line of these fields to `text`.
fn csv_line<S: AsRef<str>>(text: &mut String, fields: impl Iterator<Item = S>) {
    for (index, field) in fields.enumerate() {
        if index > 0 {
            text.push(',');
        }
        let field = field.as_ref();
        if field.contains([',', '"', '\n', '\r']) {
            text.push('"');
            text.push_str(&field.replace('"', "\"\""));
            text.push('"');
        } else {
            text.push_str(field);
        }
    }
    text.push('\n');
}

/// Aligned columns under a header, the header bold on a colour terminal. A cell is
/// written the way [`plain`] writes it, on one line.
fn table(columns: &[String], rows: &[Value], coloured: bool) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(columns.to_vec());
    for row in rows {
        let cells = columns
            .iter()
            .map(|column| one_line(plain(cell(row, column).unwrap_or(&Value::Null))))
            .collect();
        lines.push(cells);
    }
    let text = aligned(&lines);
    match text.split_once('\n') {
        Some((header, rest)) if coloured => {
            format!("{HEADER_STYLE}{header}{HEADER_STYLE:#}\n{rest}")
        }
        _ => text,
    }
}

/// Lines of cells lined up in columns two spaces apart, with no space after the last. A
/// cell's width is the terminal columns it takes, two for a wide character such as CJK.
pub fn aligned(lines: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = Vec::new();
    for cells in lines {
        for (index, cell) in cells.iter().enumerate() {
            let width = cell.width();
            match widths.get_mut(index) {
                Some(widest) => *widest = (*widest).max(width),
                None => widths.push(width),
            }
        }
    }
    let mut text = String::new();
    for cells in lines {
        let start = text.len();
        for (cell, width) in cells.iter().zip(&widths) {
            text.push_str(cell);
            let padding = width - cell.width() + 2;
            text.extend(std::iter::repeat_n(' ', padding));
        }
        text.truncate(start + text[start..].trim_end().len());
        text.push('\n');
    }
    text
}

/// A cell's text with its line breaks and tabs turned into spaces, so a row stays on one
/// line.
fn one_line(text: String) -> String {
    if text.contains(['\n', '\r', '\t']) {
        text.replace("\r\n", " ").replace(['\n', '\r', '\t'], " ")
    } else {
        text
    }
}

/// Prints one record: on a terminal without `--format`, one `name  value` line per field,
/// with the values lined up; otherwise the record as data, in its format. On a terminal a
/// nested object is spread over one line per field inside it, named by its dotted path,
/// such as `limits.day.total`.
pub fn record(shell: &mut Shell, record: Value) -> Result<(), Failure> {
    if !shell.readable() {
        return data(shell, record);
    }
    let mut lines = Vec::new();
    for (key, value) in record.as_object().into_iter().flatten() {
        flatten(key.clone(), value, &mut lines);
    }
    shell.write_data(&aligned(&lines))
}

/// The `path  value` lines of a value: one for a scalar or an array, and one per field,
/// at any depth, for an object that has fields.
fn flatten(path: String, value: &Value, lines: &mut Vec<Vec<String>>) {
    match value {
        Value::Object(fields) if !fields.is_empty() => {
            for (key, value) in fields {
                flatten(format!("{path}.{key}"), value, lines);
            }
        }
        other => lines.push(vec![path, plain(other)]),
    }
}

/// A value as a person reads it: text without quotes, a dash for nothing, JSON otherwise.
pub fn plain(value: &Value) -> String {
    match value {
        Value::Null => "-".to_owned(),
        other => text_of(other),
    }
}

/// A value as text: a string as it is, anything else as JSON.
pub fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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

    #[test]
    fn a_summary_ends_with_failures_items_cost_and_time() {
        let second = Duration::from_millis(1240);
        assert_eq!(
            summary_tail(0, 100, Some(0.002), second),
            " · 100 items · 0.002 USD · 1.24 s"
        );
        assert_eq!(
            summary_tail(1, 1, None, second),
            ", 1 failed · 1 item · no cost reported · 1.24 s"
        );
    }

    fn columns(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn rows_are_the_items_of_each_result_or_the_result() {
        let value = json!([
            {"keyword": "a", "items": [{"n": 1}, {"n": 2}]},
            {"keyword": "b", "items": null},
            {"keyword": "c"},
        ]);
        let counted: usize = value.as_array().unwrap().iter().map(rows_in).sum();

        assert_eq!(
            rows(value),
            vec![json!({"n": 1}), json!({"n": 2}), json!({"keyword": "c"})]
        );
        assert_eq!(counted, 3);
        assert_eq!(rows(json!({"login": "me"})), vec![json!({"login": "me"})]);
    }

    #[test]
    fn csv_quotes_what_needs_quoting_and_writes_nested_values_as_json() {
        let columns = columns(&["text", "nested", "none", "missing"]);
        let rows = [json!({"text": "a, \"b\"\nc", "nested": {"x": [1, 2]}, "none": null})];

        assert_eq!(
            csv(&columns, &rows),
            "text,nested,none,missing\n\"a, \"\"b\"\"\nc\",\"{\"\"x\"\":[1,2]}\",,\n"
        );
    }

    #[test]
    fn columns_are_every_key_in_first_seen_order_and_value_for_other_rows() {
        let rows = [json!({"b": 1, "a": 2}), json!({"c": 3, "a": 4}), json!(5)];
        assert_eq!(columns_of(&rows), ["b", "a", "c", "value"]);
        assert!(columns_of(&[]).is_empty());
    }

    #[test]
    fn a_table_lines_up_its_columns_and_keeps_each_row_on_one_line() {
        let columns = columns(&["rank", "url"]);
        let rows = [
            json!({"rank": 1, "url": "https://a.example/"}),
            json!({"rank": 10, "url": "x\ny"}),
            json!({"url": null}),
        ];

        assert_eq!(
            table(&columns, &rows, false),
            "rank  url\n1     https://a.example/\n10    x y\n-     -\n"
        );
        assert_eq!(table(&columns, &[], true), "\u{1b}[1mrank  url\u{1b}[0m\n");
    }

    #[test]
    fn a_wide_character_takes_two_columns() {
        let lines = [columns(&["東京", "x"]), columns(&["ab", "y"])];
        assert_eq!(aligned(&lines), "東京  x\nab    y\n");
    }

    #[test]
    fn aligned_lines_end_without_spaces() {
        let lines = [columns(&["key", "value", ""]), columns(&["k", "v", "note"])];
        assert_eq!(aligned(&lines), "key  value\nk    v      note\n");
    }
}
