use super::{Api, output, project_at, run};
use serde_json::{Value, json};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

const LIST: &str = "/_ingest/pipeline";
const ADD: &[&str] = &["add", "es", "ingest_pipelines", "a", "b"];
const FETCH: &[&str] = &["fetch", "es", "ingest_pipelines"];

fn configure(project: &TempDir, resource_type: &str, edit: impl FnOnce(&mut serde_yaml::Value)) {
    let path = project
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let mut catalog: serde_yaml::Value = serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
    edit(&mut catalog["resource_types"][resource_type][0]);
    fs::write(path, serde_yaml::to_string(&catalog).unwrap()).unwrap();
}

fn load(project: &TempDir, path: &str) -> Value {
    let text = fs::read_to_string(project.path().join(path)).unwrap();
    if std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension == "toon")
    {
        toon_format::decode_strict(&text).unwrap()
    } else {
        serde_yaml::from_str(&text).unwrap()
    }
}

fn observations(project: &TempDir) -> Value {
    load(project, ".taku/cache/test/es/ingest_pipelines.yaml")["resources"].take()
}

#[test]
fn hydration_requires_a_many_list_before_any_network_request() {
    let api = Api::start(|_| json!({}));
    for operation in ["read", "list"] {
        let project = project_at(&api.url);
        configure(&project, "ingest_pipelines", |rt| {
            let invalid = &mut rt["operations"][operation];
            invalid["hydrates"] = true.into();
            invalid["cardinality"] = "one".into();
            invalid.as_mapping_mut().unwrap().remove("response");
        });
        let rejected = output(&project, FETCH);
        assert!(!rejected.status.success());
        let diagnostic = String::from_utf8_lossy(&rejected.stderr);
        assert!(
            diagnostic.contains("hydrates requires a Many List Operation"),
            "{operation}: {diagnostic}"
        );
        assert!(api.paths().is_empty());
    }
}

fn write_managed_pipelines(project: &TempDir) {
    let dir = project.path().join("es/ingest_pipelines");
    fs::create_dir_all(&dir).unwrap();
    for id in ["a", "b"] {
        fs::write(dir.join(format!("{id}.json")), json!({"id":id}).to_string()).unwrap();
    }
}

#[test]
fn list_only_types_can_list_but_cannot_opt_into_hydration() {
    let api = Api::start(|_| json!({"a": {}, "b": {}}));
    let project = project_at(&api.url);
    write_managed_pipelines(&project);
    configure(&project, "ingest_pipelines", |rt| {
        rt["operations"].as_mapping_mut().unwrap().remove("read");
    });
    let rejected = output(&project, FETCH);
    let diagnostic = String::from_utf8_lossy(&rejected.stderr);
    assert!(!rejected.status.success());
    assert!(
        diagnostic.contains("hydrates requires a Read Operation"),
        "{diagnostic}"
    );
    assert!(api.paths().is_empty());

    configure(&project, "ingest_pipelines", |rt| {
        rt["operations"]["list"]
            .as_mapping_mut()
            .unwrap()
            .remove("hydrates");
    });
    let listed = run(&project, &["list", "--remote", "es", "ingest_pipelines"]);
    assert_eq!(listed["result"][0]["id"], "a");
    assert_eq!(api.paths(), ["/", LIST]);
}

