//! Where OpenComm keeps its files.
//!
//! | | macOS | Linux |
//! |---|---|---|
//! | config | `~/Library/Application Support/OpenComm` | `$XDG_CONFIG_HOME/opencomm` |
//! | models, sessions, clips, logs | the same folder | `$XDG_DATA_HOME/opencomm` |
//! | run (lock file, control socket) | `run` in the same folder | `$XDG_RUNTIME_DIR/opencomm`, else `run` in the data folder |
//!
//! `OPENCOMM_HOME` replaces all of them with one folder. Tests and agents should use it.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

/// Environment variable that puts every file under one folder.
pub const HOME_ENV: &str = "OPENCOMM_HOME";

/// `sockaddr_un.sun_path` holds 104 bytes on macOS (108 on Linux), the final NUL included. The
/// smaller limit applies everywhere so that a path that works on Linux also works on a Mac.
pub const MAX_SOCKET_PATH_BYTES: usize = 103;

#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    #[error("the home folder of this user is unknown; set {HOME_ENV} to a folder")]
    NoHome,
    #[error("cannot resolve {HOME_ENV}: {0}")]
    BadHome(#[source] io::Error),
    #[error(
        "the control socket path has {len} bytes and the limit is {MAX_SOCKET_PATH_BYTES}: {}",
        path.display()
    )]
    SocketPathTooLong { path: PathBuf, len: usize },
}

/// All locations, absolute. Nothing is created until [`AppPaths::create`] is called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    /// Folder of `config.toml` and the files beside it.
    pub config_dir: PathBuf,
    pub models: PathBuf,
    /// One `<session id>.jsonl` per session, plus the other formats and the exports.
    pub sessions: PathBuf,
    /// `<session id>/<message id>.wav`, when `logging.save_audio_clips` is on.
    pub clips: PathBuf,
    /// Diagnostic logs of the app itself.
    pub logs: PathBuf,
    /// Lock file and control socket. Mode 0700.
    pub run: PathBuf,
}

impl AppPaths {
    /// `OPENCOMM_HOME` when it is set and not empty, otherwise the platform folders.
    pub fn discover() -> Result<Self, PathsError> {
        Self::resolve(std::env::var_os(HOME_ENV))
    }

    fn resolve(home: Option<OsString>) -> Result<Self, PathsError> {
        if let Some(home) = home.filter(|h| !h.is_empty()) {
            // A relative path would change its meaning with the working directory of each client.
            let home = std::path::absolute(home).map_err(PathsError::BadHome)?;
            return Ok(Self::under(&home));
        }
        if cfg!(target_os = "macos") {
            let base = dirs::data_dir().ok_or(PathsError::NoHome)?;
            return Ok(Self::under(&base.join("OpenComm")));
        }
        let config = dirs::config_dir().ok_or(PathsError::NoHome)?;
        let data = dirs::data_dir().ok_or(PathsError::NoHome)?;
        let mut paths = Self::under(&data.join("opencomm"));
        paths.config_dir = config.join("opencomm");
        if let Some(runtime) = dirs::runtime_dir() {
            paths.run = runtime.join("opencomm");
        }
        Ok(paths)
    }

    /// Everything under one folder.
    pub fn under(home: &Path) -> Self {
        Self {
            config_dir: home.to_path_buf(),
            models: home.join("models"),
            sessions: home.join("sessions"),
            clips: home.join("clips"),
            logs: home.join("logs"),
            run: home.join("run"),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// Copy of the last `config.toml` that was valid.
    pub fn last_good_config_file(&self) -> PathBuf {
        self.config_dir.join("config.last-good.toml")
    }

    /// Beginning of the names of the copies that are made before a change. The UTC time follows:
    /// `config.toml.bak-20261225-093000-123`. A copy made before a change that touched neither the
    /// channels, the keywords, the vocabulary nor the input device ends in `-minor`. The two groups are
    /// cleaned up separately, see [`ConfigStore`](crate::config::ConfigStore). `ConfigChange::backup`
    /// has the name of a copy.
    pub fn backup_config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml.bak")
    }

    /// JSON Schema of the configuration, rewritten at each start for editors.
    pub fn config_schema_file(&self) -> PathBuf {
        self.config_dir.join("config.schema.json")
    }

    /// Bearer token of the MCP HTTP endpoint. Mode 0600. Never part of `config.toml`.
    pub fn mcp_token_file(&self) -> PathBuf {
        self.config_dir.join("mcp-token")
    }

    /// Held locked for the life of the app. Only the holder may delete and recreate the socket.
    pub fn lock_file(&self) -> PathBuf {
        self.run.join("app.lock")
    }

    /// Path of the control socket, checked against the platform limit. When this fails, the app
    /// must keep running without the socket and show the problem.
    pub fn socket_file(&self) -> Result<PathBuf, PathsError> {
        let path = self.run.join("control.sock");
        let len = path.as_os_str().as_encoded_bytes().len();
        if len > MAX_SOCKET_PATH_BYTES {
            return Err(PathsError::SocketPathTooLong { path, len });
        }
        Ok(path)
    }

    /// Creates all folders. The config and run folders are made private to the user, because they
    /// hold the token and the socket.
    ///
    /// Without the folders for sessions, clips and logs the app still works, so they give no error
    /// here: messages stay in memory, and the status names the problem.
    pub fn create(&self) -> io::Result<()> {
        let make = |dir: &PathBuf| {
            std::fs::create_dir_all(dir)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", dir.display())))
        };
        for dir in [&self.logs, &self.sessions, &self.clips] {
            if let Err(error) = make(dir) {
                tracing::error!("cannot create a folder: {error}");
            }
        }
        for dir in [&self.config_dir, &self.models, &self.run] {
            make(dir)?;
        }
        for dir in [&self.config_dir, &self.run] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", dir.display())))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn an_overridden_home_holds_everything() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().into())).unwrap();
        paths.create().unwrap();
        assert_eq!(paths.config_file(), dir.path().join("config.toml"));
        assert!(paths.sessions.is_dir());
        let mode = std::fs::metadata(&paths.run).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_relative_home_becomes_absolute_and_an_empty_one_is_ignored() {
        assert!(
            AppPaths::resolve(Some("some/dir".into()))
                .unwrap()
                .run
                .is_absolute()
        );
        if let Ok(paths) = AppPaths::resolve(Some("".into())) {
            assert!(paths.models.ends_with("models"));
            assert!(paths.models.parent().is_some_and(|p| p != Path::new("")));
        }
    }

    #[test]
    fn socket_paths_that_macos_cannot_bind_are_refused() {
        let long = AppPaths::under(Path::new(&format!("/{}", "x".repeat(100))));
        assert!(matches!(
            long.socket_file(),
            Err(PathsError::SocketPathTooLong { .. })
        ));
        let mac = "/Users/a-rather-long-account-name/Library/Application Support/OpenComm";
        assert!(AppPaths::under(Path::new(mac)).socket_file().is_ok());
    }
}
