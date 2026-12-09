// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Localhost guards (`LocalHTTPServer.swift` parity): `Host` allowlist against
//! DNS rebinding, constant-time bearer comparison, and the `0600` token file.

use crate::types::BridgeError;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Allows absent/empty `Host`, or `127.0.0.1`, `localhost`, `[::1]` with an optional numeric port.
pub fn is_allowed_host_header(raw: Option<&str>) -> bool {
    let Some(raw) = raw.map(str::trim).filter(|h| !h.is_empty()) else {
        return true;
    };
    let lower = raw.to_ascii_lowercase();
    let valid_port = |p: &str| p.parse::<u16>().is_ok();
    if let Some(rest) = lower.strip_prefix("[::1]") {
        return rest.is_empty() || rest.strip_prefix(':').is_some_and(valid_port);
    }
    let (host, port) = match lower.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (lower.as_str(), None),
    };
    port.is_none_or(valid_port) && (host == "127.0.0.1" || host == "localhost")
}

/// Constant-time `Authorization: Bearer <token>` check (no early return on mismatch).
pub fn is_valid_bearer_header(header: Option<&str>, expected: &str) -> bool {
    let Some(candidate) = header.and_then(|h| h.strip_prefix("Bearer ")) else {
        return false;
    };
    let (candidate, expected) = (candidate.as_bytes(), expected.as_bytes());
    if expected.is_empty() {
        return false;
    }
    let mut diff = candidate.len() ^ expected.len();
    for index in 0..candidate.len().max(expected.len()) {
        let lhs = candidate.get(index).copied().unwrap_or(0);
        let rhs = expected.get(index).copied().unwrap_or(0);
        diff |= usize::from(lhs ^ rhs);
    }
    diff == 0
}

/// `--token-file`, else `$XDG_CONFIG_HOME/openrayneo/token`, else `$HOME/.config/openrayneo/token`.
pub fn resolve_token_path(
    token_file: Option<&Path>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Result<PathBuf, BridgeError> {
    if let Some(path) = token_file {
        return Ok(path.to_path_buf());
    }
    let base = match (xdg_config_home.filter(|v| !v.is_empty()), home.filter(|v| !v.is_empty())) {
        (Some(xdg), _) => PathBuf::from(xdg),
        (None, Some(home)) => Path::new(home).join(".config"),
        (None, None) => {
            return Err(BridgeError::internal("neither XDG_CONFIG_HOME nor HOME is set"))
        }
    };
    Ok(base.join("openrayneo").join("token"))
}

enum ExistingToken {
    Present(String),
    Empty,
    Missing,
}

struct RemoveOnDrop(Option<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn token_io_err(path: &Path, err: std::io::Error) -> BridgeError {
    BridgeError::internal(format!("token {}: {err}", path.display()))
}

fn ensure_private_parent(path: &Path, tighten_existing_dir: bool) -> Result<(), BridgeError> {
    let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(());
    };
    let mut created_dir = false;
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(BridgeError::internal(format!(
                    "token dir {}: refusing symlink",
                    dir.display()
                )));
            }
            if !meta.is_dir() {
                return Err(BridgeError::internal(format!(
                    "token dir {}: not a directory",
                    dir.display()
                )));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|err| token_io_err(dir, err))?;
            created_dir = true;
        }
        Err(e) => return Err(token_io_err(dir, e)),
    }
    let meta = fs::symlink_metadata(dir).map_err(|e| token_io_err(dir, e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(BridgeError::internal(format!(
            "token dir {}: refusing non-directory or symlink",
            dir.display()
        )));
    }
    // Enforce 0700 on newly created dirs or the default openrayneo config dir,
    // without mutating an existing shared directory passed via --token-file.
    let euid = unsafe { libc::geteuid() };
    if (created_dir || tighten_existing_dir)
        && meta.uid() == euid
        && (meta.permissions().mode() & 0o077) != 0
    {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| token_io_err(dir, e))?;
    }
    Ok(())
}

fn reject_symlink_or_non_file(path: &Path) -> Result<bool, BridgeError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(BridgeError::internal(format!(
                    "token {}: refusing symlink",
                    path.display()
                )));
            }
            if !meta.file_type().is_file() {
                return Err(BridgeError::internal(format!(
                    "token {}: not a regular file",
                    path.display()
                )));
            }
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(token_io_err(path, e)),
    }
}

