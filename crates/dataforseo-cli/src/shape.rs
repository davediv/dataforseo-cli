//! Cutting output down before it is printed: `--fields` keeps chosen columns of each row,
//! and `--jq` runs a jq filter over the output inside the binary, so no `jq` needs to be
//! installed. Fields are applied first and the filter second, and the format of
//! `--format` last.
//!
//! The filter is jaq, a jq interpreter written in Rust. Its values are converted to JSON
//! the way jq prints them: NaN becomes `null`, an infinity the largest finite number, and
//! a float with no fractional part an integer.

use clap::Args;
use jaq_core::load::{self, Arena, File, Loader};
use jaq_core::{Compiler, Ctx, Vars, compile, data};
use jaq_json::{Num, Val};
use serde::Deserialize;
use serde_json::{Map, Number, Value};

use crate::failure::Failure;
use crate::output::{self, RowFormat};
use crate::shell::Shell;

/// The flags that cut a command's output down.
#[derive(Debug, Clone, Default, Args)]
pub struct ShapeArgs {
    /// Keep only these fields of each row, as comma-separated dotted paths such as
    /// title,url,rank_changes.previous_rank_absolute. The rows are the items of each
    /// result, or the results themselves when they have no items. A missing field is null
    #[arg(long, value_name = "PATHS", value_delimiter = ',')]
    pub fields: Vec<String>,

    /// Run this jq filter over the output, after --fields. No jq needs to be installed
    #[arg(long, value_name = "FILTER")]
    pub jq: Option<String>,
}

/// The flags, checked: the fields to keep and the compiled filter. The default keeps
/// everything.
#[derive(Default)]
pub struct Shape {
    fields: Vec<String>,
    jq: Option<Jq>,
}

impl Shape {
    /// Checks the flags. An invalid filter is a usage error, raised before anything is sent.
    pub fn new(args: &ShapeArgs) -> Result<Self, Failure> {
        let fields = args
            .fields
            .iter()
            .map(|field| field.trim())
            .filter(|field| !field.is_empty())
            .map(str::to_owned)
            .collect();
        let jq = args.jq.as_deref().map(Jq::compile).transpose()?;
        Ok(Self { fields, jq })
    }

    /// The values to print for `value`: the value itself, its selected fields, or the
    /// outputs of the filter, which may be none or several.
    pub fn apply(&self, value: Value) -> Result<Vec<Value>, Failure> {
        let value = if self.fields.is_empty() {
            value
        } else {
            Value::Array(select(value, &self.fields))
        };
        self.filter(value)
    }

    /// The outputs of the `--jq` filter for `value`, or the value itself without one.
    pub fn filter(&self, value: Value) -> Result<Vec<Value>, Failure> {
        match &self.jq {
            Some(jq) => jq.run(value),
            None => Ok(vec![value]),
        }
    }

    /// The values to print for one row of a bulk run: the row itself or its selected
    /// fields, then the outputs of the filter. Unlike [`Shape::apply`], the row is never
    /// split into the items it may hold.
    pub fn apply_row(&self, row: Value) -> Result<Vec<Value>, Failure> {
        let row = if self.fields.is_empty() {
            row
        } else {
            select_row(&row, &self.fields)
        };
        match &self.jq {
            Some(jq) => jq.run(row),
            None => Ok(vec![row]),
        }
    }

    /// Whether `--jq` gave a filter.
    pub fn has_jq(&self) -> bool {
        self.jq.is_some()
    }

    /// The fields `--fields` keeps of one row, each under its dotted path, in the order
    /// given; the row itself when it keeps all.
    pub fn keep(&self, row: Value) -> Value {
        if self.fields.is_empty() {
            row
        } else {
            select_row(&row, &self.fields)
        }
    }

    /// The columns of the rows [`Shape::apply_row`] gives, when they are fixed: the fields
    /// `--fields` keeps, in the order given, unless a filter reshapes them.
    pub fn columns(&self) -> Option<&[String]> {
        (self.jq.is_none() && !self.fields.is_empty()).then_some(self.fields.as_slice())
    }

