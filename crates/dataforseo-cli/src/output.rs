//! How commands print their data on stdout: JSON for a program, readable text for a
//! person, or the format `--format` names.
//!
//! JSON is the default: indented on a terminal, compact on one line when piped. NDJSON,
//! CSV and the table print one line per row (see [`rows`]), with a nested value written as
//! JSON text in its cell. Colour appears only on a terminal that allows it.

use anstyle::Style;
use serde_json::{Map, Value};

use crate::cli::Format;
use crate::failure::Failure;
use crate::shell::Shell;

/// The column that holds a row that is not an object, such as a number a filter gave.
const VALUE_COLUMN: &str = "value";

/// The style of a table's header on a colour terminal.
const HEADER_STYLE: Style = Style::new().bold();

/// Prints a JSON document: indented on a terminal, compact on one line when piped.
pub fn json(shell: &mut Shell, value: &Value) -> Result<(), Failure> {
    let text = if shell.stdout_is_terminal() {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|error| Failure::unexpected(format!("cannot write JSON: {error}")))?;
    shell.write_data(&format!("{text}\n"))
}

/// Prints a command's data in the format `--format` names, JSON when none is given. The
/// row formats print the [`rows`] of the data.
pub fn data(shell: &mut Shell, value: Value) -> Result<(), Failure> {
    match shell.format() {
        None | Some(Format::Json) => json(shell, &value),
        Some(format) => print_rows(shell, format, rows(value), None),
    }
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
            Value::Object(mut fields) if fields.contains_key("items") => {
                match fields.remove("items") {
                    Some(Value::Array(items)) => rows.extend(items),
                    Some(Value::Null) | None => {}
                    Some(other) => {
                        fields.insert("items".to_owned(), other);
                        rows.push(Value::Object(fields));
                    }
                }
            }
            other => rows.push(other),
        }
    }
    rows
}

/// Prints rows in `format`. `columns` fixes the columns of CSV and the table and their
/// order; without it, they are the keys of the rows in the order they first appear.
pub fn print_rows(
    shell: &mut Shell,
    format: Format,
    rows: Vec<Value>,
    columns: Option<&[String]>,
) -> Result<(), Failure> {
    let text = match format {
        Format::Json => return json(shell, &Value::Array(rows)),
        Format::Ndjson => rows.iter().map(|row| format!("{row}\n")).collect(),
        Format::Csv | Format::Table => {
            let columns = columns.map_or_else(|| columns_of(&rows), <[String]>::to_vec);
            let cells = cells(&rows, &columns);
            if format == Format::Csv {
                csv(&columns, &cells)
            } else {
                table(&columns, &cells, shell.stdout_is_coloured())
            }
        }
    };
    shell.write_data(&text)
}

/// Every key of the rows that are objects, in the order they first appear, and
/// [`VALUE_COLUMN`] last when a row is not an object.
fn columns_of(rows: &[Value]) -> Vec<String> {
    let mut columns: Vec<String> = Vec::new();
    let mut has_value = false;
    for row in rows {
        match row {
            Value::Object(fields) => {
                for key in fields.keys() {
                    if !columns.contains(key) {
                        columns.push(key.clone());
                    }
                }
            }
            _ => has_value = true,
        }
    }
    if has_value && !columns.iter().any(|column| column == VALUE_COLUMN) {
        columns.push(VALUE_COLUMN.to_owned());
    }
    columns
}

/// The cells of each row, one per column: the row's field, or the row itself in
/// [`VALUE_COLUMN`] when it is not an object.
fn cells<'a>(rows: &'a [Value], columns: &[String]) -> Vec<Vec<Option<&'a Value>>> {
    rows.iter()
        .map(|row| {
            columns
                .iter()
                .map(|column| match row {
                    Value::Object(fields) => fields.get(column),
                    other if column == VALUE_COLUMN => Some(other),
                    _ => None,
                })
                .collect()
        })
        .collect()
}

/// CSV with a header row. A field holding a comma, a quote or a line break is quoted;
/// nothing is written for null, and a nested value is written as JSON text.
fn csv(columns: &[String], rows: &[Vec<Option<&Value>>]) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let mut text = csv_line(columns.iter().map(String::as_str));
    for row in rows {
        let fields: Vec<String> = row
            .iter()
            .map(|value| match value {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(text)) => text.clone(),
                Some(other) => other.to_string(),
            })
            .collect();
        text.push_str(&csv_line(fields.iter().map(String::as_str)));
    }
    text
}

