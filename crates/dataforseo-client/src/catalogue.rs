//! The endpoint catalogue: what the CLI knows about every DataForSEO endpoint.
//!
//! A [`Catalogue`] lists every [`Endpoint`] with its path, method, family,
//! kind and [`Parameter`]s. The one built into the crate ([`Catalogue::embedded`])
//! comes from DataForSEO's OpenAPI specification at a pinned commit plus the
//! hand-kept overlay in `catalogue/overlay.yaml`. A maintainer runs the
//! generator (`examples/catalogue-gen.rs`) to turn those two into
//! `catalogue/catalogue.json`, the compact form embedded here, so neither
//! building the crate nor starting the CLI ever reads the specification.

use std::fmt;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use crate::Method;
use crate::client::bare_path;

#[cfg(any(test, feature = "catalogue-build"))]
pub mod build;
#[cfg(any(test, feature = "catalogue-build"))]
mod text;
mod wire;

/// The compact catalogue written by the generator.
const EMBEDDED: &str = include_str!("../catalogue/catalogue.json");

/// The families of the API and the names DataForSEO gives them.
const FAMILY_NAMES: &[(&str, &str)] = &[
    ("ai_optimization", "AI Optimization"),
    ("app_data", "App Data"),
    ("appendix", "Appendix"),
    ("backlinks", "Backlinks"),
    ("business_data", "Business Data"),
    ("content_analysis", "Content Analysis"),
    ("dataforseo_labs", "DataForSEO Labs"),
    ("domain_analytics", "Domain Analytics"),
    ("keywords_data", "Keywords Data"),
    ("merchant", "Merchant"),
    ("on_page", "OnPage"),
    ("serp", "SERP"),
];

/// Every endpoint the CLI knows, sorted by path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalogue {
    specification: Specification,
    endpoints: Vec<Endpoint>,
}

/// The specification a catalogue was built from. The specification has no
/// version tags, so the commit is its only version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Specification {
    /// The GitHub repository, as `owner/name`.
    pub repository: String,
    /// The specification file's path in that repository.
    pub file: String,
    /// The full SHA of the commit.
    pub commit: String,
    /// The commit's date, in RFC 3339 form and UTC. It orders two catalogues
    /// by age.
    pub committed: String,
}

/// One API path with its method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    path: String,
    method: Method,
    kind: Kind,
    overlay: bool,
    description: String,
    parameters: Vec<Arc<Parameter>>,
}

/// What an endpoint does in the API's workflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Answers in the same request (`…/live`).
    Live,
    /// Queues tasks for the Standard method (`…/task_post`).
    TaskPost,
    /// Lists the queued tasks that are ready to collect (`…/tasks_ready`,
    /// `…/tasks_fixed`).
    Readiness,
    /// Returns the result of one queued task (`…/task_get/…`).
    TaskResult,
    /// A free lookup list, such as locations, languages or filters.
    Reference,
    /// Anything else.
    Other,
}

/// One request field of an endpoint.
///
/// The specification says nothing machine-readable about which parameters are
/// required, or about their defaults and allowed values; where it says so at
/// all, it says so in the description.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    /// The field's name in the request.
    pub name: String,
    /// The type of its value.
    #[serde(rename = "type")]
    pub value_type: ParameterType,
    /// The type of each element, for an array whose elements have one type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<ParameterType>,
    /// Where the value goes in the request.
    #[serde(
        rename = "in",
        default,
        skip_serializing_if = "ParameterLocation::is_body"
    )]
    pub location: ParameterLocation,
    /// The description, as plain text with one line per paragraph.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// The JSON type of a parameter's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParameterType {
    /// Text.
    String,
    /// A whole number.
    Integer,
    /// A number that may have a fraction.
    Number,
    /// `true` or `false`.
    Boolean,
    /// A list.
    Array,
    /// A JSON object.
    Object,
}

/// Where a parameter's value goes in the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParameterLocation {
    /// A field of a task object in the JSON body.
    #[default]
    Body,
    /// A `{name}` segment of the path.
    Path,
    /// The query string.
    Query,
}

/// An endpoint found for a concrete path, with the values the path gave for
/// the endpoint's path parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved<'a> {
    /// The endpoint the path belongs to.
    pub endpoint: &'a Endpoint,
    /// Each path parameter's name and the value found in the path. Empty when
    /// the path has no parameters, or was given as the template itself.
    pub path_parameters: Vec<(&'a str, String)>,
}

