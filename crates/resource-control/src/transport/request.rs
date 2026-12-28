use super::{OperationInput, insert_pointer};
use crate::{Operation, PayloadFormat};
use anyhow::{Context, Result, bail};
use reqwest::blocking::RequestBuilder;
use serde_json::{Map, Value};
use std::borrow::Cow;

pub(super) fn encode_payload(values: &[Value], format: Option<PayloadFormat>) -> Result<Vec<u8>> {
    if format == Some(PayloadFormat::Ndjson) {
        let mut framed = Vec::new();
        for value in values {
            serde_json::to_writer(&mut framed, value)?;
            framed.push(b'\n');
        }
        Ok(framed)
    } else if let [value] = values {
        Ok(serde_json::to_vec(value)?)
    } else {
        Ok(serde_json::to_vec(values)?)
    }
}

pub(super) fn build_request_body(
    operation: &Operation,
    input: OperationInput<'_>,
) -> Result<Option<Vec<Value>>> {
    let shaped_resources = input
        .body
        .map(|resources| shape_request_resources(operation, resources, input.resource_ids))
        .transpose()?;
    let Some(crate::OperationBody::Template(template)) = operation.body.as_ref() else {
        return Ok(shaped_resources);
    };
    let mut body = render_body_template(
        template,
        input.namespace,
        input.id,
        input.template_context(),
    );
    if let Some(resources) = shaped_resources.as_deref()
        && let Some(pointer) = operation.body_pointer.as_deref()
    {
        let inserted =
            if operation.cardinality == crate::Cardinality::Many && operation.bundle.is_none() {
                Value::Array(resources.to_vec())
            } else {
                resources
                    .first()
                    .cloned()
                    .context("One Operation has no Resource payload")?
            };
        insert_pointer(&mut body, pointer, inserted)?;
    }
    Ok(Some(vec![body]))
}

pub(super) fn shape_request_resources(
    operation: &Operation,
    resources: &[Value],
    resource_ids: Option<&[String]>,
) -> Result<Vec<Value>> {
    match operation.bundle.as_ref() {
        Some(bundle) if bundle.shape == crate::CollectionShape::Map => {
            map_bundle(resources, resource_ids)
        }
        Some(bundle)
            if bundle.shape == crate::CollectionShape::List
                && bundle.format == PayloadFormat::Json =>
        {
            Ok(vec![Value::Array(resources.to_vec())])
        }
        _ => Ok(resources.to_vec()),
    }
}

fn map_bundle(resources: &[Value], resource_ids: Option<&[String]>) -> Result<Vec<Value>> {
    let ids = resource_ids.context("map bundle requires Resource IDs")?;
    if ids.len() != resources.len() {
        bail!("map bundle Resource IDs do not match its values");
    }
    let mut map = Map::new();
    for (id, value) in ids.iter().zip(resources) {
        if map.insert(id.clone(), value.clone()).is_some() {
            bail!("map bundle contains duplicate Resource ID {id}");
        }
    }
    Ok(vec![Value::Object(map)])
}

fn render_body_template(
    template: &Value,
    namespace: Option<&str>,
    id: Option<&str>,
    resource: Option<&Value>,
) -> Value {
    match template {
        Value::String(value) => Value::String(render_tokens(
            value,
            TemplateValues {
                namespace,
                id,
                resource,
            },
            str::to_owned,
        )),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| render_body_template(value, namespace, id, resource))
                .collect(),
        ),
        Value::Object(values) => Value::Object(
            values
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        render_body_template(value, namespace, id, resource),
                    )
                })
                .collect(),
        ),
        value => value.clone(),
    }
}

pub(super) fn operation_path<'a>(
    operation: &'a Operation,
    namespace: Option<&str>,
) -> Cow<'a, str> {
    if namespace == Some("default") {
        Cow::Borrowed(&operation.path)
    } else if namespace.is_some()
        && let Some(wrapper) = &operation.namespace
    {
        Cow::Owned(format!(
            "{}{}{}",
            wrapper.prefix.as_deref().unwrap_or_default(),
            operation.path,
            wrapper.suffix.as_deref().unwrap_or_default()
        ))
    } else {
        Cow::Borrowed(&operation.path)
    }
}

