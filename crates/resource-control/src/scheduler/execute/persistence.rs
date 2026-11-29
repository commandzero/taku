use super::Executor;
use crate::observe::{ObservationFile, save_observation};
use crate::reconcile::PushResult;
use anyhow::Result;
use std::fs;
use std::path::Path;

pub(super) enum MutationOutcome {
    Confirmed(&'static str),
    Unconfirmed(&'static str),
    PersistenceFailed,
}

pub(super) fn replace_observation(path: &Path, observation: &ObservationFile) -> Result<()> {
    let staging = path.with_extension("next");
    save_observation(&staging, observation)?;
    fs::rename(staging, path)?;
    Ok(())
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
