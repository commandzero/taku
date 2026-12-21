mod paths;

use super::LifecycleResult;
use crate::canonical::Selection;
use crate::observe::{RemoteDiscovery, RemoteEntry, discover_remote, reads, remote_query};
use crate::transport::{
    INTERNAL_GUARD_POINTER, OperationInput, RemoteResult, execute_retry_safe, remove_pointer,
};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::path::Path;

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
    let items = remote_query(&discovery, selection, true)?;
    for id in &selection.ids {
        if !items.iter().any(|r| &r.id == id) {
            bail!("selected remote Resource {id} was not found or is already managed");
        }
    }
    let multiple = items.len() > 1;
    let items = reads::collect(discovery.project.max_requests, items, |item, gate| {
        hydrate(&discovery, item, gate, multiple)
    })?;
    paths::store_resources(&discovery, &items, selection)?;
    Ok(items.into_iter().map(added).collect())
}

fn hydrate(
    discovery: &RemoteDiscovery,
    mut item: RemoteEntry,
    gate: &reads::ReadGate,
    multiple: bool,
) -> Result<RemoteEntry> {
    let root = &discovery.root;
    let project = &discovery.project;
    let target = &project.environments[&item.environment].targets[&item.target];
    let session = &discovery.sessions[&item.target];
    let rt = &discovery.resolved[&item.target].resource_types[&item.resource_type];
    if multiple && rt.operations.list.as_ref().is_some_and(|op| op.hydrates) {
        return Ok(item);
    }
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
        let _permit = gate.enter(read);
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
    Ok(item)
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
        RemoteResult::Success(mut values) if values.len() == 1 => Ok(values.pop().unwrap()),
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
