use super::{RemoteDiscovery, list_operation, pagination};
use crate::canonical::{InventoryEntry, canonical_id};
use crate::transport::{OperationInput, RemoteResult, execute_retry_safe};
use crate::{Operation, ResourceType};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(in crate::observe) struct Hydration {
    pub(in crate::observe) hints: Arc<crate::hints::HintResolution>,
    pub(in crate::observe) value: Option<Value>,
}

pub(in crate::observe) fn inventory_values(
    discovery: &RemoteDiscovery,
    inventory: &[InventoryEntry],
) -> Result<Vec<Hydration>> {
    let mut values = Vec::with_capacity(inventory.len());
    // Inventory is sorted by Target, Namespace, Resource Type and Resource ID.
    for group in inventory.chunk_by(same_collection) {
        let first = group.first().context("empty inventory group")?;
        let rt = discovery
            .application(&first.target)?
            .resource_type(&first.resource_type)?;
        let collection = Collection {
            discovery,
            target: &first.target,
            name: &first.resource_type,
            rt,
        };
        let hints = Arc::new(collection.hints(first.namespace.as_deref())?);
        let mut listed =
            selected_values(&collection, group, first.namespace.as_deref(), hints.track)?;
        for item in group {
            values.push(Hydration {
                hints: hints.clone(),
                value: listed.remove(&item.id),
            });
        }
    }
    Ok(values)
}

fn same_collection(left: &InventoryEntry, right: &InventoryEntry) -> bool {
    left.target == right.target
        && left.namespace == right.namespace
        && left.resource_type == right.resource_type
}

fn selected_values(
    collection: &Collection<'_>,
    group: &[InventoryEntry],
    namespace: Option<&str>,
    track: bool,
) -> Result<BTreeMap<String, Value>> {
    let rt = collection.rt;
    if !rt.operations.list.as_ref().is_some_and(|op| op.hydrates) {
        return Ok(BTreeMap::new());
    }
    let ids: BTreeSet<_> = group
        .iter()
        .filter(|item| !item.pending)
        .map(|item| item.id.as_str())
        .collect();
    if ids.len() < 2 {
        return Ok(BTreeMap::new());
    }
    let values = match collection.read(namespace, track) {
        Ok(values) => values,
        // Isolate a malformed unrelated entry, or an unavailable bulk endpoint,
        // with targeted Reads. Never accept a partial collection.
        Err(error)
            if error.is::<ListRejected>() || crate::observe::is_transformation_conflict(&error) =>
        {
            return Ok(BTreeMap::new());
        }
        Err(error) => return Err(error),
    };
    index_selected(rt, &ids, values)
}

fn index_selected(
    rt: &ResourceType,
    ids: &BTreeSet<&str>,
    values: Vec<Value>,
) -> Result<BTreeMap<String, Value>> {
    let mut selected = BTreeMap::new();
    for value in values {
        let id = canonical_id(&value, rt).context("remote Resource has no configured identity")?;
        if ids.contains(id.as_str()) && selected.insert(id.clone(), value).is_some() {
            bail!("selected List Operation returned duplicate Resource ID {id}");
        }
    }
    Ok(selected)
}

#[derive(Debug)]
struct ListRejected(String);

impl std::fmt::Display for ListRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "List Operation failed: {}", self.0)
    }
}

impl std::error::Error for ListRejected {}

/// Shared transport path. Keep response-only guards until the caller decides
/// whether these values are for inventory display, adoption, or observation.
pub(super) struct Collection<'a> {
    pub(super) discovery: &'a RemoteDiscovery,
    pub(super) target: &'a str,
    pub(super) name: &'a str,
    pub(super) rt: &'a ResourceType,
}

impl Collection<'_> {
    pub(super) fn hints(&self, namespace: Option<&str>) -> Result<crate::hints::HintResolution> {
        let discovery = self.discovery;
        crate::hints::resolve(
            &discovery.root,
            &discovery.project,
            &discovery.environment,
            self.target,
            namespace,
            self.name,
        )
    }

    pub(super) fn read(&self, namespace: Option<&str>, track: bool) -> Result<Vec<Value>> {
        let input = OperationInput {
            namespace,
            metadata_track: track,
            ..Default::default()
        };
        pagination::read(list_operation(self.rt)?, |op| self.read_page(op, input))
    }

    fn read_page(
        &self,
        operation: &Operation,
        input: OperationInput<'_>,
    ) -> Result<Option<Vec<Value>>> {
        let session = self.discovery.session(self.target)?;
        let target = self
            .discovery
            .project
            .target(&self.discovery.environment, self.target)?;
        match execute_retry_safe(
            target,
            &session.app,
            self.rt,
            operation,
            input,
            &session.auth,
        )? {
            RemoteResult::Success(values) => Ok(Some(values)),
            RemoteResult::NotFound => Ok(None),
            RemoteResult::Conflict => bail!("List Operation reported conflict"),
            RemoteResult::Retryable | RemoteResult::Uncertain => {
                bail!("List Operation failed transiently")
            }
            RemoteResult::Failure(message) => Err(ListRejected(message).into()),
        }
    }
}
