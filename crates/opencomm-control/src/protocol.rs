//! What goes through the Unix socket: one JSON line for each request and one for each answer.
//! A connection can carry any number of requests, one after the other.

use opencomm_core::api::{ApiError, ApiResult, ErrorCode, MAX_WAIT_S, Request, Response};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const MAX_REQUEST_BYTES: u64 = 4 << 20;
pub const MAX_ANSWER_BYTES: u64 = 64 << 20;

/// Who asks. `mcp.access` restricts agents, not the command line. This guards against mistakes of
/// an agent; a program of the same user can always edit the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Cli,
    Mcp,
}

#[derive(Serialize, Deserialize)]
pub struct Call {
    pub client: Origin,
    pub request: Request,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Ok(Response),
    Err(ApiError),
}

impl From<ApiResult> for Answer {
    fn from(result: ApiResult) -> Self {
        match result {
            Ok(response) => Self::Ok(response),
            Err(error) => Self::Err(error),
        }
    }
}

pub fn encode(value: &impl Serialize) -> Result<Vec<u8>, ApiError> {
    let mut line =
        serde_json::to_vec(value).map_err(|e| ApiError::new(ErrorCode::Internal, e.to_string()))?;
    line.push(b'\n');
    Ok(line)
}

pub fn decode_call(line: &[u8]) -> Result<Call, ApiError> {
    serde_json::from_slice(line).map_err(|e| {
        ApiError::new(
            ErrorCode::BadRequest,
            format!("request not understood: {e}"),
        )
        .hint("the command line and the app must have the same version: restart both")
    })
}

pub fn decode_answer(line: &[u8]) -> ApiResult {
    if line.is_empty() {
        return Err(ApiError::new(
            ErrorCode::AppNotRunning,
            "the app closed the connection without an answer",
        ));
    }
    match serde_json::from_slice(line) {
        Ok(Answer::Ok(response)) => Ok(response),
        Ok(Answer::Err(error)) => Err(error),
        Err(e) => Err(
            ApiError::new(ErrorCode::Internal, format!("answer not understood: {e}"))
                .hint("the command line and the app must have the same version: restart both"),
        ),
    }
}

/// For the first request on a connection. Shorter than the time that the command line waits for an
/// answer, so that clients that connect and say nothing cannot lock it out.
pub const FIRST_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// For each later request.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a client waits, always longer than the app needs to report its own timeout.
pub fn client_timeout(request: &Request) -> Duration {
    let wait = match request {
        Request::WaitForMessages(query) => query.timeout_s.unwrap_or(MAX_WAIT_S).min(MAX_WAIT_S),
        _ => 0,
    };
    crate::controller::REQUEST_TIMEOUT + Duration::from_secs(u64::from(wait) + 5)
}

/// What an agent may never ask for, and what `mcp.access` forbids.
pub fn read_only(
    origin: Origin,
    request: &Request,
    config: &opencomm_core::config::Config,
) -> Result<(), ApiError> {
    use opencomm_core::config::McpAccess;
    let replaces_file = match request {
        Request::RestoreConfigFile => true,
        // Whatever the patch says, and also when the file is valid: the answer must not depend on when
        // the person saves the next mistake.
        Request::UpdateConfig(update) => update.replace_invalid_file,
        _ => false,
    };
    // A person may be in the middle of an edit, perhaps the one that locks the agents out.
    if origin == Origin::Mcp && replaces_file {
        return Err(ApiError::new(
            ErrorCode::ReadOnly,
            "agents cannot write over a broken config.toml with the running settings; nothing was changed",
        )
        .hint("ask the user to correct the lines in config_issues of get_status, or to restore the settings in use with the button in the window or with \"opencomm config restore\". For a change of a valid file, leave replace_invalid_file out"));
    }
    if origin == Origin::Mcp && request.is_mutating() && config.mcp.access == McpAccess::ReadOnly {
        return Err(ApiError::new(
            ErrorCode::ReadOnly,
            "agents have read-only access (mcp.access is \"read_only\")",
        )
        .hint(
            "ask the user to change it in config.toml or with: opencomm config set mcp.access full",
        ));
    }
    Ok(())
}

/// The limits of the agent server belong to the user: an agent that could change them could also
/// lift them. `change` comes from a dry run.
pub fn agent_settings(
    origin: Origin,
    change: &opencomm_core::config::ConfigChange,
) -> Result<(), ApiError> {
    let changed = change.changed.iter().map(String::as_str);
    let refused: Vec<&str> = changed
        .filter(|path| !opencomm_core::config::agent_may_change(path))
        .collect();
    if origin == Origin::Cli || refused.is_empty() {
        return Ok(());
    }
    let first = refused.first().copied().unwrap_or("mcp.access");
    Err(ApiError::new(
        ErrorCode::ReadOnly,
        format!("agents cannot change {}; nothing was changed", refused.join(", ")),
    )
    .hint(format!(
        "ask the user to change it in the settings of the app or with: opencomm config set {first} VALUE"
    )))
}
