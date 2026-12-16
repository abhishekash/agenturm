#![cfg(any(target_os = "linux", target_os = "macos"))]

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn linked_worktree_project_context_survives_switch_with_empty_path_fallback() {
    let scratch = Scratch::new();
    let root = &scratch.0;
    let home = root.join("home");
    let tmp = root.join("tmp");
    let empty_path = root.join("empty-path");
    for directory in [&home, &tmp, &empty_path] {
        fs::create_dir_all(directory).unwrap();
    }
    let database = root.join("history.sqlite");
    agenturm_store::Store::open(&database).unwrap();

    let main = root.join("main repo – ünïcode '$literal' !");
    init_repo(&main, "main");
    commit_file(&main, "tracked.txt", "original\n", "initial");
    let linked_parent = root.join("right side – ünïcode");
    fs::create_dir_all(&linked_parent).unwrap();
    let linked = linked_parent.join("project");

    let decoy_parent = root.join("left side – ünïcode");
    fs::create_dir_all(&decoy_parent).unwrap();
    let decoy = decoy_parent.join("project");
    init_repo(&decoy, "decoy");
    commit_file(&decoy, "decoy.txt", "decoy\n", "decoy");

    assert_eq!(
        linked.file_name(),
        decoy.file_name(),
        "fixture paths share an overlapping basename"
    );

    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    assert!(linked.join(".git").is_file(), "linked worktree .git file");
    let nested = linked.join("nested dir (α) & $");
    fs::create_dir_all(&nested).unwrap();
    fs::write(linked.join("tracked.txt"), "linked modified\n").unwrap();
    fs::write(linked.join("staged.txt"), "linked staged\n").unwrap();
    git(&linked, &["add", "staged.txt"]);
    fs::write(linked.join("untracked.txt"), "untracked value\n").unwrap();

    let main_head = git_text(&main, &["rev-parse", "HEAD"]);
    let linked_head = git_text(&linked, &["rev-parse", "HEAD"]);
    let main_tree = tree_state(&main);
    let linked_tree = tree_state(&linked);
    let main_status = status(&main);
    let linked_status = status(&linked);

    let created = isolated_task_json(
        &database,
        &decoy,
        &home,
        &tmp,
        &empty_path,
        &[
            "create",
            "--title",
            "Linked worktree project",
            "--workspace",
            nested.to_str().unwrap(),
            "--snapshot",
        ],
    );
    assert!(created.get("snapshot_error").is_none(), "{created}");
    let snapshot = &created["git_snapshot"];
    assert_eq!(
        canonical(snapshot["repository_root"].as_str().unwrap()),
        canonical(&linked)
    );
    assert_ne!(
        canonical(snapshot["repository_root"].as_str().unwrap()),
        canonical(&decoy),
        "the process working tree must not replace the selected project"
    );
    assert_eq!(snapshot["branch"], "feature");
    assert_eq!(snapshot["head_commit"], linked_head);
    assert_eq!(snapshot["staged_changes"], 1);
    assert_eq!(snapshot["unstaged_changes"], 1);
    assert_eq!(snapshot["untracked_files"], 1);
    assert_eq!(tree_state(&main), main_tree);
    assert_eq!(tree_state(&linked), linked_tree);
    assert_eq!(status(&main), main_status);
    assert_eq!(status(&linked), linked_status);

    let task_id = created["id"].as_u64().unwrap().to_string();
    let shown = isolated_task_json(
        &database,
        &decoy,
        &home,
        &tmp,
        &empty_path,
        &["show", &task_id],
    );
    assert_eq!(shown["git_snapshot"], *snapshot);

    let main_created = isolated_task_json(
        &database,
        &decoy,
        &home,
        &tmp,
        &empty_path,
        &[
            "create",
            "--title",
            "Main worktree project",
            "--workspace",
            main.to_str().unwrap(),
            "--snapshot",
        ],
    );
    assert!(
        main_created.get("snapshot_error").is_none(),
        "{main_created}"
    );
    let main_snapshot = &main_created["git_snapshot"];
    assert_eq!(
        canonical(main_snapshot["repository_root"].as_str().unwrap()),
        canonical(&main)
    );
    assert_eq!(main_snapshot["branch"], "main");
    assert_eq!(main_snapshot["head_commit"], main_head);
    assert_ne!(
        canonical(main_snapshot["repository_root"].as_str().unwrap()),
        canonical(&linked)
    );
    assert_eq!(tree_state(&main), main_tree);
    assert_eq!(tree_state(&linked), linked_tree);
    assert_eq!(status(&main), main_status);
    assert_eq!(status(&linked), linked_status);

    git(&linked, &["checkout", "-q", "-b", "topic"]);
    let switched_status = status(&linked);
    let switched_tree = tree_state(&linked);
    let main_tree_after_switch = tree_state(&main);
    let switched = isolated_task_json(
        &database,
        &decoy,
        &home,
        &tmp,
        &empty_path,
        &["snapshot", &task_id, "--include-diff"],
    );
    assert_eq!(
        canonical(
            switched["git_snapshot"]["repository_root"]
                .as_str()
                .unwrap()
        ),
        canonical(&linked)
    );
    assert_eq!(switched["git_snapshot"]["branch"], "topic");
    assert_eq!(switched["git_snapshot"]["head_commit"], linked_head);
    assert!(switched["git_diff_bytes"].as_u64().unwrap() > 0);
    assert_eq!(status(&linked), switched_status);
    assert_eq!(tree_state(&linked), switched_tree);
    assert_eq!(tree_state(&main), main_tree_after_switch);

    git(&linked, &["checkout", "-q", "--detach", "HEAD"]);
    let detached_status = status(&linked);
    let detached_tree = tree_state(&linked);
    let main_tree_after_detach = tree_state(&main);
    let detached = isolated_task_json(
        &database,
        &decoy,
        &home,
        &tmp,
        &empty_path,
        &["snapshot", &task_id],
    );
    assert_eq!(
        canonical(
            detached["git_snapshot"]["repository_root"]
                .as_str()
                .unwrap()
        ),
        canonical(&linked)
    );
    assert!(detached["git_snapshot"]["branch"].is_null());
    assert_eq!(detached["git_snapshot"]["head_commit"], linked_head);
    assert_eq!(status(&linked), detached_status);
    assert_eq!(tree_state(&linked), detached_tree);
    assert_eq!(tree_state(&main), main_tree_after_detach);
}

