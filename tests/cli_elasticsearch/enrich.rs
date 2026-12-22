use super::*;
#[test]
fn enrich_policies_create_from_canonical_type_and_delete_by_name() {
    let api = ScriptedApi::start();
    for _ in 0..2 {
        api.respond("GET", "/_enrich/policy/users", 404, r#"{"policies":[]}"#);
    }
    let remote = r#"{
  "policies": [{
    "config": {
      "match": {
        "name": "users",
        "indices": ["users"],
        "match_field": "email",
        "enrich_fields": ["full_name"],
        "elasticsearch_version": "9.1.0"
      }
    }
  }]
}"#;
    api.respond("GET", "/_enrich/policy/users", 200, remote);
    api.respond("GET", "/_enrich/policy/users", 200, remote);
    api.respond(
        "PUT",
        "/_enrich/policy/users",
        200,
        r#"{"acknowledged":true}"#,
    );
    api.respond(
        "DELETE",
        "/_enrich/policy/users",
        200,
        r#"{"acknowledged":true}"#,
    );
    let project = project_at(&api.url);
    let directory = project.path().join("es/enrich_policies");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("users.json"),
        serde_json::to_string_pretty(&json!({
            "policy_type": "match",
            "policy": {
                "name": "users",
                "indices": ["users"],
                "match_field": "email",
                "enrich_fields": ["full_name"]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    run(&project, &["fetch", "es", "enrich_policies", "users"]);
    run(
        &project,
        &[
            "push",
            "es",
            "enrich_policies",
            "users",
            "--uncommitted",
            "allow",
            "--untracked",
            "allow",
        ],
    );
    run(&project, &["fetch", "es", "enrich_policies", "users"]);
    run(&project, &["remove", "es", "enrich_policies", "users"]);
    run(
        &project,
        &[
            "push",
            "es",
            "enrich_policies",
            "users",
            "--uncommitted",
            "allow",
            "--untracked",
            "allow",
        ],
    );

    let requests = api.requests.lock().unwrap();
    let put = requests
        .iter()
        .find(|request| request.method == "PUT")
        .unwrap();
    assert_eq!(put.path, "/_enrich/policy/users");
    assert_eq!(
        serde_json::from_str::<Value>(&put.body).unwrap(),
        json!({
            "match": {
                "indices": ["users"],
                "match_field": "email",
                "enrich_fields": ["full_name"]
            }
        })
    );
    assert!(
        requests.iter().any(|request| {
            request.method == "DELETE" && request.path == "/_enrich/policy/users"
        })
    );
}
