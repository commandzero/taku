use super::discovery::{RemoteDiscovery, discover_remote};
use super::{
    FetchResult, Observation, ObservationFile, binding, cache_path, hash,
    is_transformation_conflict, load_observation, reads, save_observation,
};
use crate::canonical::{
    InventoryEntry, Selection, canonical_bytes, list_inventory_with_resolved, pointer_string,
};
use crate::lifecycle::{DeletionMarker, deletion_markers};
use crate::provider::SecretFields;
use crate::resolution::ResolvedApplication;
use crate::transport::{
    INTERNAL_GUARD_POINTER, OperationInput, RemoteResult, execute_retry_safe, remove_pointer,
};
use crate::{ApplicationDefinition, Operation, ResourceType, SCHEMA_VERSION, TargetConfig};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde_json::Value;
use std::collections::{BTreeMap, btree_map::Entry};
use std::path::{Path, PathBuf};

fn requires_pull_after_configuration_change(
    previous: Option<&Observation>,
    hints: &crate::hints::HintResolution,
    current_binding: &str,
    structural_binding_changed: bool,
) -> bool {
    previous.is_some_and(|observation| {
        observation.requires_pull
            || structural_binding_changed
            || observation.hint_binding.as_ref().map_or_else(
                || hints.target_bytes.is_some() || hints.resource_bytes.is_some(),
                |binding| binding != current_binding,
            )
    })
}

/// Refresh Observed State for selected Resources and Deletion Markers.
///
/// # Errors
///
/// Returns an error if discovery, inventory, or cache processing fails. Individual read
/// outcomes are reported per Resource.
pub fn fetch(
    root: &Path,
    selection: &Selection,
    cli_provider: &BTreeMap<String, String>,
) -> Result<Vec<FetchResult>> {
    let _paths = crate::project::guard_resource_paths(&crate::git_root(root)?)?;
    let discovery = discover_remote(root, selection, cli_provider)?;
    let inventory =
        list_inventory_with_resolved(&discovery.root, selection, Some(&discovery.resolved))?;
    discovery.persist_baselines()?;
    let markers = deletion_markers(&discovery.root, selection)?;
    let listed = super::query::inventory_values(&discovery, &inventory)?;
    let inputs = inventory
        .iter()
        .map(Input::Resource)
        .zip(listed.into_iter().map(Some))
        .chain(
            markers
                .iter()
                .map(|(path, marker)| (Input::Marker(path, marker), None)),
        )
        .collect();
    let results = reads::collect(
        discovery.project.max_requests,
        inputs,
        |(input, listed), gate| Fetched::read(&discovery, input, listed, gate),
    )?;
    let mut cache = FetchCache::default();
    let mut reports = Vec::with_capacity(results.len());
    for result in results {
        reports.push(cache.observe(&discovery, result)?);
    }
    cache.save()?;
    reports.sort_by(|a, b| {
        (&a.environment, &a.target, &a.resource_type, &a.id).cmp(&(
            &b.environment,
            &b.target,
            &b.resource_type,
            &b.id,
        ))
    });
    Ok(reports)
}

enum Input<'a> {
    Resource(&'a InventoryEntry),
    Marker(&'a Path, &'a DeletionMarker),
}

struct Identity<'a> {
    target: &'a str,
    namespace: Option<&'a str>,
    resource_type: &'a str,
    id: &'a str,
}

impl Input<'_> {
    fn identity(&self) -> Identity<'_> {
        match self {
            Self::Resource(item) => Identity {
                target: &item.target,
                namespace: item.namespace.as_deref(),
                resource_type: &item.resource_type,
                id: &item.id,
            },
            Self::Marker(_, marker) => Identity {
                target: &marker.target,
                namespace: marker.namespace.as_deref(),
                resource_type: &marker.resource_type,
                id: &marker.id,
            },
        }
    }

    fn context(&self) -> std::borrow::Cow<'_, Value> {
        match self {
            Self::Resource(item) => std::borrow::Cow::Borrowed(&item.value),
            Self::Marker(_, marker) => std::borrow::Cow::Owned(Value::Object(
                marker
                    .parameters
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                    .collect(),
            )),
        }
    }

    fn local_state(
        &self,
        root: &Path,
        previous: Option<&Observation>,
        requires_pull: bool,
    ) -> Result<(String, Option<Value>, String)> {
        match self {
            Self::Resource(item) => {
                let current_hash = hash(&canonical_bytes(&item.value)?);
                let (hash, value) = match previous.filter(|_| requires_pull) {
                    Some(previous) => (previous.local_hash.clone(), previous.local_value.clone()),
                    None => (current_hash, Some(item.value.clone())),
                };
                Ok((hash, value, item.path.clone()))
            }
            Self::Marker(path, marker) => Ok((
                hash(marker.guard.as_bytes()),
                None,
                path.strip_prefix(root)?.display().to_string(),
            )),
        }
    }

    const fn read_error(&self) -> &'static str {
        match self {
            Self::Resource(_) => "selected Resource Type has no Read Operation",
            Self::Marker(..) => "Deletion Marker Resource Type has no Read Operation",
        }
    }
}

