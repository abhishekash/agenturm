//! Optional, trusted local setup contribution from a bundled harness.
//! A plan transforms file contents in memory. The application owns filesystem access.

pub type Edit = fn(Option<&str>, u16, bool) -> Result<Option<String>, &'static str>;
pub struct Harness {
    pub name: &'static str,
    pub executable: &'static str,
    pub root_env: &'static str,
    pub default_root: &'static str,
    pub detection_files: &'static [&'static str],
    pub setting: &'static str,
    pub qualified_version: &'static str,
    pub edit: Option<Edit>,
    pub unavailable: &'static str,
    /// Native resource service names and their session identity attribute.
    pub session_aliases: &'static [(&'static str, &'static str)],
    pub conflicting_env: &'static [&'static str],
}

// For a dedicated extension file, an exact match establishes ownership.
// A different file at the same location always belongs to the user.
pub fn extension(
    content: Option<&str>,
    body: String,
    enable: bool,
) -> Result<Option<String>, &'static str> {
    if content.is_some_and(|text| text != body) {
        return Err("Existing extension differs");
    }
    Ok(enable.then_some(body))
}

pub fn extension_script(hooks: &str, port: u16) -> String {
    format!(
        "{}\n{hooks}",
        include_str!("local-span.ts").replace("__PORT__", &port.to_string())
    )
}