/// Why a catalogue could not be read.
#[derive(Debug)]
pub enum CatalogueError {
    /// The text is not the JSON of a catalogue.
    Json(serde_json::Error),
    /// The catalogue was written in a format this version does not read.
    UnsupportedFormat(u32),
    /// An endpoint names a parameter the catalogue does not hold.
    UnknownParameter {
        /// The endpoint's path.
        path: String,
        /// The parameter's position in the catalogue's parameter list.
        index: u32,
    },
    /// Two endpoints have the same path.
    DuplicatePath(String),
}

impl Catalogue {
    /// The catalogue built into the crate. It is read on first use, never at
    /// start-up.
    ///
    /// # Panics
    ///
    /// Panics when the embedded catalogue is broken, which the crate's tests
    /// rule out for a released build.
    pub fn embedded() -> &'static Self {
        static CATALOGUE: OnceLock<Catalogue> = OnceLock::new();
        CATALOGUE.get_or_init(|| {
            Self::from_json(EMBEDDED).expect("the embedded catalogue should be valid")
        })
    }

    /// Reads a catalogue from its compact JSON form.
    pub fn from_json(json: &str) -> Result<Self, CatalogueError> {
        wire::read(json)
    }

    /// Writes the catalogue in its compact JSON form. The same catalogue
    /// always gives the same bytes.
    pub fn to_json(&self) -> String {
        wire::write(self)
    }

    /// Makes a catalogue of `endpoints`, sorted by path.
    fn new(
        specification: Specification,
        mut endpoints: Vec<Endpoint>,
    ) -> Result<Self, CatalogueError> {
        endpoints.sort_by(|a, b| a.path.cmp(&b.path));
        if let Some(pair) = endpoints
            .windows(2)
            .find(|pair| pair[0].path == pair[1].path)
        {
            return Err(CatalogueError::DuplicatePath(pair[0].path.clone()));
        }
        Ok(Self {
            specification,
            endpoints,
        })
    }

    /// The specification this catalogue was built from.
    pub fn specification(&self) -> &Specification {
        &self.specification
    }

    /// Every endpoint, sorted by path.
    pub fn endpoints(&self) -> &[Endpoint] {
        &self.endpoints
    }

    /// Finds the endpoint a path belongs to.
    ///
    /// The path may be written with or without a leading `/` and the `v3/`
    /// prefix. It may be a path of the catalogue, such as
    /// `serp/google/organic/task_get/advanced/{id}`, or a concrete one with
    /// the path parameters filled in.
    pub fn get(&self, path: &str) -> Option<&Endpoint> {
        self.resolve(path).map(|resolved| resolved.endpoint)
    }

    /// Finds the endpoint a path belongs to, as [`get`](Self::get) does, and
    /// the values the path gives for its path parameters.
    pub fn resolve(&self, path: &str) -> Option<Resolved<'_>> {
        let path = bare_path(path);
        if let Some(endpoint) = self.exact(path) {
            return Some(Resolved {
                endpoint,
                path_parameters: Vec::new(),
            });
        }
        self.endpoints.iter().find_map(|endpoint| {
            let path_parameters = endpoint.match_concrete(path)?;
            Some(Resolved {
                endpoint,
                path_parameters,
            })
        })
    }

    /// The endpoint that lists the finished tasks of a task-post endpoint: its
    /// `tasks_ready` sibling. `None` when `task_post` is not a task-post
    /// endpoint.
    pub fn readiness_of(&self, task_post: &Endpoint) -> Option<&Endpoint> {
        let prefix = task_post.task_prefix()?;
        self.exact(&format!("{prefix}tasks_ready"))
    }

    /// The endpoints that return the results of a task-post endpoint's tasks:
    /// its `task_get` siblings, one per result format. Empty when there are
    /// none, or when `task_post` is not a task-post endpoint.
    pub fn results_of(&self, task_post: &Endpoint) -> Vec<&Endpoint> {
        let Some(prefix) = task_post.task_prefix() else {
            return Vec::new();
        };
        let results = format!("{prefix}task_get");
        self.endpoints
            .iter()
            .filter(|endpoint| {
                endpoint
                    .path
                    .strip_prefix(&results)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .collect()
    }

    /// The endpoint whose catalogue path is exactly `path`.
    fn exact(&self, path: &str) -> Option<&Endpoint> {
        let index = self
            .endpoints
            .binary_search_by(|endpoint| endpoint.path.as_str().cmp(path))
            .ok()?;
        Some(&self.endpoints[index])
    }
}

impl Endpoint {
    /// The path, without the `/v3/` prefix. A path parameter is written
    /// `{name}`.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The HTTP method.
    pub fn method(&self) -> Method {
        self.method
    }

    /// The family: the path's first segment, such as `serp` or `backlinks`.
    /// [`family_name`] gives the name DataForSEO uses for it.
    pub fn family(&self) -> &str {
        self.path.split('/').next().unwrap_or_default()
    }

    /// What the endpoint does in the API's workflows.
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// Whether the endpoint comes from the overlay: the documentation
    /// describes it, and the specification lacks it.
    pub fn is_overlay(&self) -> bool {
        self.overlay
    }

    /// The description, as plain text with one line per paragraph.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// The parameters, in the specification's order.
    pub fn parameters(&self) -> &[Arc<Parameter>] {
        &self.parameters
    }

    /// The parameter called `name`.
    pub fn parameter(&self, name: &str) -> Option<&Parameter> {
        self.parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .map(Arc::as_ref)
    }

    /// For a task-post endpoint, the path up to `task_post`, which its
    /// `tasks_ready` and `task_get` siblings share.
    fn task_prefix(&self) -> Option<&str> {
        if self.kind != Kind::TaskPost {
            return None;
        }
        self.path.strip_suffix("task_post")
    }

    /// Matches a concrete path against this endpoint's path, segment by
    /// segment. Returns the value of each `{name}` segment, or `None` when the
    /// path belongs to another endpoint.
    fn match_concrete(&self, path: &str) -> Option<Vec<(&str, String)>> {
        if !self.path.contains('{') {
            return None;
        }
        let mut values = Vec::new();
        let mut template = self.path.split('/');
        let mut concrete = path.split('/');
        loop {
            match (template.next(), concrete.next()) {
                (None, None) => return Some(values),
                (Some(segment), Some(value)) => match placeholder(segment) {
                    Some(name) if !value.is_empty() => values.push((name, value.to_owned())),
                    None if segment == value => {}
                    _ => return None,
                },
                _ => return None,
            }
        }
    }
}

impl Kind {
    /// The kind's name in the catalogue, such as `task_post`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::TaskPost => "task_post",
            Self::Readiness => "readiness",
            Self::TaskResult => "task_result",
            Self::Reference => "reference",
            Self::Other => "other",
        }
    }
}

