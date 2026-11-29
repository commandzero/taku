use super::Executor;
use super::persistence::MutationOutcome;
use crate::ConcurrencyClass;
use crate::reconcile::PushResult;
use crate::scheduler::storage::sync_parent;
use crate::scheduler::{PreparedDeletion, deletion_report};
use crate::transport::{OperationInput, RemoteResult, execute_retry_safe};
use anyhow::Result;
use std::fs;
use std::path::Path;

impl Executor<'_> {
    pub(super) fn delete(&self, task: &PreparedDeletion) -> PushResult {
        let keys = [task.key()];
        let outcome = if self.journal.completed(&keys[0]) {
            "resumed_success"
        } else if task.remote_absent {
            self.consume_absent_marker(task, &keys)
        } else {
            self.journaled_mutation(&keys, || self.delete_remote(task))
        };
        deletion_report(self.environment, &task.marker, outcome)
    }

    fn consume_absent_marker(&self, task: &PreparedDeletion, keys: &[String]) -> &'static str {
        if remove_marker(&task.path).is_err() {
            return "failed";
        }
        self.journal.finish(keys, true).map_or(
            PushResult::JOURNAL_PERSISTENCE_FAILED,
            |()| "already_absent",
        )
    }

    fn delete_remote(&self, task: &PreparedDeletion) -> MutationOutcome {
        match self.request_deletion(task) {
            Ok(RemoteResult::Success(_) | RemoteResult::NotFound) => {
                match remove_marker(&task.path) {
                    Ok(()) => MutationOutcome::Confirmed("deleted"),
                    Err(_) => MutationOutcome::PersistenceFailed,
                }
            }
            Ok(RemoteResult::Conflict) => MutationOutcome::Unconfirmed("deletion_conflict"),
            Ok(RemoteResult::Uncertain | RemoteResult::Retryable) => {
                MutationOutcome::Unconfirmed("uncertain")
            }
            Ok(RemoteResult::Failure(_)) => MutationOutcome::Unconfirmed("failed"),
            Err(error) => MutationOutcome::from_request_error(&error, "failed"),
        }
    }

    fn request_deletion(&self, task: &PreparedDeletion) -> Result<RemoteResult> {
        let parameters = task.marker_parameters();
        let _guard = (task.delete.concurrency == ConcurrencyClass::Serial)
            .then(|| self.serial.lock().unwrap());
        execute_retry_safe(
            &task.target,
            &task.app,
            &task.resource_type,
            &task.delete,
            OperationInput {
                namespace: task.marker.namespace.as_deref(),
                id: Some(&task.marker.id),
                context: Some(&parameters),
                mutation: true,
                ..Default::default()
            },
            &task.auth,
        )
    }
}

fn remove_marker(path: &Path) -> Result<()> {
    fs::remove_file(path)?;
    sync_parent(path)
}
