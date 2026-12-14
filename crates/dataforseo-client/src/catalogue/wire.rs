//! The compact JSON form of a catalogue.
//!
//! Many endpoints share a parameter word for word (`tag`, `location_code`, the
//! task `id`), so the file holds each distinct parameter once and an endpoint
//! lists positions in that pool. The file has one parameter or endpoint per
//! line: still compact, and a change to the specification shows up as a diff
//! of the lines it touched.

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{Catalogue, CatalogueError, Endpoint, Kind, Parameter, Specification, method_name};
use crate::Method;

/// The version of the layout below. A reader refuses any other.
const FORMAT: u32 = 1;

#[derive(Deserialize)]
struct WireCatalogue {
    format: u32,
    specification: Specification,
    #[serde(default)]
    parameters: Vec<Parameter>,
    endpoints: Vec<WireEndpoint>,
}

#[derive(Serialize, Deserialize)]
struct WireEndpoint {
    path: String,
    #[serde(with = "method_name")]
    method: Method,
    kind: Kind,
    #[serde(default, skip_serializing_if = "is_false")]
    overlay: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parameters: Vec<u32>,
}

pub(super) fn read(json: &str) -> Result<Catalogue, CatalogueError> {
    let wire: WireCatalogue = serde_json::from_str(json).map_err(CatalogueError::Json)?;
    if wire.format != FORMAT {
        return Err(CatalogueError::UnsupportedFormat(wire.format));
    }
    let pool: Vec<Arc<Parameter>> = wire.parameters.into_iter().map(Arc::new).collect();
    let endpoints = wire
        .endpoints
        .into_iter()
        .map(|endpoint| {
            let parameters = endpoint
                .parameters
                .iter()
                .map(|&index| pool.get(index as usize).cloned().ok_or(index))
                .collect::<Result<_, _>>()
                .map_err(|index| CatalogueError::UnknownParameter {
                    path: endpoint.path.clone(),
                    index,
                })?;
            Ok(Endpoint {
                path: endpoint.path,
                method: endpoint.method,
                kind: endpoint.kind,
                overlay: endpoint.overlay,
                description: endpoint.description,
                parameters,
            })
        })
        .collect::<Result<_, _>>()?;
    Catalogue::new(wire.specification, endpoints)
}

pub(super) fn write(catalogue: &Catalogue) -> String {
    // The pool is in order of first use, which the sorted endpoints fix.
    let mut pool: Vec<&Parameter> = Vec::new();
    let mut positions: HashMap<&Parameter, u32> = HashMap::new();
    let endpoints: Vec<String> = catalogue
        .endpoints
        .iter()
        .map(|endpoint| {
            let parameters = endpoint
                .parameters
                .iter()
                .map(|parameter| {
                    *positions.entry(parameter.as_ref()).or_insert_with(|| {
                        pool.push(parameter);
                        u32::try_from(pool.len() - 1).expect("a catalogue has few parameters")
                    })
                })
                .collect();
            line(&WireEndpoint {
                path: endpoint.path.clone(),
                method: endpoint.method,
                kind: endpoint.kind,
                overlay: endpoint.overlay,
                description: endpoint.description.clone(),
                parameters,
            })
        })
        .collect();
    let parameters: Vec<String> = pool.into_iter().map(line).collect();

    format!(
        "{{\"format\":{FORMAT},\n\"specification\":{},\n\"parameters\":[\n{}\n],\n\"endpoints\":[\n{}\n]}}\n",
        line(&catalogue.specification),
        parameters.join(",\n"),
        endpoints.join(",\n"),
    )
}

/// One value as JSON on one line.
fn line<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("a catalogue value should always be JSON")
}

/// `skip_serializing_if` passes the field by reference.
fn is_false(value: &bool) -> bool {
    !*value
}