impl ParameterType {
    /// The type's name, as JSON Schema writes it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Array => "array",
            Self::Object => "object",
        }
    }
}

impl ParameterLocation {
    fn is_body(&self) -> bool {
        *self == Self::Body
    }
}

impl Specification {
    /// The address the specification file is fetched from at this commit.
    pub fn url(&self) -> String {
        format!(
            "https://raw.githubusercontent.com/{}/{}/{}",
            self.repository, self.commit, self.file
        )
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Display for ParameterType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Display for CatalogueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(f, "the catalogue is not valid: {error}"),
            Self::UnsupportedFormat(format) => {
                write!(
                    f,
                    "the catalogue is in format {format}, which this version cannot read"
                )
            }
            Self::UnknownParameter { path, index } => {
                write!(
                    f,
                    "the catalogue's endpoint {path} names parameter {index}, which it lacks"
                )
            }
            Self::DuplicatePath(path) => write!(f, "the catalogue lists {path} twice"),
        }
    }
}

impl std::error::Error for CatalogueError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

/// The name DataForSEO gives a family, such as `SERP` for `serp`. A family the
/// crate does not know keeps its path segment as its name.
pub fn family_name(family: &str) -> &str {
    FAMILY_NAMES
        .iter()
        .find(|(segment, _)| *segment == family)
        .map_or(family, |(_, name)| name)
}

/// The parameter name in a `{name}` path segment.
fn placeholder(segment: &str) -> Option<&str> {
    segment.strip_prefix('{')?.strip_suffix('}')
}

/// Reads and writes a [`Method`] as `GET` or `POST`.
mod method_name {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::Method;

    pub(super) fn serialize<S: Serializer>(
        method: &Method,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(method.as_str())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Method, D::Error> {
        let name = String::deserialize(deserializer)?;
        Method::from_name(&name).ok_or_else(|| D::Error::unknown_variant(&name, &["GET", "POST"]))
    }
}
