//! Client of the Unix socket, for the command line, the MCP bridge and a second app start.

use opencomm_core::{
    api::{ApiResult, Request},
    paths::AppPaths,
};
use std::time::Duration;

pub struct Client {
    _private: (),
}

impl Client {
    /// `app_not_running` when nothing listens on the socket.
    pub fn connect(_paths: &AppPaths) -> Result<Self, opencomm_core::api::ApiError> {
        unimplemented!("opencomm-control, phase 2")
    }

    /// Blocks for at most `timeout`.
    pub fn call(&mut self, _request: &Request, _timeout: Duration) -> ApiResult {
        unimplemented!("opencomm-control, phase 2")
    }
}