#[derive(Default)]
struct FetchCache {
    groups: BTreeMap<PathBuf, ObservationGroup>,
}

struct ObservationGroup {
    file: ObservationFile,
    binding: String,
    binding_changed: bool,
}

struct Fetched<'a> {
    input: Input<'a>,
    hints: std::sync::Arc<crate::hints::HintResolution>,
    remote: Result<RemoteResult>,
}

impl<'a> Fetched<'a> {
    fn read(
        discovery: &RemoteDiscovery,
        input: Input<'a>,
        listed: Option<super::query::Hydration>,
        gate: &reads::ReadGate,
    ) -> Result<Self> {
        let identity = input.identity();
        let (hints, value) = match listed {
            Some(listed) => (listed.hints, listed.value),
            None => (
                std::sync::Arc::new(crate::hints::resolve(
                    &discovery.root,
                    &discovery.project,
                    &discovery.environment,
                    identity.target,
                    identity.namespace,
                    identity.resource_type,
                )?),
                None,
            ),
        };
        let remote = if let Some(value) = value {
            Ok(RemoteResult::Success(vec![value]))
        } else {
            let read = RemoteRead::for_input(discovery, &input)?;
            let _permit = gate.enter(read.operation)?;
            read.execute(&input, hints.track)
        };
        Ok(Self {
            input,
            hints,
            remote,
        })
    }
}

impl FetchCache {
    fn observe(&mut self, discovery: &RemoteDiscovery, result: Fetched<'_>) -> Result<FetchResult> {
        let Fetched {
            input,
            hints,
            remote,
        } = result;
        let identity = input.identity();
        let app = &discovery.session(identity.target)?.app;
        let hint_binding = hash(&hints.binding_material(&discovery.root)?);
        let remote = match remote {
            Ok(remote) => remote,
            Err(error) if is_transformation_conflict(&error) => {
                return Ok(identity.report(&discovery.environment, "transformation_conflict"));
            }
            Err(error) => return Err(error),
        };
        let (mut value, outcome) = read_outcome(remote, identity.id)?;
        let group = self.group(discovery, &identity, app)?;
        let previous = group.file.resources.get(identity.id);
        let requires_pull = requires_pull_after_configuration_change(
            previous,
            &hints,
            &hint_binding,
            group.binding_changed,
        );
        group.refresh(discovery.application(identity.target)?);
        let previous = group.file.resources.get(identity.id);
        let (local_hash, local_value, path) =
            input.local_state(&discovery.root, previous, requires_pull)?;
        let guard = extract_guard(&mut value)?;
        group.file.resources.insert(
            identity.id.to_owned(),
            Observation {
                local_hash,
                local_value,
                path,
                present: value.is_some(),
                value,
                guard,
                requires_pull,
                hint_binding: Some(hint_binding),
            },
        );
        Ok(identity.report(&discovery.environment, outcome))
    }

    fn group(
        &mut self,
        discovery: &RemoteDiscovery,
        identity: &Identity<'_>,
        app: &ApplicationDefinition,
    ) -> Result<&mut ObservationGroup> {
        let path = cache_path(
            &discovery.root,
            &discovery.environment,
            identity.target,
            identity.namespace,
            identity.resource_type,
        );
        Ok(match self.groups.entry(path) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let group = ObservationGroup::load(entry.key(), discovery, identity, app)?;
                entry.insert(group)
            }
        })
    }

    fn save(self) -> Result<()> {
        for (path, group) in self.groups {
            save_observation(&path, &group.file)?;
        }
        Ok(())
    }
}

