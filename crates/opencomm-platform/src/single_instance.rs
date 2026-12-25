//! One running app per user and home folder.

use opencomm_core::paths::AppPaths;
use std::{
    fs::{File, OpenOptions, Permissions, TryLockError},
    io,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
};

pub enum Instance {
    /// This process is the app.
    Primary(Primary),
    /// Another process is the app. Send it `Request::LaunchApp` with `opencomm_control::Client`, then
    /// exit.
    AlreadyRunning,
}

/// Keep it for the life of the app. Dropping it deletes the socket and frees the lock. The system
/// frees the lock after a crash too.
pub struct Primary {
    /// For `AgentServer::spawn`. `None` when the socket path is too long or cannot be used; the
    /// reason was logged.
    pub listener: Option<UnixListener>,
    /// Why `listener` is `None`. The caller logs it again after the log file is open, and passes it
    /// on to the controller as `ProblemKind::Socket`.
    pub socket_error: Option<String>,
    socket: Option<PathBuf>,
    // Fields are dropped after `Drop::drop`, so the socket is deleted while the lock is still held.
    _lock: File,
}

impl Drop for Primary {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket
            && let Err(error) = std::fs::remove_file(socket)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!("cannot delete {}: {error}", socket.display());
        }
    }
}

/// Locks `AppPaths::lock_file`, deletes a stale socket and creates a new one with mode 0600.
/// `AppPaths::create` must have run before.
pub fn acquire(paths: &AppPaths) -> io::Result<Instance> {
    let lock_file = paths.lock_file();
    let context = |error: io::Error| {
        io::Error::new(error.kind(), format!("{}: {error}", lock_file.display()))
    };
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_file)
        .map_err(context)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(Instance::AlreadyRunning),
        Err(TryLockError::Error(error)) => return Err(context(error)),
    }

    let bound = paths
        .socket_file()
        .map_err(io::Error::other)
        .and_then(|socket| match bind(&socket) {
            Ok(listener) => Ok((listener, socket)),
            Err(error) => Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", socket.display()),
            )),
        });
    let (listener, socket, socket_error) = match bound {
        Ok((listener, socket)) => (Some(listener), Some(socket), None),
        Err(error) => {
            tracing::error!("no control socket, so the command line cannot reach the app: {error}");
            (None, None, Some(error.to_string()))
        }
    };
    Ok(Instance::Primary(Primary {
        listener,
        socket_error,
        socket,
        _lock: lock,
    }))
}

/// Only for the holder of the lock: that proves that a socket file left on disk is stale.
fn bind(socket: &Path) -> io::Result<UnixListener> {
    match std::fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, Permissions::from_mode(0o600))?;
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
    };

    fn home() -> (tempfile::TempDir, AppPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path());
        paths.create().unwrap();
        (dir, paths)
    }

    fn primary(paths: &AppPaths) -> Primary {
        match acquire(paths).unwrap() {
            Instance::Primary(primary) => primary,
            Instance::AlreadyRunning => panic!("the lock is taken"),
        }
    }

    #[test]
    fn a_second_instance_reaches_the_first() {
        let (_dir, paths) = home();
        let first = primary(&paths);
        assert!(matches!(acquire(&paths).unwrap(), Instance::AlreadyRunning));

        // The failed attempt must not have touched the socket of the first one.
        let socket = paths.socket_file().unwrap();
        let mode = std::fs::metadata(&socket).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let mut client = UnixStream::connect(&socket).unwrap();
        client.write_all(b"raise").unwrap();
        drop(client);
        let (mut server, _) = first.listener.as_ref().unwrap().accept().unwrap();
        let mut received = String::new();
        server.read_to_string(&mut received).unwrap();
        assert_eq!(received, "raise");

        drop(first);
        assert!(!socket.exists());
        primary(&paths);
    }

    #[test]
    fn files_left_by_a_crash_are_taken_over() {
        let (_dir, paths) = home();
        std::fs::write(paths.lock_file(), "4711").unwrap();
        let socket = paths.socket_file().unwrap();
        // Dropping a listener leaves its file behind, like a crash does.
        drop(UnixListener::bind(&socket).unwrap());
        assert!(UnixStream::connect(&socket).is_err());

        let _primary = primary(&paths);
        assert!(UnixStream::connect(&socket).is_ok());
    }

    #[test]
    fn the_listener_can_be_moved_to_the_server() {
        let (_dir, paths) = home();
        let mut first = primary(&paths);
        let listener = first.listener.take().unwrap();
        assert!(matches!(acquire(&paths).unwrap(), Instance::AlreadyRunning));
        drop(first);
        drop(listener);
        assert!(!paths.socket_file().unwrap().exists());
    }

    #[test]
    fn the_app_runs_without_a_socket_when_the_path_is_too_long() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(&dir.path().join("x".repeat(100)));
        paths.create().unwrap();
        let primary = primary(&paths);
        assert!(primary.listener.is_none());
        assert!(primary.socket_error.is_some());
    }

    #[test]
    fn the_reason_for_a_missing_socket_is_returned() {
        let (_dir, paths) = home();
        assert_eq!(primary(&paths).socket_error, None);

        // A folder in the place of the socket can neither be deleted as a file nor bound.
        let socket = paths.socket_file().unwrap();
        std::fs::create_dir(&socket).unwrap();
        let primary = primary(&paths);
        assert!(primary.listener.is_none());
        let error = primary.socket_error.as_deref().unwrap();
        assert!(error.contains(&socket.display().to_string()), "{error}");
        drop(primary);
        assert!(socket.is_dir());
    }

    #[test]
    fn a_missing_folder_is_an_error_with_the_path() {
        let paths = AppPaths::under(Path::new("/nonexistent-opencomm"));
        let Err(error) = acquire(&paths) else {
            panic!("no error")
        };
        assert!(error.to_string().contains("app.lock"), "{error}");
    }
}
