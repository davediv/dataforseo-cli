//! Turning a generic call's arguments into one API request: its method, its path and its
//! body.
//!
//! Parameters are given as `name=value`. A parameter the catalogue knows takes its value
//! in the catalogue's type, and goes where the catalogue puts it: into the task object of
//! the body, into a `{name}` segment of the path, or into the query string. A POST body is
//! a list holding one task object. A whole body can be given instead, and is sent as it is.

use dataforseo_client::catalogue::{Endpoint, ParameterLocation, ParameterType};
use dataforseo_client::{Method, normalise_path};
use serde_json::{Map, Number, Value};

use crate::failure::Failure;

/// One request, ready to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The HTTP method.
    pub method: Method,
    /// The path without `/v3/`, with its parameters filled in and its query string, if any.
    pub path: String,
    /// The JSON body of a POST request.
    pub body: Option<Value>,
}

/// One `name=value` argument, split.
struct Argument<'a> {
    name: &'a str,
    value: &'a str,
}

/// Builds the request for `endpoint`, called by `path` as the user wrote it (a concrete
/// path, or the catalogue's path with `{name}` segments for parameters to fill in).
///
/// `body`, when given, is sent unchanged and no parameter may be given beside it.
pub fn build(
    endpoint: &Endpoint,
    path: &str,
    parameters: &[String],
    body: Option<Value>,
) -> Result<Request, Failure> {
    let arguments = split(parameters)?;
    if body.is_some() && !arguments.is_empty() {
        return Err(Failure::usage(
            "give the request body with --data or as name=value parameters, not both",
        ));
    }

    let mut path = bare(path);
    let mut query = Vec::new();
    let mut task = Map::new();
    for argument in &arguments {
        let Some(parameter) = endpoint.parameter(argument.name) else {
            task.insert(argument.name.to_owned(), inferred(argument.value));
            continue;
        };
        let value = coerced(
            argument.name,
            parameter.value_type,
            parameter.items,
            argument.value,
        )?;
        match parameter.location {
            ParameterLocation::Body => {
                task.insert(argument.name.to_owned(), value);
            }
            ParameterLocation::Path => fill(&mut path, argument.name, &text_of(&value))?,
            ParameterLocation::Query => query.push(format!(
                "{}={}",
                encoded(argument.name),
                encoded(&text_of(&value))
            )),
        }
    }
    if let Some(name) = placeholder_in(&path) {
        return Err(
            Failure::usage(format!("the path needs a value for {{{name}}}")).with_hint(format!(
                "Give it as {name}=<value>, or write it in the path."
            )),
        );
    }
    if !query.is_empty() {
        path = format!("{path}?{}", query.join("&"));
    }

    let body = match endpoint.method() {
        Method::Post => Some(body.unwrap_or_else(|| Value::Array(vec![Value::Object(task)]))),
        Method::Get if body.is_some() || !task.is_empty() => {
            return Err(Failure::usage(format!(
                "{} is a GET endpoint and takes no request body",
                endpoint.path()
            ))
            .with_hint(format!(
                "See its parameters with `dfs describe {}`.",
                endpoint.path()
            )));
        }
        Method::Get => None,
    };
    Ok(Request {
        method: endpoint.method(),
        path,
        body,
    })
}

/// Splits each `name=value` argument at its first `=`. A name may be given once.
fn split(parameters: &[String]) -> Result<Vec<Argument<'_>>, Failure> {
    let mut arguments: Vec<Argument<'_>> = Vec::with_capacity(parameters.len());
    for parameter in parameters {
        let Some((name, value)) = parameter.split_once('=') else {
            return Err(
                Failure::usage(format!("{parameter:?} is not a name=value parameter"))
                    .with_hint("Give each parameter as name=value, such as keyword=\"rust cli\"."),
            );
        };
        let name = name.trim();
        if name.is_empty() {
            return Err(Failure::usage(format!(
                "{parameter:?} has no parameter name before its ="
            )));
        }
        if arguments.iter().any(|argument| argument.name == name) {
            return Err(Failure::usage(format!("{name} is given more than once")));
        }
        arguments.push(Argument { name, value });
    }
    Ok(arguments)
}

/// A value converted to the type the catalogue gives its parameter.
///
/// An array takes a JSON array, or values separated by commas, each converted to the
/// array's element type. An object takes a JSON object.
pub fn coerced(
    name: &str,
    value_type: ParameterType,
    items: Option<ParameterType>,
    value: &str,
) -> Result<Value, Failure> {
    let mismatch = || {
        Failure::usage(format!(
            "{name} takes {}, not {value:?}",
            described(value_type)
        ))
    };
    let trimmed = value.trim();
    match value_type {
        ParameterType::String => Ok(value.into()),
        ParameterType::Integer => trimmed
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| mismatch()),
        ParameterType::Number => trimmed
            .parse::<Number>()
            .map(Value::Number)
            .map_err(|_| mismatch()),
        ParameterType::Boolean => match trimmed.to_ascii_lowercase().as_str() {
            "true" => Ok(true.into()),
            "false" => Ok(false.into()),
            _ => Err(mismatch()),
        },
        ParameterType::Array if trimmed.starts_with('[') => match serde_json::from_str(trimmed) {
            Ok(array @ Value::Array(_)) => Ok(array),
            _ => Err(mismatch()),
        },
        ParameterType::Array if trimmed.is_empty() => Ok(Value::Array(Vec::new())),
        ParameterType::Array => {
            let element = items.unwrap_or(ParameterType::String);
            let elements = trimmed
                .split(',')
                .map(|item| coerced(name, element, None, item.trim()))
                .collect::<Result<_, _>>()?;
            Ok(Value::Array(elements))
        }
        ParameterType::Object => match serde_json::from_str(trimmed) {
            Ok(object @ Value::Object(_)) => Ok(object),
            _ => Err(mismatch()),
        },
    }
}

