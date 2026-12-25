mod batch;
mod deletion;
mod groups;
mod persistence;
mod resource;

use super::journal::{JournalFile, PushJournal};
use super::prepare::{PushPlan, PushScope};
use super::{
    GroupKey, PreparedDeletion, PreparedResource, WriteOperationKind, deletion_report, marker_group,
};
use crate::reconcile::PushResult;
use crate::transport::RemoteResult;
use crate::{Cardinality, ConcurrencyClass, ResourceType};
use anyhow::{Context, Result, bail};
use groups::{DependencyState, Groups};
use persistence::MutationOutcome;
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

pub(super) fn run(
    scope: &PushScope<'_>,
    plan: &mut PushPlan<'_>,
    journal: JournalFile,
) -> Result<()> {
    let total = plan
        .resources
        .len()
        .checked_add(plan.deletions.len())
        .context("too many Push tasks")?;
    let executor = Executor {
        root: scope.root,
        environment: scope.environment,
        journal: journal.prepare(plan.binding(), total)?,
        serial: Mutex::new(()),
        persistence: Mutex::new(()),
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(scope.project.max_requests)
        .build()?;
    let mut dependencies = DependencyState::new(std::mem::take(&mut plan.failed));
    executor.run_writes(&pool, plan, &mut dependencies)?;
    executor.run_deletions(
        std::mem::take(&mut plan.deletions),
        &mut dependencies,
        &mut plan.reports,
    )
}

struct Executor<'a> {
    root: &'a Path,
    environment: &'a str,
    journal: PushJournal,
    serial: Mutex<()>,
    persistence: Mutex<()>,
}

enum WriteJob {
    One(Box<PreparedResource>),
    Many(Vec<PreparedResource>),
}

impl Executor<'_> {
    fn run_writes(
        &self,
        pool: &rayon::ThreadPool,
        plan: &mut PushPlan<'_>,
        dependencies: &mut DependencyState,
    ) -> Result<()> {
        let mut groups = Groups::new(
            std::mem::take(&mut plan.resources),
            PreparedResource::group,
            |task, key| dependency_groups(key, &task.resource_type, &task.effective_resource_types),
        );
        let reports = &mut plan.reports;
        while !groups.is_empty() {
            groups.remove_blocked(dependencies, |task| {
                reports.push(task.report(self.environment, "blocked_dependency"));
            })?;
            let ready = groups.ready(dependencies);
            if ready.is_empty() && !groups.is_empty() {
                bail!("Resource Type dependency cycle prevents Push execution");
            }
            let jobs = groups.write_jobs(&ready)?;
            let results: Vec<_> = pool.install(|| {
                jobs.into_par_iter()
                    .map(|(key, job)| (key, self.run_job(job)))
                    .collect()
            });
            record_write_groups(dependencies, reports, ready, results);
        }
        Ok(())
    }

    fn run_job(&self, job: WriteJob) -> Vec<PushResult> {
        match job {
            WriteJob::One(task) => vec![self.write_one(&task)],
            WriteJob::Many(tasks) => self.write_batch(tasks),
        }
    }

    fn run_deletions(
        &self,
        tasks: Vec<PreparedDeletion>,
        dependencies: &mut DependencyState,
        reports: &mut Vec<PushResult>,
    ) -> Result<()> {
        let mut groups = Groups::new(
            tasks,
            |task| marker_group(&task.marker),
            |task, key| dependency_groups(key, &task.resource_type, &task.effective_resource_types),
        );
        while !groups.is_empty() {
            groups.remove_blocked(dependencies, |task| {
                reports.push(deletion_report(
                    self.environment,
                    &task.marker,
                    "blocked_dependency",
                ));
            })?;
            let ready = groups.ready(dependencies);
            if ready.is_empty() && !groups.is_empty() {
                bail!("Resource Type dependency cycle prevents deletion execution");
            }
            for key in ready {
                let mut ok = true;
                for task in groups.remove(&key)? {
                    let result = self.delete(&task);
                    ok &= matches!(
                        result.outcome.as_str(),
                        "deleted" | "already_absent" | "resumed_success"
                    );
                    reports.push(result);
                }
                dependencies.record(key, ok);
            }
        }
        Ok(())
    }

    fn serial_guard(
        &self,
        concurrency: ConcurrencyClass,
    ) -> Result<Option<std::sync::MutexGuard<'_, ()>>> {
        (concurrency == ConcurrencyClass::Serial)
            .then(|| {
                self.serial
                    .lock()
                    .map_err(|_| anyhow::anyhow!("serial mutation lock poisoned"))
            })
            .transpose()
    }

    fn mutation(
        &self,
        concurrency: ConcurrencyClass,
        retry_safe: bool,
        request: impl Fn() -> Result<RemoteResult>,
    ) -> Result<RemoteResult> {
        let attempt = || {
            let _guard = self.serial_guard(concurrency)?;
            request()
        };
        let attempts = if retry_safe { 3 } else { 1 };
        let mut result = attempt()?;
        for _ in 1..attempts {
            if !matches!(result, RemoteResult::Retryable | RemoteResult::Uncertain) {
                break;
            }
            result = attempt()?;
        }
        Ok(result)
    }
}

