use super::*;
pub(super) struct UpsertExercise<'a> {
    pub(super) resource_type: &'a str,
    pub(super) id: &'a str,
    pub(super) list_path: &'a str,
    pub(super) read_path: &'a str,
    pub(super) put_path: &'a str,
    pub(super) delete_path: &'a str,
    pub(super) list_response: &'a str,
    pub(super) read_response: &'a str,
    pub(super) desired: Value,
    pub(super) expected_wire: Value,
}

pub(super) fn assert_upsert_lifecycle(exercise: &UpsertExercise<'_>) {
    let api = ScriptedApi::start();
    api.respond("GET", exercise.list_path, 200, exercise.list_response);
    api.respond("GET", exercise.read_path, 200, exercise.read_response);
    api.respond("PUT", exercise.put_path, 200, r#"{"acknowledged":true}"#);
    api.respond(
        "DELETE",
        exercise.delete_path,
        200,
        r#"{"acknowledged":true}"#,
    );
    let project = project_at(&api.url);
    run(
        &project,
        &["add", "es", exercise.resource_type, exercise.id],
    );
    run(
        &project,
        &["fetch", "es", exercise.resource_type, exercise.id],
    );
    let resource = std::fs::read_dir(project.path().join("es").join(exercise.resource_type))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(
        &resource,
        serde_json::to_string_pretty(&exercise.desired).unwrap(),
    )
    .unwrap();
    run(
        &project,
        &[
            "push",
            "es",
            exercise.resource_type,
            exercise.id,
            "--uncommitted",
            "allow",
            "--untracked",
            "allow",
        ],
    );
    run(
        &project,
        &["fetch", "es", exercise.resource_type, exercise.id],
    );
    run(
        &project,
        &["remove", "es", exercise.resource_type, exercise.id],
    );
    run(
        &project,
        &[
            "push",
            "es",
            exercise.resource_type,
            exercise.id,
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
    assert_eq!(put.path, exercise.put_path);
    assert_eq!(
        serde_json::from_str::<Value>(&put.body).unwrap(),
        exercise.expected_wire
    );
    assert!(
        requests
            .iter()
            .any(|request| { request.method == "DELETE" && request.path == exercise.delete_path })
    );
}
