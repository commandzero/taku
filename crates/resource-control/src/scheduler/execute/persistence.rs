use super::Executor;
use crate::observe::{ObservationFile, is_transformation_conflict};
use crate::reconcile::PushResult;
use crate::scheduler::storage::{publish, sync_parent};
use anyhow::{Error, Result};
use std::path::Path;

pub(super) enum MutationOutcome {
    Confirmed(&'static str),
    Unconfirmed(&'static str),
    PersistenceFailed,
}

impl MutationOutcome {
    pub(super) fn from_request_error(error: &Error, failure: &'static str) -> Self {
        // Transport marks response transformation errors after a successful mutation.
        if is_transformation_conflict(error) {
            Self::PersistenceFailed
        } else {
            Self::Unconfirmed(failure)
        }
    }
}

pub(super) fn replace_observation(path: &Path, observation: &ObservationFile) -> Result<()> {
    publish(path, &serde_yaml::to_string(observation)?)?;
    sync_parent(path)
}

impl Executor<'_> {
    pub(super) fn journaled_mutation(
        &self,
        keys: &[String],
        action: impl FnOnce() -> MutationOutcome,
    ) -> &'static str {
        if self.journal.begin(keys).is_err() {
            return PushResult::JOURNAL_PERSISTENCE_FAILED;
        }
        match action() {
            MutationOutcome::Confirmed(outcome) => match self.journal.finish(keys, true) {
                Ok(()) => outcome,
                Err(_) => PushResult::REMOTE_SUCCESS_LOCAL_PERSISTENCE_FAILED,
            },
            MutationOutcome::Unconfirmed(outcome) => match self.journal.finish(keys, false) {
                Ok(()) => outcome,
                Err(_) => PushResult::JOURNAL_PERSISTENCE_FAILED,
            },
            MutationOutcome::PersistenceFailed => {
                PushResult::REMOTE_SUCCESS_LOCAL_PERSISTENCE_FAILED
            }
        }
    }
}