impl Groups<PreparedResource> {
    fn write_jobs(&mut self, ready: &[GroupKey]) -> Result<Vec<(GroupKey, WriteJob)>> {
        let mut jobs = Vec::new();
        for key in ready {
            let mut batches = BTreeMap::<_, Vec<_>>::new();
            for task in self.remove(key)? {
                match task.operation.cardinality {
                    Cardinality::One => jobs.push((key.clone(), WriteJob::One(Box::new(task)))),
                    Cardinality::Many => {
                        // Guarded writes can add a different request header value per Resource.
                        let batch_key = (task.operation_kind, task.operation.headers.clone());
                        batches.entry(batch_key).or_default().push(task);
                    }
                }
            }
            jobs.extend(
                batches
                    .into_values()
                    .map(|tasks| (key.clone(), WriteJob::Many(tasks))),
            );
        }
        Ok(jobs)
    }
}

fn record_write_groups(
    dependencies: &mut DependencyState,
    reports: &mut Vec<PushResult>,
    ready: Vec<GroupKey>,
    results: Vec<(GroupKey, Vec<PushResult>)>,
) {
    let mut group_ok: BTreeMap<_, _> = ready.into_iter().map(|key| (key, true)).collect();
    for (key, job_reports) in results {
        if job_reports.iter().any(|result| {
            !matches!(
                result.outcome.as_str(),
                "success" | "resumed_success" | "in_sync"
            )
        }) {
            group_ok.insert(key, false);
        }
        reports.extend(job_reports);
    }
    for (key, ok) in group_ok {
        dependencies.record(key, ok);
    }
}

fn dependency_groups(
    (target, namespace, _): &GroupKey,
    resource_type: &ResourceType,
    types: &BTreeMap<String, ResourceType>,
) -> Vec<GroupKey> {
    resource_type
        .dependencies
        .iter()
        .map(|dependency| {
            let namespace = namespace
                .clone()
                .filter(|_| types.get(dependency).is_some_and(|kind| kind.namespaced));
            (target.clone(), namespace, dependency.clone())
        })
        .collect()
}

fn write_outcome(
    request: Result<RemoteResult>,
    operation_kind: WriteOperationKind,
    persist: impl FnOnce(Vec<serde_json::Value>) -> Result<()>,
) -> MutationOutcome {
    let remote = match request {
        Ok(remote) => remote,
        Err(error) => {
            return MutationOutcome::from_request_error(&error, "transformation_conflict");
        }
    };
    MutationOutcome::Unconfirmed(match remote {
        RemoteResult::Success(values) => {
            return match persist(values) {
                Ok(()) => MutationOutcome::Confirmed("success"),
                Err(_) => MutationOutcome::PersistenceFailed,
            };
        }
        RemoteResult::Conflict => "conflict",
        RemoteResult::Uncertain | RemoteResult::Retryable
            if operation_kind == WriteOperationKind::Create =>
        {
            "creation_conflict"
        }
        RemoteResult::Uncertain => "uncertain",
        RemoteResult::Retryable | RemoteResult::Failure(_) => "failed",
        RemoteResult::NotFound => "not_found",
    })
}

#[cfg(test)]
mod tests {
    use super::{MutationOutcome, RemoteResult, WriteOperationKind, write_outcome};

    #[test]
    fn only_confirmed_writes_persist_and_creation_uncertainty_is_a_conflict() {
        for (remote, kind, expected) in [
            (
                RemoteResult::Uncertain,
                WriteOperationKind::Create,
                "creation_conflict",
            ),
            (
                RemoteResult::Retryable,
                WriteOperationKind::Create,
                "creation_conflict",
            ),
            (
                RemoteResult::Uncertain,
                WriteOperationKind::Update,
                "uncertain",
            ),
            (
                RemoteResult::Retryable,
                WriteOperationKind::Upsert,
                "failed",
            ),
        ] {
            let result = write_outcome(Ok(remote), kind, |_| panic!("unexpected persistence"));
            assert!(matches!(result, MutationOutcome::Unconfirmed(reason) if reason == expected));
        }
        let result = write_outcome(
            Ok(RemoteResult::Success(vec![])),
            WriteOperationKind::Update,
            |_| anyhow::bail!("write failed"),
        );
        assert!(matches!(result, MutationOutcome::PersistenceFailed));
    }
}
