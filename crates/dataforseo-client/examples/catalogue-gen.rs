//! Regenerates the endpoint catalogue the crate embeds. A maintainer runs it;
//! building the crate never does.
//!
//! ```text
//! cargo run -p dataforseo-client --features catalogue-build --example catalogue-gen
//! ```
//!
//! It reads `catalogue/overlay.yaml`, fetches DataForSEO's OpenAPI
//! specification at the commit the overlay pins, and writes
//! `catalogue/catalogue.json`. The same commit and overlay always give the
//! same bytes.
//!
//! Options:
//!
//! - `--spec <file>` builds from a local copy of the specification instead of
//!   fetching it.
//! - `--check` writes nothing, and fails when `catalogue/catalogue.json` is not
//!   what the specification and the overlay give.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dataforseo_client::catalogue::build::{self, Overlay};
use dataforseo_client::catalogue::{Catalogue, family_name};

const USAGE: &str = "usage: catalogue-gen [--spec <file>] [--check]";

struct Options {
    /// A local copy of the specification to build from.
    specification: Option<PathBuf>,
    /// Compare with the catalogue on disk instead of writing it.
    check: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("error: {problem}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let options = options(std::env::args().skip(1))?;
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("catalogue");
    let catalogue_path = directory.join("catalogue.json");

    let overlay = Overlay::parse(&read(&directory.join("overlay.yaml"))?)
        .map_err(|error| error.to_string())?;
    let specification = match &options.specification {
        Some(path) => read(path)?,
        None => {
            eprintln!("fetching {}", overlay.specification.url());
            build::fetch(&overlay.specification)
                .await
                .map_err(|error| error.to_string())?
        }
    };
    let catalogue = build::build(&specification, &overlay).map_err(|error| error.to_string())?;
    let json = catalogue.to_json();
    report(&catalogue, json.len());

    if options.check {
        if read(&catalogue_path)? != json {
            return Err(format!(
                "{} is out of date: run the generator without --check",
                catalogue_path.display()
            ));
        }
        eprintln!("{} is up to date", catalogue_path.display());
    } else {
        std::fs::write(&catalogue_path, json)
            .map_err(|error| format!("cannot write {}: {error}", catalogue_path.display()))?;
        eprintln!("wrote {}", catalogue_path.display());
    }
    Ok(())
}

fn options(mut arguments: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options {
        specification: None,
        check: false,
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--check" => options.check = true,
            "--spec" => {
                let path = arguments
                    .next()
                    .ok_or_else(|| format!("--spec needs a file\n{USAGE}"))?;
                options.specification = Some(PathBuf::from(path));
            }
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    Ok(options)
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))
}

/// Prints what was built, so a maintainer sees at a glance what a new
/// specification commit changed.
fn report(catalogue: &Catalogue, bytes: usize) {
    let specification = catalogue.specification();
    eprintln!(
        "specification {} at {} ({})",
        specification.repository, specification.commit, specification.committed
    );

    // Per family: endpoints from the specification, then from the overlay.
    let mut families: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for endpoint in catalogue.endpoints() {
        let counts = families.entry(endpoint.family()).or_default();
        if endpoint.is_overlay() {
            counts.1 += 1;
        } else {
            counts.0 += 1;
        }
    }
    for (family, (specified, added)) in &families {
        eprintln!("  {:<18} {specified:>4} + {added}", family_name(family));
    }
    let (specified, added) = families.values().fold((0, 0), |total, counts| {
        (total.0 + counts.0, total.1 + counts.1)
    });
    eprintln!(
        "{specified} endpoints from the specification, {added} from the overlay, {bytes} bytes"
    );
}
