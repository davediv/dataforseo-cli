//! Builds a catalogue from DataForSEO's OpenAPI specification and the overlay.
//!
//! This is the only code that reads the specification, a YAML file of about
//! 5 MB. It runs when a maintainer regenerates the embedded catalogue, never
//! when the crate is built or the CLI starts, so it sits behind the
//! `catalogue-build` feature and the YAML parser stays out of the binary.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use serde::Deserialize;
use serde::de::value::Error as ValueError;
use serde::de::{Deserializer, IgnoredAny, IntoDeserializer, MapAccess, Visitor};

use super::text::plain_text;
use super::{
    Catalogue, Endpoint, Kind, Parameter, ParameterLocation, ParameterType, Specification,
    TASK_GET, TASK_POST, TASKS_READY, placeholder,
};
use crate::client::http_client;
use crate::{DEFAULT_TIMEOUT, Error, ErrorKind, Method};

/// The prefix every path of the specification carries and the catalogue drops.
const PATH_PREFIX: &str = "/v3/";

/// How many `$ref`, array and `oneOf` layers a request body may be wrapped in.
const MAX_SCHEMA_DEPTH: usize = 8;

/// The hand-kept half of the catalogue: the pinned specification commit, the
/// documented endpoints the specification lacks, and corrections to its
/// known errors.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    /// The specification commit the catalogue is built from.
    pub specification: Specification,
    #[serde(default)]
    endpoints: Vec<OverlayEndpoint>,
    #[serde(default)]
    corrections: Corrections,
}

