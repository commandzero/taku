mod adopt;
mod deletion;
mod promotion;

pub use adopt::add_remote;
pub use deletion::{DeletionMarker, deletion_markers};
pub use promotion::{PromotionResult, promote_projects};

use crate::canonical::{InventoryEntry, Selection, list_inventory, remove_canonical_resource};
use crate::observe::{binding, cache_path, load_observation};
use crate::project::current_environment;
use crate::{SCHEMA_VERSION, git_root, load_project};
use anyhow::{Context, Result, ensure};
use deletion::MarkerScan;
use serde::Serialize;
use std::fs;
use std::path::Path;

#[derive(Clone, Debug, Serialize)]
pub struct LifecycleResult {
    pub environment: String,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(rename = "type")]
    pub resource_type: String,
    pub id: String,
    pub outcome: String,
}

/// Replace selected Resources with guarded Deletion Markers.
///
/// # Errors
///
/// Returns an error if selection or guard validation fails or the local files cannot be
/// updated.
pub fn remove(root: &Path, selection: &Selection) -> Result<Vec<LifecycleResult>> {
    let root = git_root(root)?;
    let _paths = crate::project::guard_resource_paths(&root)?;
    let project = load_project(&root)?;
    let environment = current_environment(&root, &project, selection.environment.as_deref())?;
    let inventory = list_inventory(&root, selection)?;
    let guards = inventory
        .iter()
        .map(|item| deletion_guard(&root, &project, item))
        .collect::<Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (item, guard) in inventory.into_iter().zip(guards) {
        let source = root.join(&item.path);
        let marker_path = source.with_extension("delete.yaml");
        let marker = DeletionMarker {
            schema_version: SCHEMA_VERSION,
            environment: environment.clone(),
            target: item.target.clone(),
            namespace: item.namespace.clone(),
            resource_type: item.resource_type.clone(),
            id: item.id.clone(),
            parameters: item
                .value
                .as_object()
                .into_iter()
                .flat_map(|value| value.iter())
                .filter_map(|(key, value)| {
                    value.as_str().map(|value| (key.clone(), value.to_owned()))
                })
                .collect(),
            guard,
            source_path: item.path.clone(),
        };
        fs::write(&marker_path, serde_yaml::to_string(&marker)?)?;
        remove_canonical_resource(&source)?;
        out.push(LifecycleResult {
            environment: environment.clone(),
            target: item.target,
            namespace: item.namespace,
            resource_type: item.resource_type,
            id: item.id,
            outcome: "marked_for_deletion".into(),
        });
    }
    Ok(out)
}

fn deletion_guard(root: &Path, project: &crate::Project, item: &InventoryEntry) -> Result<String> {
    let target = project.target(&item.environment, &item.target)?;
    let app = crate::application::load_installed(root, &target.application)?;
    let namespace = item.namespace.as_deref();
    let observation = load_observation(&cache_path(
        root,
        &item.environment,
        &item.target,
        namespace,
        &item.resource_type,
    ))?;
    let expected = binding(
        root,
        project,
        &item.environment,
        &item.target,
        &app,
        namespace,
        &item.resource_type,
    )?;
    ensure!(
        observation.binding == expected,
        "Observed State is structurally invalid; run `taku fetch`"
    );
    let observed = observation
        .resources
        .get(&item.id)
        .context("Deletion Marker requires Observed State; run `taku fetch`")?;
    observed
        .guard
        .clone()
        .context("Deletion Marker requires a present observed identity guard")
}

/// Stop managing the selected Resources or Deletion Markers.
///
/// # Errors
///
/// Returns an error if the selection is invalid or the local files cannot be read or
/// removed.
pub fn forget(root: &Path, selection: &Selection) -> Result<Vec<LifecycleResult>> {
    let root = git_root(root)?;
    let _paths = crate::project::guard_resource_paths(&root)?;
    let project = load_project(&root)?;
    let environment = current_environment(&root, &project, selection.environment.as_deref())?;
    let mut out = Vec::new();
    for item in list_inventory(&root, selection)? {
        remove_canonical_resource(&root.join(&item.path))?;
        out.push(LifecycleResult {
            environment: environment.clone(),
            target: item.target,
            namespace: item.namespace,
            resource_type: item.resource_type,
            id: item.id,
            outcome: "forgotten".into(),
        });
    }
    let scan = MarkerScan {
        root: &root,
        project: &project,
        environment: &environment,
        selection,
    };
    scan.visit(|path, marker| {
        fs::remove_file(path)?;
        out.push(LifecycleResult {
            environment: marker.environment,
            target: marker.target,
            namespace: marker.namespace,
            resource_type: marker.resource_type,
            id: marker.id,
            outcome: "forgotten".into(),
        });
        Ok(())
    })?;
    Ok(out)
}

/// Promote Resources through the configured Environment mappings.
///
/// # Errors
///
/// Returns an error if the mapping cannot be resolved or the selected Resources cannot
/// be read or copied.
pub fn promote(
    root: &Path,
    from_environment: Option<&str>,
    to_environment: Option<&str>,
    from_target: Option<&str>,
    to_target: Option<&str>,
) -> Result<Vec<PromotionResult>> {
    promotion::promote(
        root,
        (from_environment, to_environment),
        (from_target, to_target),
    )
}