fn csv_line<'a>(fields: impl Iterator<Item = &'a str>) -> String {
    let fields: Vec<String> = fields
        .map(|field| {
            if field.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", field.replace('"', "\"\""))
            } else {
                field.to_owned()
            }
        })
        .collect();
    format!("{}\n", fields.join(","))
}

/// Aligned columns under a header, two spaces apart, the header bold on a colour
/// terminal. A cell is written the way [`plain`] writes it, on one line.
fn table(columns: &[String], rows: &[Vec<Option<&Value>>], coloured: bool) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| one_line(&plain(value.unwrap_or(&Value::Null))))
                .collect()
        })
        .collect();
    let mut widths: Vec<usize> = columns
        .iter()
        .map(|column| column.chars().count())
        .collect();
    for row in &cells {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }

    let header = table_line(columns, &widths);
    let mut text = if coloured {
        format!("{HEADER_STYLE}{header}{HEADER_STYLE:#}\n")
    } else {
        format!("{header}\n")
    };
    for row in &cells {
        text.push_str(&table_line(row, &widths));
        text.push('\n');
    }
    text
}

/// One line of a table: every cell but the last padded to its column's width.
fn table_line(cells: &[String], widths: &[usize]) -> String {
    let last = cells.len().saturating_sub(1);
    let mut line = String::new();
    for (index, (cell, width)) in cells.iter().zip(widths).enumerate() {
        line.push_str(cell);
        if index < last {
            line.push_str(&" ".repeat(width - cell.chars().count() + 2));
        }
    }
    line
}

/// A cell's text with its line breaks and tabs turned into spaces, so a row stays on one
/// line.
fn one_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\n', '\r', '\t'], " ")
}

/// Prints one record: on a terminal without `--format`, one `name  value` line per field,
/// with the values lined up; otherwise the record as data, in its format. On a terminal a
/// nested object is spread over one line per field inside it, named by its dotted path,
/// such as `limits.day.total`.
pub fn record(shell: &mut Shell, record: Map<String, Value>) -> Result<(), Failure> {
    if !shell.readable() {
        return data(shell, Value::Object(record));
    }
    let mut lines = Vec::new();
    for (key, value) in &record {
        flatten(key.clone(), value, &mut lines);
    }
    let width = lines
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0);
    let mut text = String::new();
    for (key, value) in &lines {
        text.push_str(&format!("{key:width$}  {value}\n"));
    }
    shell.write_data(&text)
}

/// The `path  value` lines of a value: one for a scalar or an array, and one per field,
/// at any depth, for an object that has fields.
fn flatten(path: String, value: &Value, lines: &mut Vec<(String, String)>) {
    match value {
        Value::Object(fields) if !fields.is_empty() => {
            for (key, value) in fields {
                flatten(format!("{path}.{key}"), value, lines);
            }
        }
        other => lines.push((path, plain(other))),
    }
}

/// A value as a person reads it: text without quotes, a dash for nothing, JSON otherwise.
pub fn plain(value: &Value) -> String {
    match value {
        Value::Null => "-".to_owned(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        assert_eq!(
            rows(value),
            vec![json!({"n": 1}), json!({"n": 2}), json!({"keyword": "c"})]
        );
        assert_eq!(rows(json!({"login": "me"})), vec![json!({"login": "me"})]);
    }

    #[test]
    fn csv_quotes_what_needs_quoting_and_writes_nested_values_as_json() {
        let columns = columns(&["text", "nested", "none", "missing"]);
        let rows = [json!({"text": "a, \"b\"\nc", "nested": {"x": [1, 2]}, "none": null})];

        assert_eq!(
            csv(&columns, &cells(&rows, &columns)),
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
            table(&columns, &cells(&rows, &columns), false),
            "rank  url\n1     https://a.example/\n10    x y\n-     -\n"
        );
        assert_eq!(table(&columns, &[], true), "\u{1b}[1mrank  url\u{1b}[0m\n");
    }
}
