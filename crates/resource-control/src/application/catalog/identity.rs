use super::{reserved_canonical_pointer, valid_json_pointer};
use crate::{CollectionShape, IdScope, ResourceType};
use anyhow::{Result, bail};
use std::collections::BTreeSet;

pub(super) fn validate(resource_type: &ResourceType, name: &str) -> Result<()> {
    let id = &resource_type.id;
    let Some(fields) = &id.pointers else {
        return Ok(());
    };
    if id.scope != IdScope::Universal {
        bail!("Resource Type {name} composite ID requires universal scope");
    }
    validate_fields(fields, &id.pointer, name)?;
    let ops = &resource_type.operations;
    if [&ops.create, &ops.update, &ops.upsert]
        .into_iter()
        .flatten()
        .filter_map(|op| op.bundle.as_ref())
        .any(|bundle| bundle.shape == CollectionShape::Map)
    {
        bail!("Resource Type {name} cannot use map bundles with composite IDs");
    }
    Ok(())
}

fn validate_fields(fields: &[String], wire: &str, name: &str) -> Result<()> {
    if fields.len() < 2 || fields.last().map(String::as_str) != Some(wire) {
        bail!(
            "Resource Type {name} composite ID requires multiple pointers ending with id.pointer"
        );
    }
    let mut seen = BTreeSet::new();
    for field in fields {
        if !top_level(field) || !seen.insert(field) {
            bail!("Resource Type {name} requires distinct top-level composite ID pointers");
        }
    }
    Ok(())
}

fn top_level(field: &str) -> bool {
    valid_json_pointer(field)
        && field.len() > 1
        && field
            .strip_prefix('/')
            .is_some_and(|segment| !segment.contains('/'))
        && !reserved_canonical_pointer(field)
}