/// Why a catalogue could not be built.
#[derive(Debug)]
pub enum BuildError {
    /// The specification could not be read, or holds something the catalogue
    /// cannot express.
    Specification(String),
    /// The overlay could not be read, or no longer fits the specification.
    Overlay(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OverlayEndpoint {
    path: String,
    method: Method,
    description: String,
    kind: Option<Kind>,
    borrow: Option<Borrow>,
    #[serde(default)]
    parameters: Vec<Parameter>,
}

/// Parameters an overlay endpoint takes over from an endpoint of the
/// specification: the named ones, or all of them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Borrow {
    from: String,
    parameters: Option<Vec<String>>,
}

impl Borrow {
    /// The parameters to take over from `source`: the named ones in the
    /// order named, or all of them.
    fn take<'a>(&self, source: &'a Endpoint) -> Result<Vec<&'a Arc<Parameter>>, String> {
        let Some(names) = &self.parameters else {
            return Ok(source.parameters.iter().collect());
        };
        names
            .iter()
            .map(|name| {
                source
                    .parameters
                    .iter()
                    .find(|parameter| parameter.name == *name)
                    .ok_or_else(|| format!("it borrows {name}, which {} lacks", self.from))
            })
            .collect()
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Corrections {
    #[serde(default)]
    parameter_types: Vec<TypeCorrection>,
    #[serde(default)]
    kinds: Vec<KindCorrection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TypeCorrection {
    name: String,
    from: ParameterType,
    to: ParameterType,
    /// Why the specification is wrong. Required, and read only by people.
    #[serde(rename = "reason")]
    _reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KindCorrection {
    path: String,
    kind: Kind,
    /// Why the path does not tell the kind. Required, and read only by people.
    #[serde(rename = "reason")]
    _reason: String,
}

/// The parts of the OpenAPI document the catalogue is built from. Everything
/// else in it, the responses above all, is skipped.
#[derive(Deserialize)]
struct Document {
    paths: Ordered<PathItem>,
    #[serde(default)]
    components: Components,
}

#[derive(Default, Deserialize)]
struct Components {
    #[serde(default)]
    schemas: HashMap<String, Schema>,
}

#[derive(Deserialize)]
struct PathItem {
    get: Option<Operation>,
    post: Option<Operation>,
    // The other methods of OpenAPI. The catalogue has no place for them, so
    // the build reads them only to refuse them.
    put: Option<IgnoredAny>,
    patch: Option<IgnoredAny>,
    delete: Option<IgnoredAny>,
    head: Option<IgnoredAny>,
    options: Option<IgnoredAny>,
    trace: Option<IgnoredAny>,
    #[serde(default)]
    parameters: Vec<SpecParameter>,
}

#[derive(Deserialize)]
struct Operation {
    #[serde(default)]
    description: String,
    #[serde(default)]
    parameters: Vec<SpecParameter>,
    #[serde(rename = "requestBody")]
    request_body: Option<RequestBody>,
}

/// A path or query parameter.
#[derive(Deserialize)]
struct SpecParameter {
    name: String,
    #[serde(rename = "in")]
    location: String,
    #[serde(default)]
    description: String,
    schema: Option<Schema>,
}

#[derive(Deserialize)]
struct RequestBody {
    #[serde(default)]
    content: HashMap<String, MediaType>,
}

#[derive(Deserialize)]
struct MediaType {
    schema: Option<Schema>,
}

#[derive(Default, Deserialize)]
struct Schema {
    #[serde(rename = "$ref")]
    reference: Option<String>,
    #[serde(rename = "type")]
    value_type: Option<String>,
    #[serde(default)]
    description: String,
    items: Option<Box<Schema>>,
    #[serde(rename = "oneOf", default)]
    one_of: Vec<Schema>,
    #[serde(default)]
    properties: Ordered<Schema>,
}

/// A YAML mapping with its entries in the order the file gives them. The
/// specification lists an endpoint's main parameters first, and the catalogue
/// keeps that order.
struct Ordered<T>(Vec<(String, T)>);

impl Overlay {
    /// Reads the overlay from its YAML text.
    pub fn parse(yaml: &str) -> Result<Self, BuildError> {
        parse_yaml(yaml).map_err(|error| BuildError::Overlay(format!("it is not valid: {error}")))
    }
}

/// Builds the catalogue from the specification's YAML text and the overlay.
///
/// The result depends on nothing else, so the same two inputs always give the
/// same catalogue. Anything the build cannot place fails it: a stale overlay
/// entry, an unknown type, a method other than GET or POST.
pub fn build(specification_yaml: &str, overlay: &Overlay) -> Result<Catalogue, BuildError> {
    let document: Document = parse_yaml(specification_yaml)
        .map_err(|error| BuildError::Specification(format!("it is not valid: {error}")))?;

    let mut endpoints = Vec::new();
    for (path, item) in &document.paths.0 {
        let others = [
            &item.put,
            &item.patch,
            &item.delete,
            &item.head,
            &item.options,
            &item.trace,
        ];
        if others.iter().any(|operation| operation.is_some()) {
            return Err(BuildError::Specification(format!(
                "{path} has a method other than GET and POST"
            )));
        }
        for (method, operation) in [(Method::Get, &item.get), (Method::Post, &item.post)] {
            if let Some(operation) = operation {
                endpoints.push(document.endpoint(path, method, item, operation)?);
            }
        }
    }

    overlay.correct_types(&mut endpoints)?;
    overlay.add_endpoints(&mut endpoints)?;
    overlay.correct_kinds(&mut endpoints)?;

    Catalogue::new(overlay.specification.clone(), endpoints)
        .map_err(|error| BuildError::Specification(error.to_string()))
}

/// Fetches the specification's YAML text from GitHub at its pinned commit.
///
/// A response other than 200 is an [`ErrorKind::Unexpected`] error; a request
/// that does not complete is an [`ErrorKind::Network`] one.
pub async fn fetch(specification: &Specification) -> Result<String, Error> {
    fetch_from(&specification.url()).await
}

async fn fetch_from(url: &str) -> Result<String, Error> {
    let http = http_client(DEFAULT_TIMEOUT)?;
    let response = http.get(url).send().await.map_err(Error::from_transport)?;
    let status = response.status().as_u16();
    if status != 200 {
        let message = format!("{url} answered HTTP {status}");
        return Err(Error::new(ErrorKind::Unexpected, message).with_http_status(status));
    }
    response.text().await.map_err(Error::from_transport)
}

/// Works out an endpoint's kind from its path and method.
fn kind_of(path: &str, method: Method) -> Kind {
    let last = path.rsplit('/').next().unwrap_or_default();
    let has = |wanted: &str| path.split('/').any(|segment| segment == wanted);
    if has("live") {
        Kind::Live
    } else if last == TASK_POST {
        Kind::TaskPost
    } else if last == TASKS_READY || last == "tasks_fixed" {
        Kind::Readiness
    } else if has(TASK_GET) {
        Kind::TaskResult
    } else if method == Method::Get && path_parameters(path).all(|name| name == "country") {
        // A GET that takes no id is a free lookup list. Location lists come
        // whole or filtered by `{country}`; any other path parameter names one
        // task or one item, which is not a list.
        Kind::Reference
    } else {
        Kind::Other
    }
}

/// The names of the `{name}` segments of a path.
fn path_parameters(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter_map(placeholder)
}

impl Document {
    fn endpoint(
        &self,
        path: &str,
        method: Method,
        item: &PathItem,
        operation: &Operation,
    ) -> Result<Endpoint, BuildError> {
        let invalid = |problem: String| BuildError::Specification(format!("{path}: {problem}"));
        let bare = path
            .strip_prefix(PATH_PREFIX)
            .ok_or_else(|| invalid(format!("the path does not start with {PATH_PREFIX}")))?;

        let mut parameters = Vec::new();
        // A parameter with no schema is a string, as OpenAPI has it.
        let mut add = |name: &str, schema: Option<&Schema>, location, description: &str| {
            let (value_type, items) = match schema {
                Some(schema) => self
                    .types(schema)
                    .map_err(|problem| invalid(format!("parameter {name}: {problem}")))?,
                None => (ParameterType::String, None),
            };
            parameters.push(Parameter {
                name: name.to_owned(),
                value_type,
                items,
                location,
                description: plain_text(description),
            });
            Ok(())
        };
        for parameter in item.parameters.iter().chain(&operation.parameters) {
            let name = &parameter.name;
            let location = match parameter.location.as_str() {
                "path" => ParameterLocation::Path,
                "query" => ParameterLocation::Query,
                other => return Err(invalid(format!("parameter {name} is in {other}"))),
            };
            add(
                name,
                parameter.schema.as_ref(),
                location,
                &parameter.description,
            )?;
        }
        if let Some(body) = &operation.request_body {
            for (name, schema) in &self.body_properties(body).map_err(&invalid)?.0 {
                add(
                    name,
                    Some(schema),
                    ParameterLocation::Body,
                    &schema.description,
                )?;
            }
        }

        let endpoint = Endpoint {
            path: bare.to_owned(),
            method,
            kind: kind_of(bare, method),
            overlay: false,
            description: plain_text(&operation.description),
            parameters: parameters.into_iter().map(Arc::new).collect(),
        };
        check(&endpoint).map_err(invalid)?;
        Ok(endpoint)
    }

    /// The fields of one task object of a request body. The specification
    /// wraps them as an array of `oneOf` a single `$ref`.
    fn body_properties<'a>(&'a self, body: &'a RequestBody) -> Result<&'a Ordered<Schema>, String> {
        let mut schema = body
            .content
            .get("application/json")
            .and_then(|media| media.schema.as_ref())
            .ok_or("the request body has no JSON schema")?;
        for _ in 0..MAX_SCHEMA_DEPTH {
            schema = if let Some(reference) = &schema.reference {
                self.schema(reference)?
            } else if let Some(items) = &schema.items {
                items
            } else if let [only] = schema.one_of.as_slice() {
                only
            } else if schema.one_of.is_empty() {
                return Ok(&schema.properties);
            } else {
                return Err("the request body is one of several schemas".to_owned());
            };
        }
        Err("the request body's schema is nested too deeply".to_owned())
    }

    /// The type of a parameter and, for an array, of its elements. Elements
    /// may be of no single type, and then the element type is left out.
    fn types(&self, schema: &Schema) -> Result<(ParameterType, Option<ParameterType>), String> {
        let value_type = self.value_type(schema)?.ok_or("it has no type")?;
        let items = match (value_type, &schema.items) {
            (ParameterType::Array, Some(items)) => self
                .value_type(items)
                .map_err(|problem| format!("its elements: {problem}"))?,
            _ => None,
        };
        Ok((value_type, items))
    }

    /// The type a schema states, itself or through what it refers to, or
    /// `None` when it states none.
    fn value_type(&self, schema: &Schema) -> Result<Option<ParameterType>, String> {
        let mut schema = schema;
        for _ in 0..MAX_SCHEMA_DEPTH {
            match (&schema.value_type, &schema.reference) {
                (Some(name), _) => return parameter_type(name).map(Some),
                (None, Some(reference)) => schema = self.schema(reference)?,
                (None, None) if !schema.properties.0.is_empty() => {
                    return Ok(Some(ParameterType::Object));
                }
                (None, None) => return Ok(None),
            }
        }
        Err("its schema is nested too deeply".to_owned())
    }

    fn schema(&self, reference: &str) -> Result<&Schema, String> {
        reference
            .strip_prefix("#/components/schemas/")
            .and_then(|name| self.components.schemas.get(name))
            .ok_or_else(|| format!("the schema {reference} does not exist"))
    }
}

impl Overlay {
    fn correct_types(&self, endpoints: &mut [Endpoint]) -> Result<(), BuildError> {
        for correction in &self.corrections.parameter_types {
            let mut corrected = 0;
            for endpoint in endpoints.iter_mut() {
                for parameter in &mut endpoint.parameters {
                    if parameter.name == correction.name && parameter.value_type == correction.from
                    {
                        Arc::make_mut(parameter).value_type = correction.to;
                        corrected += 1;
                    }
                }
            }
            if corrected == 0 {
                return Err(BuildError::Overlay(format!(
                    "the type correction for {} is stale: no endpoint has it as {}",
                    correction.name, correction.from
                )));
            }
        }
        Ok(())
    }

    fn add_endpoints(&self, endpoints: &mut Vec<Endpoint>) -> Result<(), BuildError> {
        let mut added = Vec::new();
        for addition in &self.endpoints {
            let path = addition.path.as_str();
            let invalid = |problem: String| BuildError::Overlay(format!("{path}: {problem}"));
            if endpoints.iter().any(|endpoint| endpoint.path == path) {
                return Err(invalid(
                    "the specification has this endpoint now; remove it from the overlay"
                        .to_owned(),
                ));
            }
            if added
                .iter()
                .any(|endpoint: &Endpoint| endpoint.path == path)
            {
                return Err(invalid("the overlay lists this endpoint twice".to_owned()));
            }

            let mut parameters: Vec<Arc<Parameter>> =
                addition.parameters.iter().cloned().map(Arc::new).collect();
            if let Some(borrow) = &addition.borrow {
                let from = &borrow.from;
                let source = endpoints
                    .iter()
                    .find(|endpoint| endpoint.path == *from)
                    .ok_or_else(|| format!("it borrows from {from}, which the specification lacks"))
                    .map_err(invalid)?;
                // A parameter the overlay describes itself wins over the borrowed one.
                for parameter in borrow.take(source).map_err(invalid)? {
                    if !parameters.iter().any(|own| own.name == parameter.name) {
                        parameters.push(Arc::clone(parameter));
                    }
                }
            }

            let endpoint = Endpoint {
                path: path.to_owned(),
                method: addition.method,
                kind: addition
                    .kind
                    .unwrap_or_else(|| kind_of(path, addition.method)),
                overlay: true,
                description: plain_text(&addition.description),
                parameters,
            };
            check(&endpoint).map_err(invalid)?;
            added.push(endpoint);
        }
        endpoints.append(&mut added);
        Ok(())
    }

    fn correct_kinds(&self, endpoints: &mut [Endpoint]) -> Result<(), BuildError> {
        for correction in &self.corrections.kinds {
            let path = &correction.path;
            let endpoint = endpoints
                .iter_mut()
                .find(|endpoint| endpoint.path == *path)
                .ok_or_else(|| {
                    BuildError::Overlay(format!("the kind correction for {path} names no endpoint"))
                })?;
            if endpoint.kind == correction.kind {
                return Err(BuildError::Overlay(format!(
                    "the kind correction for {path} is stale: it is {} without it",
                    correction.kind
                )));
            }
            endpoint.kind = correction.kind;
        }
        Ok(())
    }
}

/// Checks what the rest of the crate relies on: a clean path, one path
/// parameter for each `{name}` segment, and no parameter named twice.
fn check(endpoint: &Endpoint) -> Result<(), String> {
    let path = &endpoint.path;
    if path.is_empty() || path.split('/').any(str::is_empty) || path.contains(char::is_whitespace) {
        return Err("the path is not a clean list of segments".to_owned());
    }
    let mut names = HashSet::new();
    for parameter in &endpoint.parameters {
        let name = parameter.name.as_str();
        if name.is_empty() {
            return Err("a parameter has no name".to_owned());
        }
        if !names.insert(name) {
            return Err(format!("parameter {name} is listed twice"));
        }
    }
    let declared: BTreeSet<&str> = endpoint
        .parameters
        .iter()
        .filter(|parameter| parameter.location == ParameterLocation::Path)
        .map(|parameter| parameter.name.as_str())
        .collect();
    let in_path: BTreeSet<&str> = path_parameters(path).collect();
    if let Some(name) = declared.difference(&in_path).next() {
        return Err(format!("path parameter {name} is not in the path"));
    }
    if let Some(name) = in_path.difference(&declared).next() {
        return Err(format!(
            "the path names {{{name}}}, which is not a path parameter"
        ));
    }
    Ok(())
}

/// Reads a JSON Schema type name, by the names the catalogue's own files use.
fn parameter_type(name: &str) -> Result<ParameterType, String> {
    ParameterType::deserialize(name.into_deserializer())
        .map_err(|_: ValueError| format!("its type is {name}, which the catalogue does not know"))
}

/// Reads one YAML document. The specification is far larger than the parser's
/// default limits allow, and it is a file the maintainer chose, so the limits
/// are off.
fn parse_yaml<T: for<'de> Deserialize<'de>>(yaml: &str) -> Result<T, serde_saphyr::Error> {
    let options = serde_saphyr::options! {
        budget: None,
        emit_comments: false,
    };
    serde_saphyr::from_str_with_options(yaml, options)
}

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Ordered<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Entries<T> {
            type Value = Ordered<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a mapping")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }

        deserializer.deserialize_map(Entries(PhantomData))
    }
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Specification(problem) => write!(f, "the specification: {problem}"),
            Self::Overlay(problem) => write!(f, "the overlay: {problem}"),
        }
    }
}