#[test]
fn non_repository_and_removed_worktree_fail_without_cwd_substitution() {
    let scratch = Scratch::new();
    let root = &scratch.0;
    let home = root.join("home");
    let tmp = root.join("tmp");
    let empty_path = root.join("empty-path");
    for directory in [&home, &tmp, &empty_path] {
        fs::create_dir_all(directory).unwrap();
    }
    let database = root.join("history.sqlite");
    agenturm_store::Store::open(&database).unwrap();
    let decoy = root.join("decoy repo");
    init_repo(&decoy, "decoy");
    commit_file(&decoy, "decoy.txt", "decoy\n", "decoy");
    let decoy_head = git_text(&decoy, &["rev-parse", "HEAD"]);

    let plain = root.join("plain – ünïcode (not git)");
    fs::create_dir_all(&plain).unwrap();
    let failed = isolated_task_json(
        &database,
        &decoy,
        &home,
        &tmp,
        &empty_path,
        &[
            "create",
            "--title",
            "Plain directory",
            "--workspace",
            plain.to_str().unwrap(),
            "--snapshot",
        ],
    );
    assert!(
        failed["snapshot_error"]
            .as_str()
            .is_some_and(|error| error.contains("not a readable Git worktree")),
        "{failed}"
    );
    assert!(failed.get("git_snapshot").is_none());
    assert!(!failed.to_string().contains(&decoy_head));
    let plain_id = failed["id"].as_u64().unwrap().to_string();
    let plain_shown = isolated_task_json(
        &database,
        &decoy,
        &home,
        &tmp,
        &empty_path,
        &["show", &plain_id],
    );
    assert!(plain_shown["git_snapshot"].is_null());

    let main = root.join("main repo");
    init_repo(&main, "main");
    commit_file(&main, "tracked.txt", "base\n", "initial");
    let removed = root.join("removed linked worktree");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "removed",
            removed.to_str().unwrap(),
        ],
    );
    fs::remove_dir_all(&removed).unwrap();
    let missing = isolated_task_json(
        &database,
        &decoy,
        &home,
        &tmp,
        &empty_path,
        &[
            "create",
            "--title",
            "Removed worktree",
            "--workspace",
            removed.to_str().unwrap(),
            "--snapshot",
        ],
    );
    assert!(
        missing["snapshot_error"]
            .as_str()
            .is_some_and(|error| error.contains("unavailable")),
        "{missing}"
    );
    assert!(missing.get("git_snapshot").is_none());
    assert!(!missing.to_string().contains(&decoy_head));
}

fn isolated_task_json(
    database: &Path,
    cwd: &Path,
    home: &Path,
    tmp: &Path,
    empty_path: &Path,
    args: &[&str],
) -> Value {
    let output = isolated_task(database, cwd, home, tmp, empty_path, args);
    assert!(
        output.status.success(),
        "agenturm task {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn isolated_task(
    database: &Path,
    cwd: &Path,
    home: &Path,
    tmp: &Path,
    empty_path: &Path,
    args: &[&str],
) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .current_dir(cwd)
        .env_clear()
        .env("HOME", home)
        .env("PATH", empty_path)
        .env("TMPDIR", tmp)
        .arg("task")
        .args(args)
        .arg("--db")
        .arg(database)
        .output()
        .unwrap()
}

fn init_repo(directory: &Path, branch: &str) {
    fs::create_dir_all(directory).unwrap();
    git(directory, &["init", "-q"]);
    let reference = format!("refs/heads/{branch}");
    git(directory, &["symbolic-ref", "HEAD", &reference]);
}

fn commit_file(directory: &Path, name: &str, contents: &str, message: &str) {
    fs::write(directory.join(name), contents).unwrap();
    git(directory, &["add", name]);
    git(directory, &["commit", "-q", "-m", message]);
}

fn status(directory: &Path) -> Vec<u8> {
    git_bytes(
        directory,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=all",
        ],
    )
}

fn git(directory: &Path, args: &[&str]) {
    let _ = git_bytes(directory, args);
}

fn git_text(directory: &Path, args: &[&str]) -> String {
    String::from_utf8(git_bytes(directory, args))
        .unwrap()
        .trim()
        .to_owned()
}

fn git_bytes(directory: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(directory)
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .args([
            "--no-optional-locks",
            "-c",
            "user.name=Agenturm Test",
            "-c",
            "user.email=agenturm-test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn tree_state(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(root: &Path, current: &Path, state: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(current).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                state.insert(relative, None);
                visit(root, &path, state);
            } else if metadata.file_type().is_symlink() {
                let target = fs::read_link(&path).unwrap();
                state.insert(
                    relative,
                    Some(target.to_string_lossy().into_owned().into_bytes()),
                );
            } else {
                state.insert(relative, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut state = BTreeMap::new();
    visit(root, root, &mut state);
    state
}

fn canonical(path: impl AsRef<Path>) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agenturm-task-git – ünïcode '$literal' {}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(fs::canonicalize(&path).unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