#[test]
fn bulk_add_and_fetch_apply_tracking_sanitization_and_guards_only_to_selected_resources() {
    let api = Api::start(|_| {
        json!({
            "a": {"processors": [], "version": "token-a", "_secret": "redact", "created_date_millis": 42},
            "b": {"processors": [], "version": "token-b"},
            "unmanaged": {"processors": []}
        })
    });
    let project = project_at(&api.url);
    configure(&project, "ingest_pipelines", |rt| {
        rt["guard_pointer"] = "/version".into();
        rt["transformations"] =
            serde_yaml::from_str("[{ kind: remove, pointer: /version }]").unwrap();
    });
    run(&project, ADD);
    assert_eq!(api.paths(), ["/", LIST]);
    let desired = load(&project, "es/ingest_pipelines/a-a.toon");
    assert_eq!(desired, json!({"_taku":{"id":"a"}, "processors":[]}));
    assert_eq!(
        run(&project, &["list", "es"])["result"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    run(&project, FETCH);
    assert_eq!(api.paths(), ["/", LIST, "/", LIST]);
    let cached = observations(&project);
    assert_eq!(cached.as_object().unwrap().len(), 2);
    assert_eq!(cached["a"]["guard"], "token-a");
    assert_eq!(cached["b"]["guard"], "token-b");
    assert_eq!(cached["a"]["value"], desired);

    fs::write(
        project.path().join("es/.target.yaml"),
        "schema_version: 1\nmetadata: { track: true }\n",
    )
    .unwrap();
    run(&project, FETCH);
    let tracked = observations(&project);
    assert_eq!(tracked["a"]["value"]["created_date_millis"], 42);
    assert_eq!(tracked["a"]["requires_pull"], true);
    assert!(!tracked.to_string().contains("redact"));
    assert_eq!(api.paths(), ["/", LIST, "/", LIST, "/", LIST]);
}

#[test]
fn single_id_add_and_fetch_keep_the_exact_read() {
    let api = Api::start(|path| match path {
        LIST => json!({"a": {"description":"summary"}}),
        _ => json!({"a": {"description":"exact"}}),
    });
    let project = project_at(&api.url);
    configure(&project, "ingest_pipelines", |rt| {
        rt["guard_pointer"] = "/description".into();
    });
    run(&project, &ADD[..4]);
    let desired = load(&project, "es/ingest_pipelines/a-a.toon");
    assert!(desired.pointer("/_taku/guard").is_none());
    run(&project, &["fetch", "es", "ingest_pipelines", "a"]);
    assert_eq!(
        api.paths(),
        ["/", LIST, "/_ingest/pipeline/a", "/", "/_ingest/pipeline/a"]
    );
    assert_eq!(observations(&project)["a"]["value"]["description"], "exact");
}

#[test]
fn add_reuses_only_collections_with_multiple_selected_ids() {
    let api = Api::start(|path| match path {
        LIST => json!({"a": {}, "b": {}}),
        "/_ilm/policy" => json!({"a": {"policy": {}}, "other": {"policy": {}}}),
        "/_ilm/policy/a" => json!({"a": {"policy": {"phases": {}}}}),
        _ => json!({}),
    });
    let project = project_at(&api.url);
    let selection = resource_control::Selection {
        targets: vec!["es".into()],
        types: vec!["ingest_pipelines".into(), "ilm_policies".into()],
        ids: vec!["a".into(), "b".into()],
        ..Default::default()
    };
    let added = resource_control::add_remote(
        project.path(),
        &selection,
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(added.len(), 3);
    assert_eq!(api.paths(), ["/", "/_ilm/policy", LIST, "/_ilm/policy/a"]);
    let policy = load(&project, "es/ilm_policies/a.toon");
    assert_eq!(policy["policy"]["phases"], json!({}));
}

#[test]
fn each_type_uses_its_own_list_when_managed_ids_overlap() {
    let api = Api::start(|path| match path {
        LIST => json!({"a":{"processors":[]}, "b":{"processors":[]}}),
        "/_ilm/policy" => json!({"a":{"policy":{}}, "b":{"policy":{}}}),
        _ => json!({}),
    });
    let project = project_at(&api.url);
    run(&project, ADD);
    run(&project, &["add", "es", "ilm_policies", "a", "b"]);
    api.requests.lock().unwrap().clear();
    let fetched = run(&project, &["fetch", "es"]);
    assert_eq!(fetched["result"].as_array().unwrap().len(), 4);
    let mut paths = api.paths();
    paths.sort();
    assert_eq!(paths, ["/", "/_ilm/policy", LIST]);
    let policies = load(&project, ".taku/cache/test/es/ilm_policies.yaml");
    assert_eq!(policies["resources"]["a"]["value"]["policy"], json!({}));
    assert_eq!(
        observations(&project)["a"]["value"]["processors"],
        json!([])
    );
}

#[test]
fn list_omissions_and_deletion_markers_use_individual_reads() {
    let lists = AtomicUsize::new(0);
    let api = Api::start(move |path| match path {
        LIST if lists.fetch_add(1, Ordering::SeqCst) < 2 => json!({"a": {}, "b": {}, "c": {}}),
        LIST => json!({"a": {}, "c": {}}),
        _ => json!({"b": {"version":2}, "c": {"version":3}}),
    });
    let project = project_at(&api.url);
    run(&project, &["add", "es", "ingest_pipelines", "a", "b", "c"]);
    run(&project, FETCH);
    run(&project, &["remove", "es", "ingest_pipelines", "c"]);
    api.requests.lock().unwrap().clear();
    run(&project, FETCH);
    let mut paths = api.paths();
    paths.sort();
    assert_eq!(
        paths,
        ["/", LIST, "/_ingest/pipeline/b", "/_ingest/pipeline/c"]
    );
    let cached = observations(&project);
    assert_eq!(cached["b"]["value"]["version"], 2);
    assert_eq!(cached["c"]["value"]["version"], 3);
}

fn templates(names: &[&str]) -> Value {
    let items: Vec<_> = names
        .iter()
        .map(|name| json!({"name": name, "component_template":{"template": {"settings": {}}}}))
        .collect();
    json!({"component_templates": items})
}

#[test]
fn paginated_hydration_rejects_duplicate_selected_ids_without_replacing_the_cache() {
    const FIRST: &str = "/_component_template?page=1&size=2";
    const NEXT: &str = "/_component_template?page=2&size=2";
    let pages = AtomicUsize::new(0);
    let api = Api::start(move |path| match path {
        FIRST => templates(&["a", "other"]),
        NEXT if pages.fetch_add(1, Ordering::SeqCst) < 2 => templates(&["b"]),
        NEXT => templates(&["a"]),
        _ => templates(&[]),
    });
    let project = project_at(&api.url);
    configure(&project, "component_templates", |rt| {
        rt["operations"]["list"]["pagination"] = serde_yaml::from_str(
            "{kind: page_size, page_parameter: page, size_parameter: size, size: 2, max_pages: 2}",
        )
        .unwrap();
    });
    run(&project, &["add", "es", "component_templates", "a", "b"]);
    let fetch = ["fetch", "es", "component_templates"];
    run(&project, &fetch);
    assert_eq!(api.paths(), ["/", FIRST, NEXT, "/", FIRST, NEXT]);
    let path = project
        .path()
        .join(".taku/cache/test/es/component_templates.yaml");
    let original = fs::read(&path).unwrap();
    let failed = output(&project, &fetch);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("duplicate Resource ID"));
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn fetch_falls_back_when_only_individual_reads_are_permitted() {
    let api = Api::with_status(|path| match path {
        LIST => (403, json!({})),
        _ => (200, json!({"a": {}, "b": {}})),
    });
    let project = project_at(&api.url);
    write_managed_pipelines(&project);
    run(&project, FETCH);
    assert_eq!(observations(&project).as_object().unwrap().len(), 2);
    let mut paths = api.paths();
    paths.sort();
    assert_eq!(
        paths,
        ["/", LIST, "/_ingest/pipeline/a", "/_ingest/pipeline/b"]
    );
}

#[test]
fn missing_continuation_cannot_produce_a_partial_add() {
    let api = Api::with_status(|path| {
        if path.contains("page=1") {
            (200, templates(&["a", "b"]))
        } else {
            (404, json!({}))
        }
    });
    let project = project_at(&api.url);
    configure(&project, "component_templates", |rt| {
        rt["operations"]["list"]["pagination"] = serde_yaml::from_str(
            "{kind: page_size, page_parameter: page, size_parameter: size, size: 2, max_pages: 2}",
        )
        .unwrap();
    });
    let rejected = output(&project, &["add", "es", "component_templates", "a", "b"]);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("continuation page"));
    assert!(!project.path().join("es/component_templates").exists());
}

#[test]
fn seven_hundred_pipelines_need_one_list_per_command() {
    let ids: Vec<_> = (0..700).map(|n| format!("pipeline-{n:03}")).collect();
    let pipelines = Value::Object(
        ids.iter()
            .map(|id| (id.clone(), json!({"processors":[]})))
            .collect(),
    );
    let api = Api::start(move |_| pipelines.clone());
    let project = project_at(&api.url);
    let mut args = vec!["add", "es", "ingest_pipelines"];
    args.extend(ids.iter().map(String::as_str));
    assert_eq!(
        run(&project, &args)["result"].as_array().unwrap().len(),
        700
    );
    assert_eq!(api.paths(), ["/", LIST]);
    assert_eq!(
        run(&project, FETCH)["result"].as_array().unwrap().len(),
        700
    );
    assert_eq!(api.paths(), ["/", LIST, "/", LIST]);
    assert_eq!(observations(&project).as_object().unwrap().len(), 700);
}