impl std::error::Error for BuildError {}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::USER_AGENT;

    /// A small specification in the shape of DataForSEO's: loose HTML in the
    /// descriptions, and a request body wrapped as an array of `oneOf` a
    /// single `$ref`.
    const SPECIFICATION: &str = r##"
openapi: 3.0.1
paths:
  /v3/serp/google/organic/task_post:
    post:
      tags: [Serp]
      description: "‌\nSets a task.   It is queued."
      requestBody:
        content:
          application/json:
            schema:
              type: array
              items:
                type: object
                oneOf:
                  - $ref: '#/components/schemas/OrganicTaskPost'
                nullable: true
              example:
                - keyword: rust
  /v3/serp/google/organic/tasks_ready:
    get:
      description: Lists the finished tasks.
  /v3/serp/google/organic/task_get/advanced/{id}:
    get:
      description: Returns one result.
      parameters:
        - name: id
          in: path
          description: '<em>task identifier</em><br>a UUID'
          required: true
          schema:
            type: string
        - name: resolve_goto_urls
          in: query
          schema:
            type: boolean
  /v3/serp/google/organic/live/advanced:
    post:
      description: Answers at once.
      requestBody:
        content:
          application/json:
            schema:
              type: array
              items:
                oneOf:
                  - $ref: '#/components/schemas/OrganicLive'
  /v3/serp/google/locations/{country}:
    get:
      description: Lists the locations of a country.
      parameters:
        - name: country
          in: path
          schema:
            type: string
  /v3/appendix/user_data:
    get:
      description: Returns the account.
