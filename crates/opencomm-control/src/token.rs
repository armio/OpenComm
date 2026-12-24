//! Bearer token of the MCP endpoint.

use opencomm_core::{config::atomic_write, paths::AppPaths};
use std::{fs, io, os::unix::fs::PermissionsExt};
use subtle::ConstantTimeEq;

const MIN_LENGTH: usize = 32;

pub fn load(paths: &AppPaths) -> Option<String> {
    let text = fs::read_to_string(paths.mcp_token_file()).ok()?;
    let token = text.trim();
    (token.len() >= MIN_LENGTH && token.bytes().all(|b| b.is_ascii_graphic()))
        .then(|| token.to_owned())
}

/// The file has mode 0600, also when a user copied or edited it.
pub fn load_or_create(paths: &AppPaths) -> io::Result<String> {
    let path = paths.mcp_token_file();
    if let Some(token) = load(paths) {
        let private = fs::Permissions::from_mode(0o600);
        if fs::metadata(&path)?.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(&path, private)?;
        }
        return Ok(token);
    }
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    atomic_write(&path, token.as_bytes())?;
    Ok(token)
}

/// Takes the same time for every wrong token of the same length.
pub fn matches(given: &str, token: &str) -> bool {
    given.as_bytes().ct_eq(token.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_created_once_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path());
        paths.create().unwrap();
        let token = load_or_create(&paths).unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(load_or_create(&paths).unwrap(), token);

        let file = paths.mcp_token_file();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        load_or_create(&paths).unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );

        fs::write(&file, "short").unwrap();
        let new = load_or_create(&paths).unwrap();
        assert!(!matches(&token, &new));
        assert!(matches(&new.clone(), &new));
    }
}
