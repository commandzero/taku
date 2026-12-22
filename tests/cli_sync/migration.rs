use super::{FakeTarget, output, run, setup};
use std::fs;

const APPLY: &[&str] = &["migrate", "--to", "toon", "--apply"];

#[test]
fn migration_is_offline_and_preserves_clean_and_dirty_state() {
    for dirty in [false, true] {
        let target = FakeTarget::start();
        let project = setup(&target);
        let root = project.path();
        let config = root.join(".taku/project.yaml");
        let legacy = fs::read_to_string(&config)
            .unwrap()
            .replace("resource_format: toon\n", "");
        fs::write(&config, &legacy).unwrap();
        run(&project, &["fetch"]);
        run(&project, &["pull", "--yes"]);
        let file = root.join("es/ingest_pipelines/Pipeline.json");
        let mut text = fs::read_to_string(&file).unwrap();
        if dirty {
            let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
            value["description"] = "locally edited".into();
            text = format!("// keep edited value\n{value}");
            fs::write(&file, &text).unwrap();
        }
        let state = run(&project, &["status"])["result"][0]["state"].clone();
        let count = target.requests.lock().unwrap().len();
        let plan = run(&project, &APPLY[..3]);
        assert_eq!(plan["result"]["default_changed"], true);
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        assert_eq!(fs::read_to_string(&config).unwrap(), legacy);
        run(&project, APPLY);
        assert!(!file.exists());
        let toon = fs::read_to_string(file.with_extension("toon")).unwrap();
        assert_eq!(toon.contains("locally edited"), dirty);
        let again = run(&project, APPLY);
        assert_eq!(again["result"]["files"], serde_json::json!({}));
        assert_eq!(again["result"]["default_changed"], false);
        assert_eq!(run(&project, &["status"])["result"][0]["state"], state);
        assert_eq!(target.requests.lock().unwrap().len(), count);
    }
}

#[test]
fn occupied_destination_leaves_both_files_intact() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let file = project.path().join("es/ingest_pipelines/Pipeline.json");
    let original = fs::read(&file).unwrap();
    let dest = file.with_extension("toon");
    fs::write(&dest, "id: other\nname: Other\n").unwrap();
    let result = output(&project, APPLY);
    assert!(!result.status.success());
    assert_eq!(fs::read(file).unwrap(), original);
    assert_eq!(
        fs::read_to_string(dest).unwrap(),
        "id: other\nname: Other\n"
    );
    assert!(target.requests.lock().unwrap().is_empty());
}

#[test]
fn multi_layout_converts_both_environments_and_skips_markers() {
    let project = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(project.path())
            .status()
            .unwrap()
            .success()
    );
    run(
        &project,
        &["init", "--layout", "multi", "--environments", "dev,prod"],
    );
    run(&project, &["install", "elasticsearch"]);
    for env in ["dev", "prod"] {
        run(&project, &["context", "set", env]);
        run(
            &project,
            &[
                "target",
                "add",
                "elasticsearch",
                "es",
                "--url",
                "http://invalid",
            ],
        );
        let dir = project.path().join(env).join("es/ingest_pipelines");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.json5"), "{id:'a',name:'A',processors:[],}").unwrap();
        fs::write(dir.join("b.yaml"), "id: b\nname: B\nprocessors: []\n").unwrap();
        fs::write(dir.join("c.delete.yaml"), "marker").unwrap();
    }
    run(&project, APPLY);
    for env in ["dev", "prod"] {
        let dir = project.path().join(env).join("es/ingest_pipelines");
        assert!(dir.join("a.toon").exists());
        assert!(dir.join("b.toon").exists());
        assert_eq!(
            fs::read_to_string(dir.join("c.delete.yaml")).unwrap(),
            "marker"
        );
    }
}

#[test]
fn unfinished_push_blocks_conversion() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let dir = project.path().join(".taku/journals/dev");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("push.yaml"),
        "schema_version: 1\nbinding: test\ntotal: 1\ncompleted: {}\n",
    )
    .unwrap();
    let result = output(&project, APPLY);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("incomplete Push Journal"));
    assert!(
        project
            .path()
            .join("es/ingest_pipelines/Pipeline.json")
            .exists()
    );
    assert!(target.requests.lock().unwrap().is_empty());
}

#[test]
fn migration_lock_blocks_writers_before_inventory_or_remote_work() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let root = project.path();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join(".taku/cache/project.lock"))
        .unwrap();
    lock.lock().unwrap();
    // Invalid input makes it observable if a command inspects inventory first.
    fs::write(root.join("es/ingest_pipelines/Pipeline.json"), "{").unwrap();
    for args in [
        &["push", "--yes"][..],
        &["fetch"],
        &["pull", "--yes"],
        &["remove", "es", "ingest_pipelines", "pipe-1"],
        &["forget", "es", "ingest_pipelines", "pipe-1"],
    ] {
        let result = output(&project, args);
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(message.contains("Project is locked"), "{args:?}: {message}");
    }
    assert!(!root.join(".taku/journals/dev/push.yaml").exists());
    assert!(target.requests.lock().unwrap().is_empty());
    drop(lock);
    let result = output(&project, &["push", "--yes"]);
    assert!(String::from_utf8_lossy(&result.stderr).contains("invalid JSON Resource"));
}
