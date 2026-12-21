use super::TAKU_ID_POINTER;
use crate::{Identity, ResourceType};
use anyhow::{Context, Result, bail};
use serde_json::Value;

/// Preserve the original name and suffix when a catalog gains composite IDs.
pub(crate) fn display_id<'a>(
    value: &'a Value,
    resource_type: &ResourceType,
    id: &'a str,
) -> &'a str {
    let identity = &resource_type.id;
    if identity.pointers.is_some() {
        return value
            .pointer(&identity.pointer)
            .and_then(Value::as_str)
            .unwrap_or(id);
    }
    id
}

impl Identity {
    pub(crate) fn fields(&self) -> impl Iterator<Item = &str> {
        self.pointers
            .as_deref()
            .unwrap_or(std::slice::from_ref(&self.pointer))
            .iter()
            .map(String::as_str)
    }

    pub(crate) fn composite_id(&self, value: &Value) -> Result<String> {
        self.fields()
            .map(|pointer| {
                value
                    .pointer(pointer)
                    .and_then(Value::as_str)
                    .filter(|field| !field.is_empty())
                    .map(urlencoding::encode)
                    .with_context(|| {
                        format!(
                            "composite Resource identity requires a nonempty string at {pointer}"
                        )
                    })
            })
            .collect::<Result<Vec<_>>>()
            .map(|parts| parts.join(":"))
    }

    pub(crate) fn response_composite_id(
        &self,
        value: &Value,
        decoded: Option<&str>,
    ) -> Result<Option<String>> {
        // Only skip unidentified records such as export footers. Partial identities fail.
        let mut fields = self.fields().chain([TAKU_ID_POINTER]);
        if decoded.is_none() && fields.all(|pointer| value.pointer(pointer).is_none()) {
            return Ok(None);
        }
        // Response envelopes carry the wire ID. Only Taku selectors use the composite.
        if let Some(decoded) = decoded
            && value.pointer(&self.pointer).and_then(Value::as_str) != Some(decoded)
        {
            bail!("response mapping disagrees with wire Resource ID");
        }
        self.composite_id(value).map(Some)
    }

    /// Accept legacy, unqualified IDs only when they match the original wire field.
    pub(crate) fn local_composite_id(
        &self,
        value: &Value,
        existing: Option<&str>,
    ) -> Result<String> {
        let id = self.composite_id(value)?;
        let wire = value.pointer(&self.pointer).and_then(Value::as_str);
        if existing != wire && existing.is_some_and(|previous| previous != id) {
            bail!("stored Resource ID disagrees with composite identity fields");
        }
        Ok(id)
    }

    pub(crate) fn resource_id(&self, value: &Value) -> Result<String> {
        let existing = value
            .pointer(TAKU_ID_POINTER)
            .map(|id| id.as_str().context("invalid stored composite Resource ID"))
            .transpose()?;
        self.local_composite_id(value, existing)
    }
}