components:
  schemas:
    OrganicTaskPost:
      type: object
      properties:
        keyword:
          type: string
          description: '<p><em>keyword</em><p><strong>required field</strong><p>up to <code>700</code> characters</p>'
        location_code:
          type: integer
          description: 'see the <a href="https://example.com/locations">list</a> &amp; pick one'
        ratio:
          type: integer
          nullable: true
          description: 'range: <code>0.5-3</code>'
        remove_from_url:
          type: array
          items:
            type: string
          nullable: true
        filters:
          type: array
          items:
            type: object
        tag:
          type: string
        priority:
          type: integer
          format: int64
    OrganicLive:
      type: object
      properties:
        keyword:
          type: string
          description: '<p><em>keyword</em><p><strong>required field</strong><p>up to <code>700</code> characters</p>'
        ratio:
          type: integer
        tag:
          type: string
        extra:
          type: object
          additionalProperties:
            type: string
    Unused:
      type: object
      properties:
        items:
          type: array
          items:
            $ref: '#/components/schemas/Unused'
"##;

    const PIN: &str = "
specification:
  repository: dataforseo/OpenApiDocumentation
  file: openapi_specification.yaml
  commit: 0123456789abcdef0123456789abcdef01234567
  committed: '2026-11-22T16:36:42Z'