fn read_existing_token(path: &Path) -> Result<ExistingToken, BridgeError> {
    if !reject_symlink_or_non_file(path)? {
        return Ok(ExistingToken::Missing);
    }
    let mut file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(ExistingToken::Missing),
        Err(e) => return Err(token_io_err(path, e)),
    };
    let meta = file.metadata().map_err(|e| token_io_err(path, e))?;
    if !meta.file_type().is_file() {
        return Err(BridgeError::internal(format!(
            "token {}: not a regular file",
            path.display()
        )));
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|e| token_io_err(path, e))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(ExistingToken::Empty);
    }
    if (meta.permissions().mode() & 0o077) != 0 {
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| token_io_err(path, e))?;
    }
    Ok(ExistingToken::Present(trimmed.to_string()))
}

fn write_temp_token(path: &Path, token: &str) -> Result<PathBuf, BridgeError> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("token");
    let tmp = dir.join(format!(".{stem}.tmp.{}", uuid::Uuid::new_v4()));
    let mut guard = RemoveOnDrop(Some(tmp.clone()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| token_io_err(&tmp, e))?;
    let mode = file.metadata().map_err(|e| token_io_err(&tmp, e))?.permissions().mode();
    if (mode & 0o777) != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| token_io_err(&tmp, e))?;
    }
    file.write_all(format!("{token}\n").as_bytes())
        .map_err(|e| token_io_err(&tmp, e))?;
    file.sync_all().map_err(|e| token_io_err(&tmp, e))?;
    guard.0 = None;
    Ok(tmp)
}

/// Loads the bearer token, creating a 32-byte hex token (`0600`, dir `0700`) if absent or empty.
pub fn load_or_create_token(token_file: Option<&Path>) -> Result<String, BridgeError> {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    load_or_create_token_in(token_file, xdg.as_deref(), home.as_deref())
}

