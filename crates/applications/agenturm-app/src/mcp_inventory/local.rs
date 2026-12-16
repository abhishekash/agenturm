use super::{toml, valid_name};
use crate::discovery::SourceAuthority;
use agenturm_ui::{ConfiguredMcpServer, McpInventory};
use rustix::fs::{Mode, OFlags, open, openat};
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_CONFIG: u64 = 256 * 1024;
const MAX_FILES: usize = 16;
const MAX_NAMES: usize = 256;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    sources: Vec<ConfigSource>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigSource {
    client: Client,
    scope: Scope,
    path: PathBuf,
}

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "snake_case")]
enum Client {
    Codex,
    Claude,
    Cursor,
    Gemini,
    Copilot,
    Opencode,
    Vscode,
}

impl Client {
    fn title(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Cursor => "Cursor",
            Self::Gemini => "Gemini CLI",
            Self::Copilot => "GitHub Copilot CLI",
            Self::Opencode => "OpenCode",
            Self::Vscode => "VS Code",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "snake_case")]
enum Scope {
    User,
    Project,
    System,
}

impl Scope {
    fn title(self) -> &'static str {
        match self {
            Self::User => "User",
            Self::Project => "Project",
            Self::System => "System",
        }
    }
}

pub(super) fn configured(authority: Option<&SourceAuthority>) -> Option<McpInventory> {
    if let Some(path) = std::env::var_os("AGENTURM_MCP_CONFIG") {
        return Some(configured_manifest(&PathBuf::from(path)));
    }
    configured_authority(authority?)
}

fn configured_manifest(path: &Path) -> McpInventory {
    let manifest = read_file(path, MAX_MANIFEST, Access::Manifest)
        .ok()
        .and_then(|raw| serde_json::from_str::<Manifest>(&raw).ok())
        .filter(|manifest| manifest.version == 1 && manifest.sources.len() <= MAX_FILES);
    manifest.map_or_else(
        || McpInventory {
            partial: true,
            ..McpInventory::default()
        },
        |manifest| read_sources(manifest.sources, false),
    )
}

fn configured_authority(authority: &SourceAuthority) -> Option<McpInventory> {
    let mut paths = Vec::new();
    if let Some(home) = &authority.codex_home {
        paths.push(ConfigSource {
            client: Client::Codex,
            scope: Scope::User,
            path: home.join("config.toml"),
        });
    }
    if let Some(claude) = authority
        .follow
        .as_ref()
        .and_then(|follow| follow.claude_root())
        .filter(|root| root.file_name().is_some_and(|name| name == "projects"))
        .and_then(Path::parent)
    {
        paths.push(ConfigSource {
            client: Client::Claude,
            scope: Scope::User,
            path: claude.join(".claude.json"),
        });
        if claude.file_name().is_some_and(|name| name == ".claude")
            && let Some(home) = claude.parent()
        {
            paths.push(ConfigSource {
                client: Client::Claude,
                scope: Scope::User,
                path: home.join(".claude.json"),
            });
        }
    }
    (!paths.is_empty()).then(|| read_sources(paths, true))
}

#[derive(Clone, Copy)]
enum Access {
    Manifest,
    Config(Scope),
}

fn read_file(path: &Path, maximum: u64, access: Access) -> io::Result<String> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid MCP configuration input",
        )
    };
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(invalid());
    }
    let directories = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = open("/", directories, Mode::empty())?;
    let mut parts = parts.peekable();
    let file = loop {
        let Some(Component::Normal(name)) = parts.next() else {
            return Err(invalid());
        };
        if parts.peek().is_none() {
            break File::from(openat(
                &directory,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )?);
        }
        directory = openat(&directory, name, directories, Mode::empty())?;
    };
    let before = file.metadata()?;
    // SAFETY: geteuid takes no arguments and has no memory preconditions.
    let uid = unsafe { libc::geteuid() };
    let owner_ok =
        before.uid() == uid || matches!(access, Access::Config(Scope::System)) && before.uid() == 0;
    let forbidden = match access {
        Access::Manifest => 0o077,
        Access::Config(_) => 0o022,
    };
    if !before.is_file()
        || !owner_ok
        || before.nlink() != 1
        || before.mode() & forbidden != 0
        || before.len() > maximum
    {
        return Err(invalid());
    }
    let mut raw = String::new();
    (&file).take(maximum + 1).read_to_string(&mut raw)?;
    let after = file.metadata()?;
    if raw.len() as u64 != before.len()
        || before.len() != after.len()
        || (
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
        ) != (
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec(),
        )
    {
        return Err(invalid());
    }
    Ok(raw)
}