";

    fn overlay(rest: &str) -> Overlay {
        Overlay::parse(&format!("{PIN}{rest}")).expect("the test overlay should parse")
    }

    fn built(rest: &str) -> Catalogue {
        build(SPECIFICATION, &overlay(rest)).expect("the test catalogue should build")
    }

    fn failure(specification: &str, rest: &str) -> String {
        build(specification, &overlay(rest))
            .expect_err("the build should fail")
            .to_string()
    }

    fn names(endpoint: &Endpoint) -> Vec<&str> {
        endpoint
            .parameters()
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect()
    }

    #[test]
    fn every_operation_becomes_an_endpoint_without_the_version_prefix() {
        let catalogue = built("");
        let paths: Vec<&str> = catalogue.endpoints().iter().map(Endpoint::path).collect();

        assert_eq!(
            paths,
            [
                "appendix/user_data",
                "serp/google/locations/{country}",
                "serp/google/organic/live/advanced",
                "serp/google/organic/task_get/advanced/{id}",
                "serp/google/organic/task_post",
                "serp/google/organic/tasks_ready",
            ]
        );
        assert_eq!(
            catalogue.specification().commit,
            "0123456789abcdef0123456789abcdef01234567"
        );
    }

    #[test]
    fn an_endpoint_has_its_method_family_kind_and_a_plain_description() {
        let catalogue = built("");
        let post = catalogue.get("serp/google/organic/task_post").unwrap();
        let ready = catalogue.get("serp/google/organic/tasks_ready").unwrap();

        assert_eq!(post.method(), Method::Post);
        assert_eq!(post.family(), "serp");
        assert_eq!(post.kind(), Kind::TaskPost);
        assert_eq!(post.description(), "Sets a task. It is queued.");
        assert!(!post.is_overlay());
        assert_eq!(ready.method(), Method::Get);
        assert_eq!(ready.kind(), Kind::Readiness);
        assert!(ready.parameters().is_empty());
    }

    #[test]
    fn the_kind_comes_from_the_path_and_the_method() {
        let kinds = [
            (
                "serp/google/organic/live/advanced",
                Method::Post,
                Kind::Live,
            ),
            ("backlinks/summary/live", Method::Post, Kind::Live),
            (
                "serp/google/organic/task_post",
                Method::Post,
                Kind::TaskPost,
            ),
            (
                "serp/google/organic/tasks_ready",
                Method::Get,
                Kind::Readiness,
            ),
            (
                "serp/google/organic/tasks_fixed",
                Method::Get,
                Kind::Readiness,
            ),
            (
                "serp/google/organic/task_get/advanced/{id}",
                Method::Get,
                Kind::TaskResult,
            ),
            ("on_page/task_get/{id}", Method::Get, Kind::TaskResult),
            ("serp/google/locations", Method::Get, Kind::Reference),
            (
                "serp/google/locations/{country}",
                Method::Get,
                Kind::Reference,
            ),
            ("backlinks/available_filters", Method::Get, Kind::Reference),
            ("on_page/summary/{id}", Method::Get, Kind::Other),
            ("serp/id_list", Method::Post, Kind::Other),
            ("on_page/pages", Method::Post, Kind::Other),
        ];

        for (path, method, kind) in kinds {
            assert_eq!(kind_of(path, method), kind, "{path}");
        }
    }

    #[test]
    fn body_parameters_keep_the_order_types_and_text_of_the_specification() {
        let catalogue = built("");
        let post = catalogue.get("serp/google/organic/task_post").unwrap();

        assert_eq!(
            names(post),
            [
                "keyword",
                "location_code",
                "ratio",
                "remove_from_url",
                "filters",
                "tag",
                "priority"
            ]
        );
        let keyword = post.parameter("keyword").unwrap();
        assert_eq!(keyword.value_type, ParameterType::String);
        assert_eq!(keyword.location, ParameterLocation::Body);
        assert_eq!(
            keyword.description,
            "keyword\nrequired field\nup to 700 characters"
        );
        assert_eq!(
            post.parameter("location_code").unwrap().description,
            "see the list & pick one"
        );
        assert_eq!(
            post.parameter("location_code").unwrap().value_type,
            ParameterType::Integer
        );
        assert_eq!(
            post.parameter("priority").unwrap().value_type,
            ParameterType::Integer
        );

        let strings = post.parameter("remove_from_url").unwrap();
        assert_eq!(strings.value_type, ParameterType::Array);
        assert_eq!(strings.items, Some(ParameterType::String));
        assert_eq!(
            post.parameter("filters").unwrap().items,
            Some(ParameterType::Object)
        );
        assert_eq!(post.parameter("tag").unwrap().items, None);
        assert_eq!(post.parameter("tag").unwrap().description, "");

        let live = catalogue.get("serp/google/organic/live/advanced").unwrap();
        assert_eq!(
            live.parameter("extra").unwrap().value_type,
            ParameterType::Object
        );
    }

    #[test]
    fn path_and_query_parameters_come_before_the_body() {
        let catalogue = built("");
        let result = catalogue
            .get("serp/google/organic/task_get/advanced/{id}")
            .unwrap();

        assert_eq!(names(result), ["id", "resolve_goto_urls"]);
        let id = result.parameter("id").unwrap();
        assert_eq!(id.location, ParameterLocation::Path);
        assert_eq!(id.value_type, ParameterType::String);
        assert_eq!(id.description, "task identifier\na UUID");
        let resolve = result.parameter("resolve_goto_urls").unwrap();
        assert_eq!(resolve.location, ParameterLocation::Query);
        assert_eq!(resolve.value_type, ParameterType::Boolean);
    }

    #[test]
    fn the_overlay_adds_an_endpoint_with_its_own_and_borrowed_parameters() {
        let catalogue = built(
            "
endpoints:
  - path: serp/google/web_mode/task_post
    method: POST
    description: Sets a Web Mode task.
    borrow:
      from: serp/google/organic/task_post
      parameters: [tag, keyword]
    parameters:
      - name: goto_urls
        type: array
        items: string
        description: URLs to resolve
      - name: tag
        type: string
        description: its own tag
  - path: serp/google/web_mode/task_get/advanced/{id}
    method: GET
    description: Returns a Web Mode result.
    borrow:
      from: serp/google/organic/task_get/advanced/{id}
  - path: appendix/converter
    method: POST
    description: Converts.
    kind: live
",
        );

        let post = catalogue.get("serp/google/web_mode/task_post").unwrap();
        assert!(post.is_overlay());
        assert_eq!(post.kind(), Kind::TaskPost);
        assert_eq!(post.description(), "Sets a Web Mode task.");
        // Its own parameters come first, and win over a borrowed namesake.
        assert_eq!(names(post), ["goto_urls", "tag", "keyword"]);
        assert_eq!(post.parameter("tag").unwrap().description, "its own tag");
        assert_eq!(
            post.parameter("goto_urls").unwrap().items,
            Some(ParameterType::String)
        );
        assert_eq!(
            post.parameter("keyword"),
            catalogue
                .get("serp/google/organic/task_post")
                .unwrap()
                .parameter("keyword")
        );

        let result = catalogue
            .get("serp/google/web_mode/task_get/advanced/{id}")
            .unwrap();
        assert_eq!(result.method(), Method::Get);
        assert_eq!(result.kind(), Kind::TaskResult);
        assert_eq!(names(result), ["id", "resolve_goto_urls"]);

        assert_eq!(
            catalogue.get("appendix/converter").unwrap().kind(),
            Kind::Live
        );
        assert_eq!(catalogue.endpoints().len(), 9);
    }

    #[test]
    fn a_type_correction_reaches_every_endpoint_that_has_the_parameter() {
        let catalogue = built(
            "
corrections:
  parameter_types:
    - name: ratio
      from: integer
      to: number
      reason: The range is 0.5 to 3.
",
        );

        for path in [
            "serp/google/organic/task_post",
            "serp/google/organic/live/advanced",
        ] {
            let ratio = catalogue.get(path).unwrap().parameter("ratio").unwrap();
            assert_eq!(ratio.value_type, ParameterType::Number, "{path}");
        }
        let post = catalogue.get("serp/google/organic/task_post").unwrap();
        assert_eq!(
            post.parameter("location_code").unwrap().value_type,
            ParameterType::Integer
        );
    }

    #[test]
    fn a_borrowed_parameter_carries_the_type_correction() {
        let catalogue = built(
            "
endpoints:
  - path: serp/google/web_mode/live/advanced
    method: POST
    description: Answers at once.
    borrow:
      from: serp/google/organic/live/advanced
corrections:
  parameter_types:
    - name: ratio
      from: integer
      to: number
      reason: The range is 0.5 to 3.
",
        );

        let live = catalogue.get("serp/google/web_mode/live/advanced").unwrap();
        assert_eq!(
            live.parameter("ratio").unwrap().value_type,
            ParameterType::Number
        );
    }

    #[test]
    fn a_kind_correction_overrides_the_path() {
        let rest = "
corrections:
  kinds:
    - path: appendix/user_data
      kind: other
      reason: Account data, not a list.
";

        assert_eq!(
            built("").get("appendix/user_data").unwrap().kind(),
            Kind::Reference
        );
        assert_eq!(
            built(rest).get("appendix/user_data").unwrap().kind(),
            Kind::Other
        );
    }

    #[test]
    fn a_stale_overlay_entry_fails_the_build() {
        let stale_type = "
corrections:
  parameter_types:
    - {name: ratio, from: boolean, to: number, reason: none}
";
        let stale_kind = "
corrections:
  kinds:
    - {path: serp/google/organic/task_post, kind: task_post, reason: none}
";
        let missing_kind = "
corrections:
  kinds:
    - {path: serp/nowhere, kind: other, reason: none}
";
        let duplicate = "
endpoints:
  - {path: appendix/user_data, method: GET, description: Already there.}
";
        let listed_twice = "
endpoints:
  - {path: serp/new/live, method: POST, description: New.}
  - {path: serp/new/live, method: POST, description: New again.}
";
        let missing_source = "
endpoints:
  - path: serp/new/live
    method: POST
    description: New.
    borrow: {from: serp/nowhere/live}
";
        let missing_parameter = "
endpoints:
  - path: serp/new/live
    method: POST
    description: New.
    borrow: {from: serp/google/organic/live/advanced, parameters: [keyword, depth]}
";
        let missing_path_parameter = "
endpoints:
  - {path: 'serp/new/task_get/{id}', method: GET, description: New.}
";

        for (overlay, expected) in [
            (stale_type, "the type correction for ratio is stale"),
            (stale_kind, "is stale"),
            (missing_kind, "names no endpoint"),
            (duplicate, "remove it from the overlay"),
            (
                listed_twice,
                "the overlay: serp/new/live: the overlay lists this endpoint twice",
            ),
            (missing_source, "serp/nowhere/live"),
            (missing_parameter, "it borrows depth"),
            (missing_path_parameter, "{id}"),
        ] {
            let message = failure(SPECIFICATION, overlay);
            assert!(message.contains(expected), "{message}");
        }
    }

    #[test]
    fn an_overlay_with_an_unknown_key_is_refused() {
        let error = Overlay::parse(&format!("{PIN}endpoint: []\n")).unwrap_err();

        assert!(matches!(error, BuildError::Overlay(_)), "{error}");
    }

    #[test]
    fn a_specification_the_catalogue_cannot_express_fails_the_build() {
        let other_prefix = "
paths:
  /v4/serp/thing:
    get:
      description: Elsewhere.
";
        let other_type = "
paths:
  /v3/serp/thing/live:
    post:
      requestBody:
        content:
          application/json:
            schema:
              type: array
              items:
                oneOf:
                  - $ref: '#/components/schemas/Thing'
components:
  schemas:
    Thing:
      properties:
        when:
          type: date
";
        let missing_schema = "
paths:
  /v3/serp/thing/live:
    post:
      requestBody:
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Nowhere'
";

        let other_element_type = "
paths:
  /v3/serp/thing:
    get:
      parameters:
        - name: days
          in: query
          schema:
            type: array
            items:
              type: date
";

        for method in ["put", "patch", "delete", "head", "options", "trace"] {
            let specification =
                format!("\npaths:\n  /v3/serp/thing:\n    {method}:\n      description: Other.\n");
            let message = failure(&specification, "");
            assert!(
                message.contains("a method other than GET and POST"),
                "{method}: {message}"
            );
        }
        for (specification, expected) in [
            (other_prefix, "does not start with /v3/"),
            (other_type, "parameter when: its type is date"),
            (
                other_element_type,
                "parameter days: its elements: its type is date",
            ),
            (missing_schema, "Nowhere does not exist"),
            ("paths: [", "the specification: it is not valid"),
        ] {
            let message = failure(specification, "");
            assert!(message.contains(expected), "{message}");
        }
    }

    #[test]
    fn the_same_inputs_always_give_the_same_bytes() {
        let rest = "
endpoints:
  - path: serp/google/web_mode/live/advanced
    method: POST
    description: Answers at once.
    borrow:
      from: serp/google/organic/live/advanced
";
        let first = built(rest).to_json();
        let second = built(rest).to_json();

        assert_eq!(first, second);
        assert_eq!(Catalogue::from_json(&first).unwrap(), built(rest));
        assert_eq!(Catalogue::from_json(&first).unwrap().to_json(), first);
    }

    #[tokio::test]
    async fn the_specification_is_fetched_as_text() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/owner/name/abc123/openapi_specification.yaml"))
            .and(header("user-agent", USER_AGENT))
            .respond_with(ResponseTemplate::new(200).set_body_string("paths: {}\n"))
            .expect(1)
            .mount(&server)
            .await;

        let url = format!(
            "{}/owner/name/abc123/openapi_specification.yaml",
            server.uri()
        );
        assert_eq!(fetch_from(&url).await.unwrap(), "paths: {}\n");
    }

    #[tokio::test]
    async fn a_specification_that_is_not_there_is_an_error_naming_the_status() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404).set_body_string("404: Not Found"))
            .mount(&server)
            .await;

        let error = fetch_from(&format!("{}/missing.yaml", server.uri()))
            .await
            .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::Unexpected);
        assert_eq!(error.http_status(), Some(404));
        assert!(
            error.message().ends_with("/missing.yaml answered HTTP 404"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_host_that_cannot_be_reached_is_a_network_error() {
        // A port that was free a moment ago, with nothing listening on it.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a local port should be free")
            .port();

        let error = fetch_from(&format!("http://127.0.0.1:{port}/spec.yaml"))
            .await
            .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::Network);
    }
}
