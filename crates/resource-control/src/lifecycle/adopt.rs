mod paths;

use super::LifecycleResult;
use crate::canonical::Selection;
use crate::observe::{RemoteDiscovery, RemoteEntry, discover_remote, reads, remote_query};
use crate::transport::{
    INTERNAL_GUARD_POINTER, OperationInput, RemoteResult, execute_retry_safe, remove_pointer,
};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::Path;

/// Adopt the selected remote Resources into the Project.
///
/// # Errors
///
/// Returns an error if an ID is missing or already managed, discovery or hydration
/// fails, or the Resources cannot be stored.
pub fn add_remote(
    root: &Path,
    selection: &Selection,
    provider: &BTreeMap<String, String>,
) -> Result<Vec<LifecycleResult>> {
    if selection.ids.is_empty() {
        bail!("Add requires at least one exact Resource ID");
    }
    // Serialize inventory checks and filename reservations with other local adopters.
    let _lock = crate::project::lock_project(&crate::git_root(root)?)?;
    let discovery = discover_remote(root, selection, provider)?;
    discovery.persist_baselines()?;
    let mut items = remote_query(&discovery, selection, true)?;
    for id in &selection.ids {
        if !items.iter().any(|r| &r.id == id) {
            bail!("selected remote Resource {id} was not found or is already managed");
        }
    }
    let inputs = individual_reads(&discovery, &mut items)?;
    reads::collect(discovery.project.max_requests, inputs, |item, gate| {
        hydrate(&discovery, item, gate)
    })?;
    paths::store_resources(&discovery, &items, selection)?;
    Ok(items.into_iter().map(added).collect())
}

fn individual_reads<'a>(
    discovery: &RemoteDiscovery,
    items: &'a mut [RemoteEntry],
) -> Result<Vec<&'a mut RemoteEntry>> {
    // remote_query sorts the selected, untracked IDs by collection.
    let mut inputs = Vec::new();
    for group in items.chunk_by_mut(|a, b| {
        a.target == b.target && a.namespace == b.namespace && a.resource_type == b.resource_type
    }) {
        let first = group.first().context("empty adoption group")?;
        let rt = discovery
            .application(&first.target)?
            .resource_type(&first.resource_type)?;
        if group.len() == 1 || !rt.operations.list.as_ref().is_some_and(|op| op.hydrates) {
            inputs.extend(group);
        }
    }
    Ok(inputs)
}

fn hydrate(
    discovery: &RemoteDiscovery,
    item: &mut RemoteEntry,
    gate: &reads::ReadGate,
) -> Result<()> {
    let root = &discovery.root;
    let project = &discovery.project;
    let target = project.target(&item.environment, &item.target)?;
    let session = discovery.session(&item.target)?;
    let rt = discovery
        .application(&item.target)?
        .resource_type(&item.resource_type)?;
    let metadata_track = crate::hints::resolve(
        root,
        project,
        &item.environment,
        &item.target,
        item.namespace.as_deref(),
        &item.resource_type,
    )?
    .track;
    if let Some(read) = &rt.operations.read {
        let _permit = gate.enter(read)?;
        let response = execute_retry_safe(
            target,
            &session.app,
            rt,
            read,
            OperationInput {
                namespace: item.namespace.as_deref(),
                id: Some(&item.id),
                context: Some(&item.value),
                metadata_track,
                ..Default::default()
            },
            &session.auth,
        )?;
        item.value = hydrated_resource(response, &item.id)?;
        remove_pointer(&mut item.value, INTERNAL_GUARD_POINTER)?;
    }
    Ok(())
}

fn added(item: RemoteEntry) -> LifecycleResult {
    LifecycleResult {
        environment: item.environment,
        target: item.target,
        namespace: item.namespace,
        resource_type: item.resource_type,
        id: item.id,
        outcome: "added".into(),
    }
}

fn hydrated_resource(response: RemoteResult, id: &str) -> Result<serde_json::Value> {
    match response {
        RemoteResult::Success(mut values) if values.len() == 1 => {
            values.pop().context("missing Resource in Read response")
        }
        RemoteResult::NotFound => bail!("selected remote Resource {id} disappeared during Add"),
        RemoteResult::Conflict => bail!("selected remote Resource {id} conflicted during Add"),
        RemoteResult::Retryable | RemoteResult::Uncertain => {
            bail!("selected remote Resource {id} could not be read safely")
        }
        RemoteResult::Failure(message) => {
            bail!("selected remote Resource {id} could not be read: {message}")
        }
        RemoteResult::Success(_) => {
            bail!("selected remote Resource {id} did not hydrate to one Resource")
        }
    }
}
