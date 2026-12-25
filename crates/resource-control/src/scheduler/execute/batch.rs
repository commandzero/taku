use super::persistence::replace_observation;
use super::{Executor, write_outcome};
use crate::observe::load_observation;
use crate::reconcile::PushResult;
use crate::scheduler::PreparedResource;
use crate::transport::{OperationInput, RemoteResult, execute, outbound};
use anyhow::Result;
use std::collections::{BTreeMap, btree_map::Entry};

impl Executor<'_> {
    pub(super) fn write_batch(&self, tasks: Vec<PreparedResource>) -> Vec<PushResult> {
        let mut reports = Vec::new();
        let mut pending = Vec::new();
        for task in tasks {
            match self.journal.completed(&task.key()) {
                Ok(true) => reports.push(task.report(self.environment, "resumed_success")),
                Ok(false) => pending.push(task),
                Err(_) => reports
                    .push(task.report(self.environment, PushResult::JOURNAL_PERSISTENCE_FAILED)),
            }
        }
        let Some(first) = pending.first() else {
            return reports;
        };
        let keys: Vec<_> = pending.iter().map(PreparedResource::key).collect();
        let outcome = self.journaled_mutation(&keys, || {
            write_outcome(
                batch_request(self, first, &pending),
                first.operation_kind,
                |_| self.persist_batch(&pending),
            )
        });
        reports.extend(
            pending
                .iter()
                .map(|task| task.report(self.environment, outcome)),
        );
        reports
    }

    fn persist_batch(&self, pending: &[PreparedResource]) -> Result<()> {
        if pending.iter().any(|task| task.item.pending) {
            anyhow::bail!("cannot persist server-assigned IDs from a batch response");
        }
        let _guard = self
            .persistence
            .lock()
            .map_err(|_| anyhow::anyhow!("observation persistence lock poisoned"))?;
        let mut observations = BTreeMap::new();
        for task in pending {
            let observation = match observations.entry(&task.observation_path) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(load_observation(&task.observation_path)?),
            };
            observation.resources.remove(&task.item.id);
        }
        for (path, observation) in observations {
            replace_observation(path, &observation)?;
        }
        Ok(())
    }
}

fn batch_request(
    executor: &Executor<'_>,
    first: &PreparedResource,
    tasks: &[PreparedResource],
) -> Result<RemoteResult> {
    let wires = tasks
        .iter()
        .map(|task| outbound(&task.item.value, &task.resource_type, Some(&task.operation)))
        .collect::<Result<Vec<_>>>()?;
    let ids = tasks
        .iter()
        .map(|task| task.item.id.clone())
        .collect::<Vec<_>>();
    let input = OperationInput {
        namespace: first.item.namespace.as_deref(),
        context: Some(&first.item.value),
        body: Some(&wires),
        resource_ids: Some(&ids),
        mutation: true,
        metadata_track: first.metadata_track,
        ..Default::default()
    };
    let retry_safe = first.operation.retry_safe && tasks.iter().all(PreparedResource::can_retry);
    executor.mutation(first.operation.concurrency, retry_safe, || {
        execute(
            &first.target,
            &first.app,
            &first.resource_type,
            &first.operation,
            input,
            &first.auth,
        )
    })
}