fn load_or_create_token_in(
    token_file: Option<&Path>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Result<String, BridgeError> {
    let path = resolve_token_path(token_file, xdg_config_home, home)?;
    ensure_private_parent(&path, token_file.is_none())?;

    for _ in 0..4 {
        let existed_empty = match read_existing_token(&path)? {
            ExistingToken::Present(token) => return Ok(token),
            ExistingToken::Empty => true,
            ExistingToken::Missing => false,
        };
        let token = hex::encode(rand::random::<[u8; 32]>());
        let tmp = write_temp_token(&path, &token)?;
        let mut cleanup = RemoveOnDrop(Some(tmp.clone()));
        if existed_empty {
            let _ = reject_symlink_or_non_file(&path)?;
            fs::rename(&tmp, &path).map_err(|e| token_io_err(&path, e))?;
            cleanup.0 = None;
            return Ok(token);
        }
        match fs::hard_link(&tmp, &path) {
            Ok(()) => return Ok(token),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                drop(cleanup);
                continue;
            }
            Err(e) => return Err(token_io_err(&path, e)),
        }
    }
    Err(BridgeError::internal(format!(
        "token {}: could not converge after concurrent updates",
        path.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::{Arc, Barrier};

    fn scratch_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("openrayneo-{tag}-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn host_header_allowlist_blocks_dns_rebinding() {
        for ok in [None, Some(""), Some("127.0.0.1"), Some("127.0.0.1:8765"), Some("LOCALHOST:1")] {
            assert!(is_allowed_host_header(ok), "{ok:?}");
        }
        for ok in [Some("localhost"), Some("[::1]"), Some("[::1]:8765"), Some(" localhost:8765 ")] {
            assert!(is_allowed_host_header(ok), "{ok:?}");
        }
        for bad in ["evil.com", "127.0.0.1.evil.com", "localhost:abc", "localhost:70000"] {
            assert!(!is_allowed_host_header(Some(bad)), "{bad}");
        }
        for bad in ["[::1]x", "[::1]:", "[::2]", "0.0.0.0:8765", "localhost.:80", "127.0.0.1:1:2"] {
            assert!(!is_allowed_host_header(Some(bad)), "{bad}");
        }
    }

    #[test]
    fn bearer_compare_is_exact_and_constant_time_shaped() {
        assert!(is_valid_bearer_header(Some("Bearer abc123"), "abc123"));
        for bad in [
            "Bearer abc12",
            "Bearer abc1234",
            "Bearer abd123",
            "bearer abc123",
            "abc123",
            "Bearer ",
        ] {
            assert!(!is_valid_bearer_header(Some(bad), "abc123"), "{bad}");
        }
        assert!(!is_valid_bearer_header(None, "abc123"));
        assert!(!is_valid_bearer_header(Some("Bearer "), ""), "empty expected token never matches");
    }

    #[test]
    fn token_path_resolution_prefers_flag_then_xdg_then_home() {
        let flag = Path::new("/tmp/x/token");
        assert_eq!(resolve_token_path(Some(flag), Some("/x"), Some("/h")).unwrap(), flag);
        assert_eq!(
            resolve_token_path(None, Some("/xdg"), Some("/h")).unwrap(),
            Path::new("/xdg/openrayneo/token")
        );
        assert_eq!(
            resolve_token_path(None, Some(""), Some("/h")).unwrap(),
            Path::new("/h/.config/openrayneo/token")
        );
        assert_eq!(resolve_token_path(None, None, None).unwrap_err().status, 500);
    }

    #[test]
    fn token_file_created_0600_in_0700_dir_and_reused() {
        let root = scratch_dir("token");
        let path = root.join("nested").join("token");
        let token = load_or_create_token(Some(&path)).unwrap();
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let dir_mode = fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
        assert_eq!((file_mode, dir_mode), (0o600, 0o700));
        assert_eq!(load_or_create_token(Some(&path)).unwrap(), token);
        fs::write(&path, "  custom-token \n").unwrap();
        assert_eq!(load_or_create_token(Some(&path)).unwrap(), "custom-token");
        fs::write(&path, "").unwrap();
        assert_ne!(load_or_create_token(Some(&path)).unwrap(), token);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn token_tightens_loose_0644_file_and_0755_dir_and_replaces_empty_0644() {
        let root = scratch_dir("perms");
        // Default openrayneo config dir: tightens existing 0755 dir -> 0700 and file -> 0600.
        let default_dir = root.join("xdg").join("openrayneo");
        fs::create_dir_all(&default_dir).unwrap();
        fs::set_permissions(&default_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let default_path = default_dir.join("token");
        fs::write(&default_path, "default-secret\n").unwrap();
        fs::set_permissions(&default_path, fs::Permissions::from_mode(0o644)).unwrap();

        let loaded_default =
            load_or_create_token_in(None, Some(root.join("xdg").to_str().unwrap()), None).unwrap();
        assert_eq!(loaded_default, "default-secret");
        assert_eq!(fs::metadata(&default_dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&default_path).unwrap().permissions().mode() & 0o777, 0o600);

        // Explicit --token-file in existing 0755 shared dir: keeps dir 0755, tightens file -> 0600.
        let shared = root.join("shared");
        fs::create_dir_all(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        let path = shared.join("token");
        fs::write(&path, "existing-secret\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let loaded = load_or_create_token(Some(&path)).unwrap();
        assert_eq!(loaded, "existing-secret");
        assert_eq!(fs::metadata(&shared).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

        // Empty 0644 file must be atomically replaced with a fresh 0600 token file.
        fs::write(&path, "   \n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let created = load_or_create_token(Some(&path)).unwrap();
        assert_eq!(created.len(), 64);
        assert!(created.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn token_rejects_symlinks() {
        let root = scratch_dir("symlink");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("real");
        fs::write(&target, "secret\n").unwrap();
        let link = root.join("token-link");
        symlink(&target, &link).unwrap();
        let err = load_or_create_token(Some(&link)).unwrap_err();
        assert!(err.message.contains("symlink"), "unexpected error: {}", err.message);

        let dir_link = root.join("dir-link");
        symlink(&root, &dir_link).unwrap();
        let err = load_or_create_token(Some(&dir_link.join("token"))).unwrap_err();
        assert!(err.message.contains("symlink"), "unexpected error: {}", err.message);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_load_or_create_converges_on_single_0600_token() {
        let root = scratch_dir("race");
        let path = Arc::new(root.join("cfg").join("token"));
        let workers = 16usize;
        let barrier = Arc::new(Barrier::new(workers));
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    load_or_create_token(Some(&path)).unwrap()
                })
            })
            .collect();
        let tokens: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let first = &tokens[0];
        assert_eq!(first.len(), 64);
        assert!(tokens.iter().all(|t| t == first), "all threads must observe identical token");
        assert_eq!(fs::metadata(&*path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        let entries: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temporary token files may remain");
        let _ = fs::remove_dir_all(&root);
    }
}
