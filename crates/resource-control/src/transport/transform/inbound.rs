use super::super::pointers::{array_slot_mut, insert_pointer, remove_pointer};
use crate::canonical::sort_value;
use crate::{ResourceType, Transformation};
use anyhow::{Context, Result, bail};
use serde_json::Value;

pub(crate) fn inbound(
    value: &Value,
    resource_type: &ResourceType,
    metadata_track: bool,
) -> Result<Value> {
    let mut resource = InboundResource {
        value: value.clone(),
        omitted: Value::Null,
    };
    let sensitive_fields = &resource_type.sensitive_fields;
    if !resource_type.transformations.is_empty() {
        for pointer in sensitive_fields {
            resource.omit_field(pointer)?;
        }
        for transformation in &resource_type.transformations {
            resource.apply(transformation)?;
        }
    }
    let untracked_metadata = resource_type
        .metadata
        .iter()
        .filter(|_| !metadata_track)
        .flat_map(|metadata| &metadata.fields);
    for pointer in sensitive_fields.iter().chain(untracked_metadata) {
        resource.omit_field(pointer)?;
    }
    compact_arrays(&mut resource.value, &resource.omitted)?;
    Ok(resource.value)
}

struct InboundResource {
    value: Value,
    // A separate document shape carries omitted array slots through transformations.
    // Compacting those slots at the end keeps sensitive pointers from shifting each other.
    omitted: Value,
}

impl InboundResource {
    fn omit_field(&mut self, pointer: &str) -> Result<()> {
        let Some(slot) = array_slot_mut(&mut self.value, pointer)? else {
            return self.remove(pointer);
        };
        *slot = Value::Null;
        if self.omitted.is_null() {
            self.omitted = document_shape(&self.value);
        }
        let mark = array_slot_mut(&mut self.omitted, pointer)?
            .context("omitted array slot is missing from the response shape")?;
        *mark = Value::Bool(true);
        Ok(())
    }

    fn apply(&mut self, transformation: &Transformation) -> Result<()> {
        match transformation {
            Transformation::Extract { pointer } => self.extract(pointer),
            Transformation::Remove { pointer } => self.remove(pointer),
            Transformation::Insert { pointer, value } => {
                self.insert(pointer, value.clone(), Value::Null)
            }
            Transformation::EmbeddedJson { pointer } => self.decode_embedded_json(pointer),
            Transformation::SingletonMap {
                pointer,
                key_pointer,
                value_pointer,
            } => self.unpack_singleton_map(pointer, key_pointer, value_pointer),
            // Keep embedded YAML as source text to preserve comments and formatting.
            Transformation::Omit { .. } | Transformation::EmbeddedYaml { .. } => Ok(()),
        }
    }

    fn extract(&mut self, pointer: &str) -> Result<()> {
        self.omitted = self.take_omissions(pointer);
        if self.omitted == Value::Bool(true) {
            bail!("Transformation extraction did not match");
        }
        self.value = self
            .value
            .pointer_mut(pointer)
            .map(Value::take)
            .context("Transformation extraction did not match")?;
        Ok(())
    }

    fn remove(&mut self, pointer: &str) -> Result<()> {
        remove_pointer(&mut self.value, pointer)?;
        remove_pointer(&mut self.omitted, pointer)
    }

    fn insert(&mut self, pointer: &str, value: Value, omitted: Value) -> Result<()> {
        if !self.omitted.is_null() || !omitted.is_null() {
            let omitted = if omitted.is_null() {
                document_shape(&value)
            } else {
                omitted
            };
            insert_pointer(&mut self.omitted, pointer, omitted)?;
        }
        insert_pointer(&mut self.value, pointer, value)
    }

    fn decode_embedded_json(&mut self, pointer: &str) -> Result<()> {
        if let Some(text) = self.value.pointer(pointer).and_then(Value::as_str) {
            let parsed = crate::extended_json::decode(text)
                .map_err(|_| anyhow::anyhow!("embedded JSON is malformed"))?;
            self.insert(pointer, sort_value(&parsed), Value::Null)?;
        }
        Ok(())
    }

    fn unpack_singleton_map(
        &mut self,
        pointer: &str,
        key_pointer: &str,
        value_pointer: &str,
    ) -> Result<()> {
        let singleton = self
            .value
            .pointer(pointer)
            .and_then(Value::as_object)
            .context("Singleton Map input is not an object")?;
        if singleton.len() != 1 {
            bail!("Singleton Map input must contain exactly one entry");
        }
        let (key, document) = singleton
            .iter()
            .next()
            .context("Singleton Map input is empty")?;
        let (key, document) = (key.clone(), document.clone());
        let omitted = self
            .take_omissions(pointer)
            .get_mut(&key)
            .map(Value::take)
            .unwrap_or_default();
        self.remove(pointer)?;
        self.insert(key_pointer, Value::String(key), Value::Null)?;
        self.insert(value_pointer, document, omitted)
    }

    fn take_omissions(&mut self, pointer: &str) -> Value {
        self.omitted
            .pointer_mut(pointer)
            .map(Value::take)
            .unwrap_or_default()
    }
}

fn document_shape(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, value)| (name.clone(), document_shape(value)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(document_shape).collect()),
        _ => Value::Null,
    }
}

fn compact_arrays(value: &mut Value, shape: &Value) -> Result<()> {
    match (value, shape) {
        (Value::Object(fields), Value::Object(shapes)) => {
            for (name, field) in fields {
                if let Some(shape) = shapes.get(name) {
                    compact_arrays(field, shape)?;
                }
            }
        }
        (Value::Array(values), Value::Array(shapes)) => {
            if values.len() != shapes.len() {
                bail!("array and omission shapes have different lengths");
            }
            let mut retained = Vec::with_capacity(values.len());
            for (mut item, shape) in std::mem::take(values).into_iter().zip(shapes) {
                if shape != &Value::Bool(true) {
                    compact_arrays(&mut item, shape)?;
                    retained.push(item);
                }
            }
            *values = retained;
        }
        _ => {}
    }
    Ok(())
}