type Names = BTreeMap<String, Option<bool>>;

fn read_sources(sources: Vec<ConfigSource>, optional: bool) -> McpInventory {
    let mut inventory = McpInventory::default();
    let mut declarations = BTreeMap::new();
    for source in sources {
        let raw = match read_file(&source.path, MAX_CONFIG, Access::Config(source.scope)) {
            Ok(raw) => raw,
            Err(error) if optional && error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                inventory.partial = true;
                continue;
            }
        };
        let extension = source
            .path
            .extension()
            .and_then(|extension| extension.to_str());
        let parsed = match (source.client, extension) {
            (Client::Codex, Some("toml")) => Some(toml::declarations(&raw)),
            (client, Some("json")) => json_names(&raw, client),
            (client, Some("jsonc")) => jsonc(&raw).and_then(|source| json_names(&source, client)),
            _ => None,
        };
        let (names, partial) = parsed.unwrap_or_else(|| (Names::new(), true));
        inventory.partial |= partial;
        for (name, enabled) in names {
            let key = (source.client, source.scope, name);
            if declarations.len() >= MAX_NAMES && !declarations.contains_key(&key) {
                inventory.partial = true;
                continue;
            }
            declarations
                .entry(key)
                .and_modify(|value| {
                    if *value != enabled {
                        *value = None;
                        inventory.partial = true;
                    }
                })
                .or_insert(enabled);
        }
    }
    inventory.servers = declarations
        .into_iter()
        .map(|((client, scope, name), enabled)| ConfiguredMcpServer {
            name,
            client: client.title().into(),
            scope: scope.title().into(),
            enabled,
        })
        .collect();
    inventory
}

#[derive(Deserialize)]
struct ServerMetadata {
    enabled: Option<bool>,
}

struct Object<'a>(BTreeMap<String, &'a RawValue>);

impl<'de> Deserialize<'de> for Object<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UniqueFields;

        impl<'de> Visitor<'de> for UniqueFields {
            type Value = Object<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("configuration object with distinct fields")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self::Value, A::Error> {
                let mut rows = BTreeMap::new();
                while let Some((name, raw)) = fields.next_entry::<String, &RawValue>()? {
                    if rows.insert(name, raw).is_some() {
                        return Err(de::Error::custom("duplicate configuration field"));
                    }
                }
                Ok(Object(rows))
            }
        }

        deserializer.deserialize_map(UniqueFields)
    }
}

fn json_names(raw: &str, client: Client) -> Option<(Names, bool)> {
    let Object(root) = serde_json::from_str(raw).ok()?;
    let field = match client {
        Client::Opencode => "mcp",
        Client::Vscode => "servers",
        _ => "mcpServers",
    };
    let Some(config) = root.get(field) else {
        return Some((Names::new(), false));
    };
    let Object(mut rows) = serde_json::from_str(config.get()).ok()?;
    if client == Client::Opencode
        && let Some(servers) = rows.get("servers")
    {
        rows = serde_json::from_str::<Object<'_>>(servers.get()).ok()?.0;
    }
    let mut names = Names::new();
    let mut partial = false;
    for (name, config) in rows {
        if !valid_name(&name) || !config.get().starts_with('{') || names.len() >= MAX_NAMES {
            partial = true;
            continue;
        }
        let enabled = match serde_json::from_str::<ServerMetadata>(config.get()) {
            Ok(row) => row.enabled,
            Err(_) => {
                partial = true;
                None
            }
        };
        names.insert(name, enabled);
    }
    Some((names, partial))
}

