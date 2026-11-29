use super::{
    CACHED_APPLICATION, PROJECT_FILE, SOURCE_LOCK, SOURCE_METADATA, commit, git_source,
    local_project, read_yaml, refresh_from, run, write_definition,
};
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
    "$TAKU_TEST_GIT" "$@" || exit $?
    pause clone
    exit 0
elif [ -n "$TAKU_TEST_REPLACEMENT" ] && [ "$1" = rev-parse ] && [ "$2" = --show-toplevel ]; then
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
    let update = paused_git_command(project.path(), sync.path())
        .args(["update", "custom", "--from"])
        .arg(replacement.path())
        .env("TAKU_TEST_REPLACEMENT", replacement.path())
        .spawn()
        .unwrap();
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

    assert_success(&output);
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

#[test]
fn refreshes_of_the_same_source_publish_in_clone_order() {
    let source = git_source("1.0.0");
    let project = local_project();
    let initial = refresh_from(&project, &source);
    let earlier = tempfile::tempdir().unwrap();
    let later = tempfile::tempdir().unwrap();
    let first = paused_git_command(project.path(), earlier.path())
        .args(["app", "refresh"])
        .spawn()
        .unwrap();
    wait_for(&earlier.path().join("clone-ready"));
    let refresh_lock = project
        .path()
        .join(".taku/cache/application-source.refresh.lock");
    let serialized = refresh_lock.is_file() && lock_is_held(&refresh_lock);

    write_definition(
        &source.path().join("applications/custom"),
        "custom",
        "2.0.0",
    );
    commit(source.path(), "next revision");
    let second = paused_git_command(project.path(), later.path())
        .args(["app", "refresh"])
        .spawn()
        .unwrap();

    fs::write(earlier.path().join("clone-resume"), []).unwrap();
    assert_success(&first.wait_with_output().unwrap());
    wait_for(&later.path().join("clone-ready"));
    fs::write(later.path().join("clone-resume"), []).unwrap();
    assert_success(&second.wait_with_output().unwrap());

    assert!(
        serialized,
        "The first refresh did not lock out competing clones"
    );
    assert_ne!(
        read_yaml(&project, SOURCE_METADATA)["revision"],
        initial["result"]["revision"]
    );
    assert_eq!(read_yaml(&project, CACHED_APPLICATION)["version"], "2.0.0");
}

fn assert_success(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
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

fn paused_git_command(project: &Path, sync: &Path) -> Command {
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
    let mut command = Command::new(env!("CARGO_BIN_EXE_taku"));
    command
        .current_dir(project)
        .env("PATH", paths)
        .env("TAKU_TEST_GIT", git)
        .env("TAKU_TEST_SYNC", sync)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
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