    /// Prints `value` cut down, in the format `--format` names.
    ///
    /// JSON prints what [`Shape::apply`] gives, one value after another. The row formats
    /// print rows: the selected fields, in the order given, or else the [`output::rows`]
    /// of what the filter gives, or of the value itself.
    pub fn print(&self, shell: &mut Shell, value: Value) -> Result<(), Failure> {
        let Some(format) = RowFormat::of(shell.options().format) else {
            for value in self.apply(value)? {
                output::json(shell, &value)?;
            }
            return Ok(());
        };
        if self.jq.is_none() && !self.fields.is_empty() {
            let rows = select(value, &self.fields);
            return output::print_rows(shell, format, rows, Some(&self.fields));
        }
        let rows = self
            .apply(value)?
            .into_iter()
            .flat_map(output::rows)
            .collect();
        output::print_rows(shell, format, rows, None)
    }
}

/// The rows of `value` with only `fields` kept, each under its dotted path, in the order
/// given.
fn select(value: Value, fields: &[String]) -> Vec<Value> {
    output::rows(value)
        .iter()
        .map(|row| select_row(row, fields))
        .collect()
}

/// One row with only `fields` kept, each under its dotted path, in the order given.
fn select_row(row: &Value, fields: &[String]) -> Value {
    let kept: Map<String, Value> = fields
        .iter()
        .map(|field| {
            (
                field.clone(),
                lookup(row, field).cloned().unwrap_or_default(),
            )
        })
        .collect();
    Value::Object(kept)
}

/// The value at a dotted path: object keys, and array indices as numbers.
fn lookup<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(value, |value, segment| match value {
            Value::Object(fields) => fields.get(segment),
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?),
            _ => None,
        })
}

/// jq's `@csv` and `@tsv`, which jaq's libraries leave out, written to jq's rules: a
/// string is quoted (csv) or escaped (tsv), null is an empty field, numbers and booleans
/// are written as they are, and anything else, or an input that is not an array, is an
/// error.
const FORMATS: &str = r#"
def @csv: if type == "array" then map(
    if type == "string" then "\"" + (split("\"") | join("\"\"")) + "\""
    elif type == "null" then ""
    elif type == "number" or type == "boolean" then tojson
    else error("\(type) (\(tojson)) is not valid in a csv row") end
  ) | join(",")
  else error("\(type) (\(tojson)) cannot be csv-formatted, only array") end;
def @tsv: if type == "array" then map(
    if type == "string" then split("\\") | join("\\\\") | split("\t") | join("\\t")
      | split("\n") | join("\\n") | split("\r") | join("\\r")
    elif type == "null" then ""
    elif type == "number" or type == "boolean" then tojson
    else error("\(type) (\(tojson)) is not valid in a tsv row") end
  ) | join("\t")
  else error("\(type) (\(tojson)) cannot be tsv-formatted, only array") end;
"#;

/// A compiled jq filter.
struct Jq {
    filter: jaq_core::Filter<data::JustLut<Val>>,
}

impl Jq {
    /// Parses and compiles `code` with jq's standard library.
    fn compile(code: &str) -> Result<Self, Failure> {
        let formats = load::parse(FORMATS, |parser| parser.defs())
            .expect("the @csv and @tsv definitions parse");
        let defs = jaq_core::defs()
            .chain(jaq_std::defs())
            .chain(jaq_json::defs())
            .chain(formats);
        let funs = jaq_core::funs()
            .chain(jaq_std::funs())
            .chain(jaq_json::funs());
        let arena = Arena::default();
        let modules = Loader::new(defs)
            .load(&arena, File { code, path: () })
            .map_err(|errors| invalid(code, load_messages(code, errors)))?;
        let filter = Compiler::default()
            .with_funs(funs)
            .compile(modules)
            .map_err(|errors| invalid(code, compile_messages(errors)))?;
        Ok(Self { filter })
    }

