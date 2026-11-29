use super::persistence::{MutationOutcome, replace_observation};
use super::{Executor, failed_mutation};
use crate::canonical::{canonical_bytes, canonical_id, pointer_string, write_canonical_resource};
use crate::observe::{Observation, hash, load_observation};
use crate::reconcile::PushResult;
use crate::scheduler::PreparedResource;
use crate::scheduler::storage::sync_resource;
use crate::transport::{
    INTERNAL_GUARD_POINTER, OperationInput, RemoteResult, execute, outbound, remove_pointer,
};
use anyhow::{Context, Result};
use serde_json::Value;

struct ResourceResponse<'a> {
    value: &'a Value,
    guard: Option<String>,
}

impl Executor<'_> {
    pub(super) fn write_one(&self, task: &PreparedResource) -> PushResult {
        let key = task.key();
        if self.journal.completed(&key) {
            return task.report(self.environment, "resumed_success");
        }
        let outcome = self.journaled_mutation(&[key], || match request(self, task) {
            Err(error) => MutationOutcome::from_request_error(&error, "transformation_conflict"),
            Ok(RemoteResult::Success(values)) => self
                .persist_write(task, values)
                .map_or(MutationOutcome::PersistenceFailed, |()| {
                    MutationOutcome::Confirmed("success")
                }),
            Ok(failure) => {
                MutationOutcome::Unconfirmed(failed_mutation(failure, task.operation_kind))
            }
        });
        task.report(self.environment, outcome)
    }

    fn persist_write(&self, task: &PreparedResource, mut values: Vec<Value>) -> Result<()> {
        let response_guard = values
            .first()
            .and_then(|value| pointer_string(value, INTERNAL_GUARD_POINTER));
        for value in &mut values {
            remove_pointer(value, INTERNAL_GUARD_POINTER)?;
        }
        let response = single_response(task, &values).map(|value| ResourceResponse {
            value,
            guard: response_guard,
        });
        let _guard = self.persistence.lock().unwrap();
        if task.item.pending {
            self.persist_create(task, response.context("Create did not return a Resource")?)
        } else {
            update_observation(task, response)
        }
    }

    fn persist_create(
        &self,
        task: &PreparedResource,
        response: ResourceResponse<'_>,
    ) -> Result<()> {
        let id = canonical_id(response.value, &task.resource_type)
            .context("Create response has no Resource ID")?;
        let mut observation = load_observation(&task.observation_path)?;
        let pending = observation
            .resources
            .remove(&task.item.id)
            .context("pending Resource is absent from Observed State")?;
        let created = Observation {
            local_hash: hash(&canonical_bytes(response.value)?),
            local_value: Some(response.value.clone()),
            present: true,
            value: Some(response.value.clone()),
            guard: response.guard,
            ..pending
        };
        observation.resources.insert(id, created);
        let path = self.root.join(&task.item.path);
        write_canonical_resource(&path, response.value, &task.resource_type)?;
        sync_resource(&path)?;
        replace_observation(&task.observation_path, &observation)
    }
}

fn request(executor: &Executor<'_>, task: &PreparedResource) -> Result<RemoteResult> {
    let wire = outbound(&task.item.value, &task.resource_type, Some(&task.operation))?;
    let id = (!task.item.pending).then_some(task.item.id.as_str());
    let input = OperationInput {
        namespace: task.item.namespace.as_deref(),
        id,
        context: Some(&task.item.value),
        body: Some(std::slice::from_ref(&wire)),
        mutation: true,
        metadata_track: task.metadata_track,
        ..Default::default()
    };
    executor.mutation(
        task.operation.concurrency,
        task.operation.retry_safe && task.can_retry(),
        || {
            execute(
                &task.target,
                &task.app,
                &task.resource_type,
                &task.operation,
                input,
                &task.auth,
            )
        },
    )
}

fn single_response<'a>(task: &PreparedResource, values: &'a [Value]) -> Option<&'a Value> {
    match values {
        [value] if task.operation.consumes_response_body() => Some(value),
        _ => None,
    }
}

fn update_observation(
    task: &PreparedResource,
    response: Option<ResourceResponse<'_>>,
) -> Result<()> {
    let mut observation = load_observation(&task.observation_path)?;
    match response {
        Some(response) => {
            if let Some(entry) = observation.resources.get_mut(&task.item.id) {
                entry.value = Some(response.value.clone());
                entry.present = true;
                entry.guard = response.guard;
            }
        }
        None => {
            observation.resources.remove(&task.item.id);
        }
    }
    replace_observation(&task.observation_path, &observation)
}
