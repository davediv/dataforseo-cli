//! `dfs account`: the balance and limits of the signed-in account, from DataForSEO's free
//! account endpoint.

use serde_json::{Map, Value};

use crate::commands::auth::USER_DATA;
use crate::credentials;
use crate::failure::Failure;
use crate::output;
use crate::shell::Shell;

/// Runs `dfs account`.
///
/// It prints the account's login, its balance and total deposited (in USD), and the rate
/// and cost limits the endpoint returns, as they come.
pub fn execute(shell: &mut Shell) -> Result<(), Failure> {
    let client = credentials::client(shell)?;
    let response = shell.block_on(client.get(USER_DATA))??.into_checked()?;
    let account = response
        .tasks()
        .first()
        .and_then(|task| task.result().get(0))
        .filter(|account| account.is_object())
        .ok_or_else(|| Failure::unexpected("the account endpoint returned no account data"))?;

    let mut record = Map::new();
    for (key, value) in [
        ("login", &account["login"]),
        ("balance", &account["money"]["balance"]),
        ("total_deposited", &account["money"]["total"]),
        ("rate_limits", &account["rates"]["limits"]),
        ("cost_limits", &account["money"]["limits"]),
    ] {
        record.insert(key.to_owned(), Value::clone(value));
    }
    output::record(shell, record)
}
