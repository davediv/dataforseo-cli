# dataforseo-client

The DataForSEO v3 HTTP client behind [`dataforseo-cli`](https://crates.io/crates/dataforseo-cli) and its `dfs` binary.

## This crate is internal

- **Internal to `dataforseo-cli`.** It is published only because crates.io refuses a package that depends on an unpublished crate, so the CLI could not be installed with `cargo install` otherwise.
- **Unsupported.** Issues and requests about using this crate on its own are not handled. Only the CLI is supported.
- **No stability promise.** Any release, including a patch release, may change or remove anything in it. Its version follows the CLI's and says nothing about this crate's API.

To use DataForSEO from the command line, install `dataforseo-cli`. To use it from Rust, do not depend on this crate.

## Licence

Licensed under either of the [Apache License, Version 2.0](https://www.apache.org/licenses/LICENSE-2.0) or the [MIT licence](https://opensource.org/licenses/MIT), at your option.
