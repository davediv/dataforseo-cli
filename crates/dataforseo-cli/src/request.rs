//! Turning a generic call's arguments into one API request: its method, its path and its
//! body.
//!
//! Parameters are given as `name=value`. On an endpoint in the catalogue, each name must
//! be one of the endpoint's parameters: its value is converted to the catalogue's type,
//! and goes where the catalogue puts it: into the task object of the body, into a
//! `{name}` segment of the path, or into the query string. A path the catalogue does not
//! know is sent as given, its values read as JSON where they can be and as text
//! otherwise. A POST body is a list holding one task object. A whole body can be given
//! instead, and is sent as it is.

use dataforseo_client::catalogue::{Endpoint, ParameterLocation, ParameterType, placeholder};
use dataforseo_client::{Method, Response, bare_path, normalise_path};
use serde_json::{Map, Number, Value, json};

use crate::failure::Failure;
use crate::output::text_of;
use crate::shape::Shape;
use crate::shell::{self, Shell};
use crate::{credentials, lost, suggest};

/// How many names an unknown parameter's error suggests.
const SUGGESTIONS: usize = 3;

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

/// Prints the request `--dry-run` would have sent instead of sending it: its method, the
/// path and full URL it goes to, and its body (`null` for a GET).
pub fn dry_run(shell: &mut Shell, shape: &Shape, request: &Request) -> Result<(), Failure> {
    let planned = planned(shell, request)?;
    shape.print(shell, planned)
}

/// Sends one request with the credentials in force and waits for its answer. `live` says
/// the endpoint answers at once, so that a lost reply is sent again (see [`lost::send`]).
pub fn send(shell: &Shell, request: &Request, live: bool) -> Result<Response, Failure> {
    let client = credentials::client(shell)?;
    let body = request.body.as_ref();
    let sent = lost::send(&client, request.method, &request.path, body, live);
    Ok(shell::block_on(sent)??)
}

/// A request as `--dry-run` prints it: its method, path, URL and body.
pub fn planned(shell: &Shell, request: &Request) -> Result<Value, Failure> {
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

/// One `name=value` argument, split.
struct Argument<'a> {
    name: &'a str,
    value: &'a str,
}

/// Builds the request for `path` as the user wrote it: a concrete path, or the
/// catalogue's path with `{name}` segments for parameters to fill in.
///
/// `endpoint` is the catalogue's entry for the path. Without one, nothing is checked: the
/// request is a POST when it has parameters or a body, and a GET otherwise. `method`,
/// when given, overrides the method either way. `body`, when given, is sent unchanged and
/// no parameter may be given beside it.
pub fn build(
    endpoint: Option<&Endpoint>,
    path: &str,
    parameters: &[String],
    body: Option<Value>,
    method: Option<Method>,
) -> Result<Request, Failure> {
    let arguments = split(parameters)?;
    if body.is_some() && !arguments.is_empty() {
        return Err(Failure::usage(
            "give the request body with --data or as name=value parameters, not both",
        ));
    }
    let method = method.unwrap_or(match endpoint {
        Some(endpoint) => endpoint.method(),
        None if body.is_some() || !arguments.is_empty() => Method::Post,
        None => Method::Get,
    });

    let mut path = bare_path(path).to_owned();
    let mut query = Vec::new();
    let mut task = Map::new();
    for argument in &arguments {
        let (location, value) = placed(endpoint, method, argument)?;
        match location {
            ParameterLocation::Body => {
                task.insert(argument.name.to_owned(), value);
            }
            ParameterLocation::Path => fill(&mut path, argument.name, &text_of(&value))?,
            ParameterLocation::Query => query.push(pair(argument.name, &text_of(&value))),
        }
    }
    if let Some(name) = path.split('/').find_map(placeholder) {
        return Err(missing_path_value(name));
    }
    let body = match method {
        Method::Post => Some(body.unwrap_or_else(|| Value::Array(vec![Value::Object(task)]))),
        Method::Get if body.is_some() || !task.is_empty() => {
            let failure = Failure::usage(format!(
                "{path} is sent as a GET request, which takes no body"
            ));
            return Err(match endpoint {
                Some(endpoint) => failure.with_hint(format!(
                    "See its parameters with `dfs describe {}`.",
                    endpoint.path()
                )),
                None => failure.with_hint("Send it as a POST request with --method post."),
            });
        }
        Method::Get => None,
    };
    if !query.is_empty() {
        let separator = if path.contains('?') { '&' } else { '?' };
        path = format!("{path}{separator}{}", query.join("&"));
    }
    Ok(Request { method, path, body })
}

/// Where an argument goes, and its value. On an endpoint in the catalogue, where the
/// catalogue puts it, converted to its type. Otherwise into the body of a POST, read as
/// JSON where it can be, and into the query string of a GET, as it is.
fn placed(
    endpoint: Option<&Endpoint>,
    method: Method,
    argument: &Argument<'_>,
) -> Result<(ParameterLocation, Value), Failure> {
    let Some(endpoint) = endpoint else {
        return Ok(match method {
            Method::Post => (ParameterLocation::Body, inferred(argument.value)),
            Method::Get => (ParameterLocation::Query, argument.value.into()),
        });
    };
    let Some(parameter) = endpoint.parameter(argument.name) else {
        return Err(unknown_parameter(endpoint, argument.name));
    };
    let value = coerced(
        argument.name,
        parameter.value_type,
        parameter.items,
        argument.value,
    )?;
    Ok((parameter.location, value))
}

/// The failure for a name that is not one of the endpoint's parameters, with the nearest
/// names that are.
pub fn unknown_parameter(endpoint: &Endpoint, name: &str) -> Failure {
    let failure = Failure::usage(format!("{} has no parameter {name}", endpoint.path()));
    let names = endpoint
        .parameters()
        .iter()
        .map(|parameter| parameter.name.as_str());
    let nearest = suggest::nearest(name, names, SUGGESTIONS);
    let help = format!(
        "See its parameters with `dfs describe {}`, or send a whole body with --data, which \
         is not checked.",
        endpoint.path()
    );
    failure.with_hint(suggest::hint(&nearest, &help))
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
fn coerced(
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
fn inferred(value: &str) -> Value {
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

/// A `name=value` pair of a query string, both percent-encoded.
fn pair(name: &str, value: &str) -> String {
    format!("{}={}", encoded(name), encoded(value))
}

/// Fills the `{name}` segment of `path` with `value`.
fn fill(path: &mut String, name: &str, value: &str) -> Result<(), Failure> {
    if value.is_empty() {
        return Err(missing_path_value(name));
    }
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

/// The failure for a `{name}` segment of the path left without a value.
fn missing_path_value(name: &str) -> Failure {
    Failure::usage(format!("the path needs a value for {{{name}}}")).with_hint(format!(
        "Give it as {name}=<value>, or write it in the path."
    ))
}

/// Percent-encodes everything but the characters a URL never needs encoded.
fn encoded(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0xF)]));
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
}
