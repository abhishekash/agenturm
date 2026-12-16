//! Portable owner-only bearer token file policy for the read-only client.
//!
//! The Linux broker producer token uses the same policy. Keeping this loader
//! with the portable client lets macOS authenticate without compiling the
//! Linux broker or trace receiver code.

use std::io::Read;

const INVALID: &str =
    "Bearer token file must be an owner-only regular file with 64 lowercase hex digits";
const MAX_TOKEN_FILE_BYTES: usize = 65;

#[derive(Clone)]
pub(super) struct ProducerToken(String);

impl ProducerToken {
    pub(super) fn from_file(path: &std::path::Path) -> Result<Self, String> {
        let token = read_private_token(path)?;
        let token = token.strip_suffix('\n').unwrap_or(&token);
        if token.len() != 64
            || !token
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(INVALID.into());
        }
        Ok(Self(token.to_owned()))
    }

    pub(super) fn bearer_header(&self) -> String {
        format!("Bearer {}", self.0)
    }
}

fn read_private_token(path: &std::path::Path) -> Result<String, String> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| INVALID)?;
    let metadata = file.metadata().map_err(|_| INVALID)?;
    // SAFETY: geteuid takes no arguments and has no memory preconditions.
    let owner = unsafe { libc::geteuid() };
    if !metadata.is_file() || metadata.uid() != owner || metadata.mode() & 0o077 != 0 {
        return Err(INVALID.into());
    }
    let mut token = String::new();
    file.take((MAX_TOKEN_FILE_BYTES + 1) as u64)
        .read_to_string(&mut token)
        .map_err(|_| INVALID)?;
    if token.len() > MAX_TOKEN_FILE_BYTES {
        return Err(INVALID.into());
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch() -> std::path::PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "agenturm-remote-token-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        root
    }

    #[test]
    fn token_file_requires_owner_only_regular_file_with_64_lowercase_hex_digits() {
        let root = scratch();
        let token = "a".repeat(64);
        let path = root.join("token");
        fs::write(&path, &token).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let parsed = ProducerToken::from_file(&path).unwrap();
        assert_eq!(parsed.bearer_header(), format!("Bearer {token}"));

        fs::write(&path, format!("{token}\n")).unwrap();
        assert!(ProducerToken::from_file(&path).is_ok());
        for content in [
            format!("{token}\n\n"),
            format!("{}\n", token.to_ascii_uppercase()),
            token[..63].to_owned(),
            format!("{token}0"),
            String::new(),
        ] {
            fs::write(&path, content).unwrap();
            assert!(ProducerToken::from_file(&path).is_err());
        }

        fs::write(&path, &token).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(ProducerToken::from_file(&path).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let link = root.join("link");
        symlink(&path, &link).unwrap();
        assert!(ProducerToken::from_file(&link).is_err());
        assert!(ProducerToken::from_file(&root).is_err());
        assert!(ProducerToken::from_file(&root.join("missing")).is_err());

        fs::remove_file(&link).unwrap();
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&root).unwrap();
    }
}
