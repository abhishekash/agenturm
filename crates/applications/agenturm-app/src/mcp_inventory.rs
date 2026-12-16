//! Display-only names from explicitly selected local MCP configuration files.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod local;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod toml;

use agenturm_ui::McpInventory;

use crate::discovery::SourceAuthority;

pub(super) fn configured(authority: Option<&SourceAuthority>) -> Option<McpInventory> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return local::configured(authority);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = authority;
        None
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::valid_name;

    #[test]
    fn server_names_stay_bounded_identifier_text() {
        for valid in ["codex", "github-server", "server.one", "a_b"] {
            assert!(valid_name(valid), "{valid}");
        }
        for invalid in [
            "",
            "space name",
            "../escape",
            "slash/name",
            "semi;colon",
            "é",
        ] {
            assert!(!valid_name(invalid), "{invalid}");
        }
        assert!(!valid_name(&"a".repeat(129)));
        assert!(valid_name(&"a".repeat(128)));
    }
}