    /// Runs the filter on `input` and collects its outputs.
    fn run(&self, input: Value) -> Result<Vec<Value>, Failure> {
        let input = Val::deserialize(input).map_err(|error| {
            Failure::unexpected(format!("cannot hand the output to the jq filter: {error}"))
        })?;
        let ctx = Ctx::<data::JustLut<Val>>::new(&self.filter.lut, Vars::new([]));
        self.filter
            .id
            .run((ctx, input))
            .map(|output| match output {
                Ok(value) => Ok(json_of(&value)),
                // `halt` and `halt_error` would end the process from inside the library.
                Err(exception) => Err(match exception.get_err() {
                    Ok(error) => Failure::usage(format!("the jq filter failed: {error}")),
                    Err(_) => Failure::usage("the jq filter called halt, which --jq does not run"),
                }),
            })
            .collect()
    }
}

/// The failure for a filter that does not parse or compile.
fn invalid(code: &str, messages: Vec<String>) -> Failure {
    Failure::usage(format!(
        "the jq filter {code:?} is not valid: {}",
        messages.join("; ")
    ))
}

/// What a parse error says, one message per error.
fn load_messages(code: &str, errors: load::Errors<&str, ()>) -> Vec<String> {
    let mut messages = Vec::new();
    for (_file, error) in errors {
        match error {
            load::Error::Io(errors) => messages.extend(
                errors
                    .into_iter()
                    .map(|(path, message)| format!("{path}: {message}")),
            ),
            load::Error::Lex(errors) => messages.extend(
                errors
                    .into_iter()
                    .map(|(expected, rest)| expectation(code, expected.as_str(), rest)),
            ),
            load::Error::Parse(errors) => messages.extend(
                errors
                    .into_iter()
                    .map(|(expected, found)| expectation(code, expected.as_str(), found)),
            ),
        }
    }
    messages
}

/// "expected X" and where: at the end of the filter, or at the character `at` starts on.
fn expectation(code: &str, expected: &str, at: &str) -> String {
    let offset = (at.as_ptr() as usize).checked_sub(code.as_ptr() as usize);
    match offset.and_then(|offset| code.get(..offset)) {
        Some(before) if before.len() == code.len() => {
            format!("expected {expected} at the end of the filter")
        }
        Some(before) => format!(
            "expected {expected} at character {}",
            before.chars().count() + 1
        ),
        None => format!("expected {expected}"),
    }
}

/// What a compile error says: the names the filter uses that nothing defines.
fn compile_messages(errors: compile::Errors<&str, ()>) -> Vec<String> {
    errors
        .into_iter()
        .flat_map(|(_file, errors)| errors)
        .map(|(name, undefined)| match undefined {
            compile::Undefined::Filter(arity) => format!("undefined filter {name}/{arity}"),
            compile::Undefined::Var => format!("undefined variable ${name}"),
            compile::Undefined::Label => format!("undefined label {name}"),
            compile::Undefined::Mod => format!("undefined module {name}"),
            _ => format!("undefined name {name}"),
        })
        .collect()
}

/// A jaq value as JSON, the way jq prints it.
fn json_of(value: &Val) -> Value {
    match value {
        Val::Null => Value::Null,
        Val::Bool(boolean) => Value::Bool(*boolean),
        Val::Num(number) => number_of(number),
        Val::TStr(bytes) | Val::BStr(bytes) => String::from_utf8_lossy(bytes).into_owned().into(),
        Val::Arr(items) => items.iter().map(json_of).collect(),
        Val::Obj(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key_of(key), json_of(value)))
                .collect(),
        ),
    }
}