/// A value for a parameter the catalogue does not know: JSON when it reads as JSON, such
/// as `2840`, `true` or `["a","b"]`, and text otherwise.
pub fn inferred(value: &str) -> Value {
    serde_json::from_str(value.trim()).unwrap_or_else(|_| value.into())
}

/// A type with its article, as an error names it.
fn described(value_type: ParameterType) -> &'static str {
    match value_type {
        ParameterType::String => "a string",
        ParameterType::Integer => "an integer",
        ParameterType::Number => "a number",
        ParameterType::Boolean => "a boolean (true or false)",
        ParameterType::Array => "an array (a JSON array, or values separated by commas)",
        ParameterType::Object => "an object (a JSON object)",
    }
}

/// The path as the catalogue writes it: no `/` at either end and no `v3/` prefix.
fn bare(path: &str) -> String {
    let normalised = normalise_path(path);
    normalised
        .strip_prefix("/v3/")
        .unwrap_or(&normalised)
        .to_owned()
}

/// Fills the `{name}` segment of `path` with `value`.
fn fill(path: &mut String, name: &str, value: &str) -> Result<(), Failure> {
    let segment = format!("{{{name}}}");
    if !path.contains(&segment) {
        return Err(Failure::usage(format!(
            "{name} goes in the path, which has it already"
        ))
        .with_hint(format!(
            "Either write the path with {segment} and give {name}=<value>, or write the value \
             in the path."
        )));
    }
    *path = path.replace(&segment, &encoded(value));
    Ok(())
}

/// The name in the first `{name}` segment left in `path`.
fn placeholder_in(path: &str) -> Option<&str> {
    path.split('/')
        .find_map(|segment| segment.strip_prefix('{')?.strip_suffix('}'))
}

/// A value as it goes into a URL: text as it is, anything else as JSON.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Percent-encodes everything but the characters a URL never needs encoded.
fn encoded(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn values_take_the_type_of_their_parameter() {
        let coerce = |value_type, items, value| coerced("p", value_type, items, value);

        assert_eq!(
            coerce(ParameterType::String, None, "2840").unwrap(),
            json!("2840")
        );
        assert_eq!(
            coerce(ParameterType::Integer, None, " 2840 ").unwrap(),
            json!(2840)
        );
        assert_eq!(
            coerce(ParameterType::Number, None, "2.5").unwrap(),
            json!(2.5)
        );
        assert_eq!(coerce(ParameterType::Number, None, "3").unwrap(), json!(3));
        assert_eq!(
            coerce(ParameterType::Boolean, None, "TRUE").unwrap(),
            json!(true)
        );
        assert_eq!(
            coerce(ParameterType::Array, Some(ParameterType::String), "a, b").unwrap(),
            json!(["a", "b"])
        );
        assert_eq!(
            coerce(ParameterType::Array, Some(ParameterType::Integer), "1,2").unwrap(),
            json!([1, 2])
        );
        assert_eq!(
            coerce(ParameterType::Array, None, r#"[["a",">",1]]"#).unwrap(),
            json!([["a", ">", 1]])
        );
        assert_eq!(coerce(ParameterType::Array, None, "").unwrap(), json!([]));
        assert_eq!(
            coerce(ParameterType::Object, None, r#"{"a":1}"#).unwrap(),
            json!({"a": 1})
        );
    }

    #[test]
    fn a_value_of_the_wrong_type_names_the_parameter_and_its_type() {
        for (value_type, value) in [
            (ParameterType::Integer, "abc"),
            (ParameterType::Integer, "2.5"),
            (ParameterType::Number, "NaN"),
            (ParameterType::Boolean, "yes"),
            (ParameterType::Object, "[1]"),
            (ParameterType::Array, "[1"),
        ] {
            let failure = coerced("location_code", value_type, None, value).unwrap_err();
            assert_eq!(failure.exit_code(), 2);
            assert!(failure.message().contains("location_code"), "{failure}");
            assert!(
                failure.message().contains(described(value_type)),
                "{failure}"
            );
        }
    }

    #[test]
    fn an_unknown_parameter_is_json_when_it_reads_as_json() {
        assert_eq!(inferred("2840"), json!(2840));
        assert_eq!(inferred("true"), json!(true));
        assert_eq!(inferred("[1,2]"), json!([1, 2]));
        assert_eq!(inferred("\"2840\""), json!("2840"));
        assert_eq!(inferred("rust cli"), json!("rust cli"));
    }

    #[test]
    fn url_parts_are_percent_encoded() {
        assert_eq!(encoded("a b/c?d=e&f"), "a%20b%2Fc%3Fd%3De%26f");
        assert_eq!(encoded("1234-abcd_x.y~z"), "1234-abcd_x.y~z");
    }

    #[test]
    fn the_v3_prefix_and_slashes_are_dropped_from_the_path() {
        assert_eq!(bare("/v3/serp/google/"), "serp/google");
        assert_eq!(bare("serp/google"), "serp/google");
        assert_eq!(bare("v3x/a"), "v3x/a");
    }
}
