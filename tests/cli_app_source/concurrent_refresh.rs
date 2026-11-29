use super::{PROJECT_FILE, SOURCE_LOCK, git_source, local_project, read_yaml, refresh_from, run};
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const GIT_WRAPPER: &str = r#"#!/bin/sh
pause() {
    touch "$TAKU_TEST_SYNC/$1-ready"
    attempts=0
    until [ -e "$TAKU_TEST_SYNC/$1-resume" ]; do
        attempts=$((attempts + 1))
        [ "$attempts" -lt 200 ] || exit 1
        sleep 0.1
    done
}
if [ "$1" = clone ]; then
    pause clone
elif [ "$1" = rev-parse ] && [ "$2" = --show-toplevel ]; then
    if grep -Fq -e "$TAKU_TEST_REPLACEMENT" .taku/project.yaml; then
        pause update
    elif [ -e "$TAKU_TEST_SYNC/clone-resume" ]; then
        pause publish
    fi
fi
exec "$TAKU_TEST_GIT" "$@"
"#;

#[test]
fn explicit_update_preserves_project_edits_and_holds_the_publication_locks() {
    let source = git_source("1.0.0");
    let replacement = git_source("2.0.0");
    let project = local_project();
    refresh_from(&project, &source);
    run(&project, &["install", "custom"]);

    let sync = tempfile::tempdir().unwrap();
    let update = start_update(project.path(), replacement.path(), sync.path());
    wait_for(&sync.path().join("clone-ready"));
    // Listing can use the current cache while Git is still cloning a replacement.
    run(&project, &["app"]);
    run(
        &project,
        &[
            "target",
            "add",
            "custom",
            "new",
            "--url",
            "http://localhost:9200",
        ],
    );
    fs::write(sync.path().join("clone-resume"), []).unwrap();

    wait_for(&sync.path().join("publish-ready"));
    let project_lock_is_held = lock_is_held(&project.path().join(".taku/cache/project.lock"));
    fs::write(sync.path().join("publish-resume"), []).unwrap();

    // Compatibility validation runs after publication, while Update still consumes the source.
    wait_for(&sync.path().join("update-ready"));
    let source_lock_is_held = lock_is_held(&project.path().join(SOURCE_LOCK));
    fs::write(sync.path().join("update-resume"), []).unwrap();
    let output = update.wait_with_output().unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = read_yaml(&project, PROJECT_FILE);
    assert_eq!(
        config["environments"]["dev"]["targets"]["new"]["application"],
        "custom"
    );
    assert!(
        project_lock_is_held,
        "Refresh reloaded Project metadata without holding the Project lock"
    );
    assert!(
        source_lock_is_held,
        "Update released the source lock before consuming its cache"
    );
}

fn lock_is_held(path: &Path) -> bool {
    let file = fs::File::options()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock))
}

fn start_update(project: &Path, replacement: &Path, sync: &Path) -> std::process::Child {
    let original_paths = env::var_os("PATH").unwrap();
    let git = env::split_paths(&original_paths)
        .map(|directory| directory.join("git"))
        .find(|path| path.is_file())
        .unwrap();
    let wrapper = sync.join("git");
    fs::write(&wrapper, GIT_WRAPPER).unwrap();
    fs::set_permissions(wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let paths = env::join_paths(
        std::iter::once(sync.to_path_buf()).chain(env::split_paths(&original_paths)),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_taku"))
        .current_dir(project)
        .args(["update", "custom", "--from"])
        .arg(replacement)
        .env("PATH", paths)
        .env("TAKU_TEST_GIT", git)
        .env("TAKU_TEST_SYNC", sync)
        .env("TAKU_TEST_REPLACEMENT", replacement)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