impl ObservationGroup {
    fn load(
        path: &Path,
        discovery: &RemoteDiscovery,
        identity: &Identity<'_>,
        app: &ApplicationDefinition,
    ) -> Result<Self> {
        let binding = binding(
            &discovery.root,
            &discovery.project,
            &discovery.environment,
            identity.target,
            app,
            identity.namespace,
            identity.resource_type,
        )?;
        let resolved = discovery.application(identity.target)?;
        let mut file = if path.exists() {
            load_observation(path)?
        } else {
            ObservationFile {
                schema_version: SCHEMA_VERSION,
                observed_at: Utc::now(),
                binding: binding.clone(),
                application_version: resolved.application_version.clone(),
                catalog_version: resolved.catalog_version.clone(),
                definitions: BTreeMap::new(),
                identity_pointers: None,
                resources: BTreeMap::new(),
            }
        };
        // A legacy raw ID may itself look like a new composite key. A partial
        // Fetch must never rebind unselected entries from another ID scheme.
        let pointers = &resolved.resource_type(identity.resource_type)?.id.pointers;
        if &file.identity_pointers != pointers {
            file.resources.clear();
            file.identity_pointers.clone_from(pointers);
        }
        Ok(Self {
            binding_changed: file.binding != binding,
            file,
            binding,
        })
    }

    fn refresh(&mut self, resolved: &ResolvedApplication) {
        self.file.observed_at = Utc::now();
        self.file.binding.clone_from(&self.binding);
        self.file
            .application_version
            .clone_from(&resolved.application_version);
        self.file
            .catalog_version
            .clone_from(&resolved.catalog_version);
        self.file.definitions.clone_from(&resolved.selected);
    }
}

impl Identity<'_> {
    fn report(&self, environment: &str, outcome: &str) -> FetchResult {
        FetchResult {
            environment: environment.to_owned(),
            target: self.target.to_owned(),
            namespace: self.namespace.map(str::to_owned),
            resource_type: self.resource_type.to_owned(),
            id: self.id.to_owned(),
            outcome: outcome.into(),
        }
    }
}

struct RemoteRead<'a> {
    target: &'a TargetConfig,
    app: &'a ApplicationDefinition,
    resource_type: &'a ResourceType,
    operation: &'a Operation,
    auth: &'a SecretFields,
}

impl<'a> RemoteRead<'a> {
    fn for_input(discovery: &'a RemoteDiscovery, input: &Input<'_>) -> Result<Self> {
        let identity = input.identity();
        let target = discovery
            .project
            .target(&discovery.environment, identity.target)?;
        let resource_type = discovery
            .application(identity.target)?
            .resource_type(identity.resource_type)?;
        let operation = resource_type
            .operations
            .read
            .as_ref()
            .context(input.read_error())?;
        let session = discovery.session(identity.target)?;
        Ok(Self {
            target,
            app: &session.app,
            resource_type,
            operation,
            auth: &session.auth,
        })
    }

    fn execute(&self, input: &Input<'_>, metadata_track: bool) -> Result<RemoteResult> {
        let identity = input.identity();
        if matches!(input, Input::Resource(item) if item.pending) {
            return Ok(RemoteResult::NotFound);
        }
        let context = input.context();
        execute_retry_safe(
            self.target,
            self.app,
            self.resource_type,
            self.operation,
            OperationInput {
                namespace: identity.namespace,
                id: Some(identity.id),
                context: Some(&context),
                metadata_track,
                ..OperationInput::default()
            },
            self.auth,
        )
    }
}

fn read_outcome(remote: RemoteResult, id: &str) -> Result<(Option<Value>, &'static str)> {
    match remote {
        RemoteResult::Success(mut values) if values.len() == 1 => Ok((values.pop(), "observed")),
        RemoteResult::NotFound => Ok((None, "absent")),
        RemoteResult::Conflict => bail!("Read Operation reported a conflict for {id}"),
        RemoteResult::Retryable | RemoteResult::Uncertain => {
            bail!("Read Operation failed transiently for {id}")
        }
        RemoteResult::Failure(message) => bail!("Read Operation failed for {id}: {message}"),
        RemoteResult::Success(_) => bail!("One Read Operation returned multiple Resources"),
    }
}

fn extract_guard(value: &mut Option<Value>) -> Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    let guard = pointer_string(value, INTERNAL_GUARD_POINTER)
        .unwrap_or_else(|| hash(&canonical_bytes(value).unwrap_or_default()));
    remove_pointer(value, INTERNAL_GUARD_POINTER)?;
    Ok(Some(guard))
}