/// An object key as text. jaq allows keys that are not strings; JSON does not.
fn key_of(key: &Val) -> String {
    match key {
        Val::TStr(bytes) | Val::BStr(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => other.to_string(),
    }
}

/// A jaq number as JSON, the way jq prints it.
fn number_of(number: &Num) -> Value {
    match number {
        Num::Int(int) => Value::from(*int),
        Num::Float(float) => float_of(*float),
        other => {
            let text = other.to_string();
            match text.parse::<Number>() {
                Ok(number) => Value::Number(number),
                Err(_) => text.parse::<f64>().map_or(Value::Null, float_of),
            }
        }
    }
}

/// The largest integer a float holds exactly: 2^53.
const EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

/// A float as JSON: null for NaN, the largest finite float for an infinity, and an
/// integer when it has no fractional part and is held exactly.
fn float_of(float: f64) -> Value {
    if float.is_nan() {
        return Value::Null;
    }
    let float = float.clamp(f64::MIN, f64::MAX);
    if float.fract() == 0.0 && float.abs() <= EXACT_INTEGER {
        // Exact: the value is an integer of at most 53 bits.
        return Value::from(float as i64);
    }
    Number::from_f64(float).map_or(Value::Null, Value::Number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shape(fields: &[&str], jq: Option<&str>) -> Shape {
        Shape::new(&ShapeArgs {
            fields: fields.iter().map(|field| (*field).to_owned()).collect(),
            jq: jq.map(str::to_owned),
        })
        .unwrap()
    }

    #[test]
    fn fields_keep_the_given_paths_of_each_item() {
        let result = json!([
            {"keyword": "a", "items": [
                {"title": "T1", "url": "u1", "rank": 1, "extra": true, "nested": {"x": 5}},
                {"title": "T2", "url": "u2", "rank": 2, "list": [10, 20]},
            ]},
            {"keyword": "b", "items": null},
            {"keyword": "c", "items": [{"title": "T3"}]},
        ]);

        let rows = shape(&["title", "nested.x", "list.1", "missing"], None)
            .apply(result)
            .unwrap();

        assert_eq!(
            rows,
            vec![json!([
                {"title": "T1", "nested.x": 5, "list.1": null, "missing": null},
                {"title": "T2", "nested.x": null, "list.1": 20, "missing": null},
                {"title": "T3", "nested.x": null, "list.1": null, "missing": null},
            ])]
        );
    }

    #[test]
    fn fields_take_results_without_items_as_rows() {
        let rows = shape(&["login", "money.balance"], None)
            .apply(json!([{"login": "me", "money": {"balance": 3.5}}]))
            .unwrap();
        assert_eq!(rows, vec![json!([{"login": "me", "money.balance": 3.5}])]);

        let rows = shape(&["method"], None)
            .apply(json!({"method": "POST", "url": "x"}))
            .unwrap();
        assert_eq!(rows, vec![json!([{"method": "POST"}])]);
    }

    #[test]
    fn the_filter_runs_after_the_fields() {
        let result = json!([{"items": [{"url": "u1", "rank": 1}, {"url": "u2", "rank": 2}]}]);

        let outputs = shape(&["url"], Some("map(.url), map(.rank)"))
            .apply(result)
            .unwrap();

        assert_eq!(outputs, vec![json!(["u1", "u2"]), json!([null, null])]);
    }

    #[test]
    fn an_invalid_filter_is_a_usage_error_with_the_parsers_message() {
        for (code, message) in [
            (".[", "expected closing bracket"),
            ("map(", "expected closing parenthesis"),
            ("nosuchfilter", "undefined filter nosuchfilter/0"),
            ("$nope", "undefined variable"),
        ] {
            let Err(failure) = Shape::new(&ShapeArgs {
                fields: Vec::new(),
                jq: Some(code.to_owned()),
            }) else {
                panic!("{code} compiles");
            };
            assert_eq!(failure.exit_code(), 2, "{code}");
            assert!(failure.message().contains(message), "{code}: {failure}");
        }
    }

    #[test]
    fn a_runtime_error_and_halt_are_failures_not_exits() {
        for code in [".a.b", "error(\"boom\")", "halt", "halt_error"] {
            let failure = shape(&[], Some(code)).apply(json!([1])).unwrap_err();
            assert_eq!(failure.exit_code(), 2, "{code}");
        }
    }

    #[test]
    fn numbers_print_the_way_jq_prints_them() {
        assert_eq!(float_of(f64::NAN), Value::Null);
        assert_eq!(float_of(f64::INFINITY), json!(f64::MAX));
        assert_eq!(float_of(5.0), json!(5));
        assert_eq!(float_of(-2.0), json!(-2));
        assert_eq!(float_of(2.5), json!(2.5));
        assert_eq!(float_of(1e300), json!(1e300));
    }
}
