use crate::{ConcurrencyClass, Operation};
use anyhow::Result;
use rayon::prelude::*;
use std::sync::{Mutex, MutexGuard};

/// One gate per command, shared across all Targets and Resource Types.
pub(crate) struct ReadGate(Mutex<()>);

impl ReadGate {
    pub(crate) fn enter(&self, operation: &Operation) -> Result<Option<MutexGuard<'_, ()>>> {
        (operation.concurrency == ConcurrencyClass::Serial)
            .then(|| {
                self.0
                    .lock()
                    .map_err(|_| anyhow::anyhow!("serial Read lock poisoned"))
            })
            .transpose()
    }
}

pub(crate) fn collect<T: Send, R: Send>(
    limit: usize,
    inputs: Vec<T>,
    read: impl Fn(T, &ReadGate) -> Result<R> + Send + Sync,
) -> Result<Vec<R>> {
    let gate = ReadGate(Mutex::new(()));
    let workers = limit.min(inputs.len());
    if workers <= 1 {
        return inputs.into_iter().map(|input| read(input, &gate)).collect();
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()?;
    // Collect the indexed results before propagating errors so the first
    // failure follows input order even when a later request finishes first.
    let results: Vec<_> = pool.install(|| {
        inputs
            .into_par_iter()
            .map(|input| read(input, &gate))
            .collect()
    });
    results.into_iter().collect()
}