fn jsonc(raw: &str) -> Option<String> {
    let mut normalized = Vec::with_capacity(raw.len());
    let mut input = raw.bytes().peekable();
    let mut quoted = false;
    let mut comma = None;
    while let Some(byte) = input.next() {
        if quoted {
            normalized.push(byte);
            match byte {
                b'\"' => quoted = false,
                b'\\' => normalized.push(input.next()?),
                _ => {}
            }
            continue;
        }
        if byte == b'/' {
            match input.peek() {
                Some(b'/') => {
                    input.by_ref().find(|byte| *byte == b'\n');
                    normalized.push(b'\n');
                    continue;
                }
                Some(b'*') => {
                    input.next();
                    loop {
                        if input.next()? == b'*' && input.peek() == Some(&b'/') {
                            input.next();
                            break;
                        }
                    }
                    normalized.push(b' ');
                    continue;
                }
                _ => {}
            }
        }
        if !byte.is_ascii_whitespace() {
            if matches!(byte, b'}' | b']')
                && let Some(index) = comma
            {
                normalized[index] = b' ';
            }
            comma = (byte == b',').then_some(normalized.len());
        }
        quoted = byte == b'\"';
        normalized.push(byte);
    }
    String::from_utf8(normalized).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agenturm-mcp-inventory-{}-{}-{sequence}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
            ));
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn selected_configuration_returns_names_and_enabled_flags_only() {
        let temporary = Temp::new();
        let toml = temporary.0.join("config.toml");
        let claude = temporary.0.join(".mcp.json");
        let open = temporary.0.join("opencode.jsonc");
        fs::write(
            &toml,
            "[mcp_servers.shared]\ncommand = 'secret-program'\nenabled = false\n",
        )
        .unwrap();
        fs::write(&claude, r#"{"mcpServers":{"shared":{"url":"https://example.invalid/credential","headers":{"Authorization":"secret"}}}}"#).unwrap();
        fs::write(
            &open,
            r#"{
            // Supported OpenCode shape
            "mcp": { "servers": { "idle": {"url":"https://invalid.test/#secret",},},},
        }"#,
        )
        .unwrap();
        for input in [&toml, &claude, &open] {
            fs::set_permissions(input, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let inventory = read_sources(
            vec![
                ConfigSource {
                    client: Client::Codex,
                    scope: Scope::User,
                    path: toml,
                },
                ConfigSource {
                    client: Client::Claude,
                    scope: Scope::Project,
                    path: claude,
                },
                ConfigSource {
                    client: Client::Opencode,
                    scope: Scope::User,
                    path: open,
                },
            ],
            false,
        );
        assert!(
            !inventory.partial,
            "fixture inventory was partial: {inventory:?}"
        );
        assert_eq!(
            inventory.servers,
            vec![
                ConfiguredMcpServer {
                    name: "shared".into(),
                    client: "Codex".into(),
                    scope: "User".into(),
                    enabled: Some(false)
                },
                ConfiguredMcpServer {
                    name: "shared".into(),
                    client: "Claude Code".into(),
                    scope: "Project".into(),
                    enabled: None
                },
                ConfiguredMcpServer {
                    name: "idle".into(),
                    client: "OpenCode".into(),
                    scope: "User".into(),
                    enabled: None
                },
            ]
        );
        assert!(!format!("{inventory:?}").contains("secret"));
        assert!(
            json_names(
                r#"{"mcpServers":{"x":{},"x":{"enabled":false}}}"#,
                Client::Claude
            )
            .is_none()
        );
        let (names, partial) = json_names(
            r#"{"mcpServers":{"x":{"enabled": false, "enabled":true}}}"#,
            Client::Claude,
        )
        .unwrap();
        assert_eq!(names, Names::from([("x".into(), None)]));
        assert!(partial);
    }

    #[test]
    fn config_authority_denies_symlinks_and_loose_manifest_permissions() {
        let scratch = Temp::new();
        let target = scratch.0.join("actual.json");
        let link = scratch.0.join("link.json");
        fs::write(&target, r#"{"mcpServers":{"visible":{}}}"#).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, &link).unwrap();
        assert!(read_file(&target, MAX_CONFIG, Access::Config(Scope::User)).is_ok());
        assert!(read_file(&link, MAX_CONFIG, Access::Config(Scope::User)).is_err());
        assert!(read_file(&target, MAX_MANIFEST, Access::Manifest).is_err());
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_file(&target, MAX_MANIFEST, Access::Manifest).is_ok());
    }

    fn write_private(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn manifest_with_spaces_lists_only_metadata_and_never_runs_commands() {
        let temporary = Temp::new();
        let base = temporary.0.join("Agenturm MCP Config With Spaces");
        let codex = base.join("codex config/config.toml");
        let claude = base.join("claude config/.mcp.json");
        let opencode = base.join("opencode config/opencode.jsonc");
        let vscode = base.join("vscode config/mcp.json");
        let cursor = base.join("cursor config/cursor.json");
        let marker = base.join("d019-mcp-command-was-executed");
        write_private(
            &codex,
            format!(
                "[mcp_servers.\"codex-docs\"]\ncommand = \"/bin/sh\"\nargs = [\"-c\", \"printf executed > '{}'\"]\nenv = {{ API_TOKEN = \"SECRET_ENV_SENTINEL\" }}\nenabled = false\n",
                marker.display()
            )
            .as_bytes(),
        );
        write_private(
            &claude,
            br#"{"mcpServers":{"claude-docs":{"url":"https://user:SECRET_URL_SENTINEL@example.invalid/mcp","headers":{"Authorization":"Bearer SECRET_HEADER_SENTINEL"}}}}"#,
        );
        write_private(
            &opencode,
            b"{\n// Supported OpenCode shape\n\"mcp\": {\"servers\": {\"opencode-docs\": {\"command\": \"SECRET_OPENCODE_SENTINEL\", \"environment\": {\"TOKEN\": \"SECRET_ENV_SENTINEL\"}}}}\n}",
        );
        write_private(
            &vscode,
            br#"{"servers":{"vscode-docs":{"type":"stdio","command":"/bin/sh","args":["-c","SECRET_ARG_SENTINEL"],"env":{"KEY":"SECRET_VSCODE_SENTINEL"}},"vscode-disabled":{"enabled":false}}}"#,
        );
        write_private(
            &cursor,
            br#"{"mcpServers":{"cursor-docs":{"command":"SECRET_COMMAND_SENTINEL","args":["--token","SECRET_ARG_SENTINEL"]}}}"#,
        );
        let manifest_path = temporary.0.join("mcp manifest with spaces.json");
        let manifest = serde_json::json!({
            "version": 1,
            "sources": [
                {"client": "codex", "scope": "user", "path": codex},
                {"client": "claude", "scope": "user", "path": claude},
                {"client": "cursor", "scope": "system", "path": cursor},
                {"client": "opencode", "scope": "user", "path": opencode},
                {"client": "vscode", "scope": "project", "path": vscode},
            ]
        });
        write_private(&manifest_path, &serde_json::to_vec(&manifest).unwrap());
        let inventory = configured_manifest(&manifest_path);
        assert!(
            !inventory.partial,
            "unexpected partial inventory: {inventory:?}"
        );
        assert_eq!(
            inventory.servers,
            vec![
                ConfiguredMcpServer {
                    name: "codex-docs".into(),
                    client: "Codex".into(),
                    scope: "User".into(),
                    enabled: Some(false),
                },
                ConfiguredMcpServer {
                    name: "claude-docs".into(),
                    client: "Claude Code".into(),
                    scope: "User".into(),
                    enabled: None,
                },
                ConfiguredMcpServer {
                    name: "cursor-docs".into(),
                    client: "Cursor".into(),
                    scope: "System".into(),
                    enabled: None,
                },
                ConfiguredMcpServer {
                    name: "opencode-docs".into(),
                    client: "OpenCode".into(),
                    scope: "User".into(),
                    enabled: None,
                },
                ConfiguredMcpServer {
                    name: "vscode-disabled".into(),
                    client: "VS Code".into(),
                    scope: "Project".into(),
                    enabled: Some(false),
                },
                ConfiguredMcpServer {
                    name: "vscode-docs".into(),
                    client: "VS Code".into(),
                    scope: "Project".into(),
                    enabled: None,
                },
            ]
        );
        let rendered = format!("{inventory:?}");
        for secret in [
            "SECRET_COMMAND_SENTINEL",
            "SECRET_ARG_SENTINEL",
            "SECRET_ENV_SENTINEL",
            "SECRET_URL_SENTINEL",
            "SECRET_HEADER_SENTINEL",
            "SECRET_OPENCODE_SENTINEL",
            "SECRET_VSCODE_SENTINEL",
            "d019-mcp-command-was-executed",
        ] {
            assert!(
                !rendered.contains(secret),
                "inventory leaked {secret}: {rendered}"
            );
        }
        assert!(
            !marker.exists(),
            "passive MCP inventory must never execute discovered commands"
        );
    }

    #[test]
    fn authority_configuration_lists_codex_and_claude_metadata_without_secrets() {
        let temporary = Temp::new();
        let base = temporary
            .0
            .join("Agenturm D-019 Authority Config With Spaces");
        let codex_home = base.join("codex home");
        let claude_home = base.join("claude home");
        let claude_projects = claude_home.join(".claude/projects");
        fs::create_dir_all(&claude_projects).unwrap();
        write_private(
            &codex_home.join("config.toml"),
            b"[mcp_servers.\"codex-authority\"]\ncommand = \"SECRET_COMMAND_SENTINEL\"\nargs = [\"SECRET_ARG_SENTINEL\"]\n",
        );
        write_private(
            &claude_home.join(".claude.json"),
            br#"{"mcpServers":{"claude-home":{"enabled":false,"command":"SECRET_COMMAND_SENTINEL"}}}"#,
        );
        write_private(
            &claude_home.join(".claude/.claude.json"),
            br#"{"mcpServers":{"claude-project":{"env":{"TOKEN":"SECRET_ENV_SENTINEL"}}}}"#,
        );
        let follow: crate::discovery::FollowDiscovery = serde_json::from_value(serde_json::json!({
            "targets": [{
                "namespace": "claude",
                "plugin_id": "example.rust-claude-harness",
                "root": claude_projects.to_str().unwrap(),
                "shape": "jsonl_tree"
            }],
            "sessions_per_harness": 1
        }))
        .unwrap();
        let authority = SourceAuthority {
            follow: Some(follow),
            sources: Vec::new(),
            codex_home: Some(codex_home),
            provider_display_names: BTreeMap::new(),
            roster_formats: BTreeMap::new(),
        };
        let inventory = configured_authority(&authority).expect("configured authority paths");
        assert!(!inventory.partial, "{inventory:?}");
        assert_eq!(
            inventory.servers,
            vec![
                ConfiguredMcpServer {
                    name: "codex-authority".into(),
                    client: "Codex".into(),
                    scope: "User".into(),
                    enabled: None,
                },
                ConfiguredMcpServer {
                    name: "claude-home".into(),
                    client: "Claude Code".into(),
                    scope: "User".into(),
                    enabled: Some(false),
                },
                ConfiguredMcpServer {
                    name: "claude-project".into(),
                    client: "Claude Code".into(),
                    scope: "User".into(),
                    enabled: None,
                },
            ]
        );
        let rendered = format!("{inventory:?}");
        for secret in [
            "SECRET_COMMAND_SENTINEL",
            "SECRET_ARG_SENTINEL",
            "SECRET_ENV_SENTINEL",
        ] {
            assert!(!rendered.contains(secret), "{rendered}");
        }
        let empty = SourceAuthority {
            follow: None,
            sources: Vec::new(),
            codex_home: None,
            provider_display_names: BTreeMap::new(),
            roster_formats: BTreeMap::new(),
        };
        assert!(configured_authority(&empty).is_none());
    }

    #[test]
    fn malformed_oversized_missing_and_loose_inputs_stay_partial() {
        let temporary = Temp::new();
        let bad_manifest = temporary.0.join("bad manifest.json");
        write_private(&bad_manifest, b"{not json");
        let inventory = configured_manifest(&bad_manifest);
        assert!(inventory.partial && inventory.servers.is_empty());

        let oversized_manifest = temporary.0.join("oversized manifest.json");
        write_private(&oversized_manifest, &vec![b' '; MAX_MANIFEST as usize + 1]);
        let inventory = configured_manifest(&oversized_manifest);
        assert!(inventory.partial && inventory.servers.is_empty());

        let wrong_version = temporary.0.join("wrong version manifest.json");
        write_private(&wrong_version, br#"{"version":2,"sources":[]}"#);
        let inventory = configured_manifest(&wrong_version);
        assert!(inventory.partial && inventory.servers.is_empty());

        let many = serde_json::json!({
            "version": 1,
            "sources": (0..=MAX_FILES).map(|index| serde_json::json!({
                "client": "codex",
                "scope": "user",
                "path": format!("/tmp/mcp-{index}.toml")
            })).collect::<Vec<_>>()
        });
        let many_manifest = temporary.0.join("many manifest.json");
        write_private(&many_manifest, &serde_json::to_vec(&many).unwrap());
        let inventory = configured_manifest(&many_manifest);
        assert!(inventory.partial && inventory.servers.is_empty());

        let loose_manifest = temporary.0.join("loose manifest.json");
        fs::write(&loose_manifest, br#"{"version":1,"sources":[]}"#).unwrap();
        fs::set_permissions(&loose_manifest, fs::Permissions::from_mode(0o644)).unwrap();
        let inventory = configured_manifest(&loose_manifest);
        assert!(inventory.partial && inventory.servers.is_empty());

        let malformed = temporary.0.join("malformed config.json");
        write_private(&malformed, b"{broken");
        let oversized = temporary.0.join("oversized config.json");
        write_private(&oversized, &vec![b' '; MAX_CONFIG as usize + 1]);
        let non_utf8 = temporary.0.join("non-utf8 config.json");
        write_private(&non_utf8, b"\xff\xfe");
        let missing = temporary.0.join("missing config.json");
        let loose = temporary.0.join("loose config.json");
        fs::write(&loose, br#"{"mcpServers":{"x":{}}}"#).unwrap();
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o620)).unwrap();
        for path in [malformed, oversized, non_utf8, missing, loose] {
            let inventory = read_sources(
                vec![ConfigSource {
                    client: Client::Claude,
                    scope: Scope::User,
                    path,
                }],
                false,
            );
            assert!(inventory.partial && inventory.servers.is_empty());
        }
    }
}