pub(super) fn render_path(
    template: &str,
    namespace: Option<&str>,
    id: Option<&str>,
    value: Option<&Value>,
) -> String {
    render_tokens(
        template,
        TemplateValues {
            namespace,
            id,
            resource: value,
        },
        |token| urlencoding::encode(token).into_owned(),
    )
}

#[derive(Clone, Copy)]
struct TemplateValues<'a> {
    namespace: Option<&'a str>,
    id: Option<&'a str>,
    resource: Option<&'a Value>,
}

impl TemplateValues<'_> {
    fn token(&self, key: &str) -> Option<&str> {
        match key {
            "id" => Some(self.id.unwrap_or_default()),
            "namespace" => Some(self.namespace.unwrap_or_default()),
            _ => self.resource?.get(key)?.as_str(),
        }
    }
}

fn render_tokens(
    template: &str,
    values: TemplateValues<'_>,
    encode: impl Fn(&str) -> String,
) -> String {
    // Only inspect the template. An inserted ID or other field may itself
    // contain literal braces that must survive the request unchanged.
    let mut parts = template.split('{');
    let mut rendered = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        if let Some((key, suffix)) = part.split_once('}')
            && let Some(value) = values.token(key)
        {
            rendered.push_str(&encode(value));
            rendered.push_str(suffix);
        } else {
            rendered.push('{');
            rendered.push_str(part);
        }
    }
    rendered
}

pub(super) fn attach_body(
    request: RequestBuilder,
    operation: &Operation,
    values: Option<&[Value]>,
) -> Result<RequestBuilder> {
    let Some(values) = values else {
        return Ok(request);
    };
    let format = operation.bundle.as_ref().map(|bundle| bundle.format);
    let body = encode_payload(values, format)?;
    let request = if let Some(multipart) = operation
        .bundle
        .as_ref()
        .and_then(|bundle| bundle.multipart.as_ref())
    {
        let part = reqwest::blocking::multipart::Part::bytes(body)
            .file_name(multipart.filename.clone())
            .mime_str(&multipart.content_type)?;
        request
            .multipart(reqwest::blocking::multipart::Form::new().part(multipart.name.clone(), part))
    } else if format == Some(PayloadFormat::Ndjson) {
        request
            .body(body)
            .header("content-type", "application/x-ndjson")
    } else if let [value] = values {
        request.json(value)
    } else {
        request.json(values)
    };
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::{OperationInput, build_request_body, render_path};
    use crate::ResourceType;
    use serde_json::json;

    #[test]
    fn composite_wire_values_remain_literal_in_body_and_encoded_once_in_path() {
        let resource_type: ResourceType = serde_yaml::from_str(
            r#"
id: {pointer: /id, pointers: [/type, /id], scope: universal}
display_name: {strategy: id}
operations:
  read:
    method: POST
    path: "/s/{namespace}/{type}/{id}"
    body: {objects: [{type: "{type}", id: "{id}"}], scope: "{namespace}:{id}:{unknown}"}
"#,
        )
        .unwrap();
        let resource = json!({
            "type":"dashboard",
            "id":"{type}/a:b%20{namespace}",
            "namespace":"other"
        });
        let input = OperationInput {
            namespace: Some("team {type}"),
            id: Some("dashboard:%7Btype%7D%2Fa%3Ab%2520%7Bnamespace%7D"),
            context: Some(&resource),
            ..Default::default()
        }
        .wire_input(&resource_type)
        .unwrap();
        let read = resource_type.operations.read.as_ref().unwrap();
        let rendered = render_path(&read.path, input.namespace, input.id, input.context);
        assert_eq!(
            rendered,
            "/s/team%20%7Btype%7D/dashboard/%7Btype%7D%2Fa%3Ab%2520%7Bnamespace%7D"
        );
        assert_eq!(
            build_request_body(read, input).unwrap(),
            Some(vec![json!({
                "objects":[{"type":"dashboard","id":"{type}/a:b%20{namespace}"}],
                "scope":"team {type}:{type}/a:b%20{namespace}:{unknown}"
            })])
        );
    }
}
