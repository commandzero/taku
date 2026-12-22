use super::{INTERNAL_CURSOR_POINTER, INTERNAL_GUARD_POINTER, OperationInput, RemoteResult};
use super::{inbound, insert_pointer};
use crate::canonical::{TAKU_ID_POINTER, pointer_string, sort_value};
use crate::{Cardinality, Operation, Outcome, Pagination, PayloadFormat, ResourceType};
use anyhow::{Context, Result, anyhow, bail};
use reqwest::StatusCode;
use reqwest::blocking::Response;
use serde_json::Value;

pub(super) fn map_response(
    response: Response,
    operation: &Operation,
    resource_type: &ResourceType,
    input: OperationInput<'_>,
) -> Result<RemoteResult> {
    let status = response.status();
    let outcome = operation
        .outcomes
        .get(&status.as_u16())
        .copied()
        .unwrap_or_else(|| conventional_outcome(status));
    match outcome {
        Outcome::Success => map_success(response, operation, resource_type, input),
        Outcome::Failure => Ok(RemoteResult::Failure(format!(
            "remote operation returned HTTP {}",
            status.as_u16()
        ))),
        other => Ok(remote_failure(other)),
    }
}

fn remote_failure(outcome: Outcome) -> RemoteResult {
    match outcome {
        Outcome::NotFound => RemoteResult::NotFound,
        Outcome::Conflict => RemoteResult::Conflict,
        Outcome::Retryable => RemoteResult::Retryable,
        Outcome::Failure | Outcome::Success => unreachable!("expected a classified remote failure"),
    }
}

fn map_success(
    response: Response,
    operation: &Operation,
    resource_type: &ResourceType,
    input: OperationInput<'_>,
) -> Result<RemoteResult> {
    if input.mutation && !operation.consumes_response_body() {
        return Ok(RemoteResult::Success(Vec::new()));
    }
    let bytes = response
        .bytes()
        .map_err(|_| anyhow::anyhow!("failed to read successful remote response"))?;
    if bytes.is_empty() {
        return Ok(RemoteResult::Success(Vec::new()));
    }
    let values = parse_values(&bytes, operation.unbundle)?;
    let next_cursor = match &operation.pagination {
        Some(Pagination::Cursor { next_pointer, .. }) => values
            .first()
            .and_then(|value| pointer_string(value, next_pointer)),
        _ => None,
    };
    let Some(values) = extract_values(values, operation, input.wire_input(resource_type)?.id)?
    else {
        return handle_missing_extraction(operation);
    };
    let mut normalized = Vec::new();
    for decoded in decode_response(values, operation)? {
        normalized.extend(normalize(decoded, resource_type, operation, input)?);
    }
    if let Some(cursor) = next_cursor {
        let last = normalized
            .last_mut()
            .context("cursor pagination returned no Resources with a continuation")?;
        insert_pointer(last, INTERNAL_CURSOR_POINTER, Value::String(cursor))?;
    }
    Ok(RemoteResult::Success(normalized))
}

fn extract_values(
    values: Vec<Value>,
    operation: &Operation,
    id: Option<&str>,
) -> Result<Option<Vec<Value>>> {
    let Some(extract) = &operation.extract else {
        return Ok(Some(values));
    };
    let value = values.first().context("remote response is empty")?;
    let extracted = if extract == "/{id}" {
        id.and_then(|id| value.get(id))
    } else {
        value.pointer(extract)
    };
    Ok(extracted.cloned().map(|value| vec![value]))
}

fn handle_missing_extraction(operation: &Operation) -> Result<RemoteResult> {
    match operation.extract_missing {
        Some(Outcome::Failure) => Ok(RemoteResult::Failure(
            "configured response extraction did not match".into(),
        )),
        Some(Outcome::Success) | None => bail!("configured response extraction did not match"),
        Some(other) => Ok(remote_failure(other)),
    }
}

fn normalize(
    decoded: DecodedResponse,
    resource_type: &ResourceType,
    operation: &Operation,
    input: OperationInput<'_>,
) -> Result<Option<Value>> {
    let value = decoded.value;
    let guard = resource_type
        .guard_pointer
        .as_deref()
        .and_then(|pointer| pointer_string(&value, pointer));
    let mut value = inbound(&value, resource_type, input.metadata_track)?;
    let identity = response_identity(
        &mut value,
        &resource_type.id,
        input.id.filter(|_| {
            operation.cardinality == Cardinality::One || resource_type.id.pointers.is_some()
        }),
        decoded.identity.as_deref(),
    )?;
    if identity.is_none() {
        return if operation.skip_unidentified {
            Ok(None)
        } else {
            bail!("remote Resource has no configured ID")
        };
    }
    if let Some(guard) = guard {
        insert_pointer(&mut value, INTERNAL_GUARD_POINTER, Value::String(guard))?;
    }
    Ok(Some(sort_value(&value)))
}

fn response_identity(
    value: &mut Value,
    identity: &crate::Identity,
    requested: Option<&str>,
    decoded: Option<&str>,
) -> Result<Option<String>> {
    if identity.pointers.is_none() {
        return reconcile_identity(value, &identity.pointer, decoded, requested);
    }
    let Some(composite) = identity.response_composite_id(value, decoded)? else {
        return Ok(None);
    };
    reconcile_identity(value, &identity.pointer, Some(&composite), requested)
}

fn conventional_outcome(status: StatusCode) -> Outcome {
    if status.is_success() {
        Outcome::Success
    } else if status == StatusCode::NOT_FOUND {
        Outcome::NotFound
    } else if status == StatusCode::CONFLICT || status == StatusCode::PRECONDITION_FAILED {
        Outcome::Conflict
    } else if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        Outcome::Retryable
    } else {
        Outcome::Failure
    }
}

fn parse_values(bytes: &[u8], format: Option<PayloadFormat>) -> Result<Vec<Value>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| anyhow!("successful remote response is not UTF-8"))?;
    if format == Some(PayloadFormat::Ndjson) {
        let mut values = Vec::new();
        for (index, line) in text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
        {
            let value = crate::extended_json::decode(line)
                .map_err(|error| safe_parse_error(&error, Some(index + 1)))?;
            values.push(value);
        }
        Ok(values)
    } else {
        Ok(vec![
            crate::extended_json::decode(text).map_err(|error| safe_parse_error(&error, None))?,
        ])
    }
}

fn safe_parse_error(error: &json5::Error, ndjson_line: Option<usize>) -> anyhow::Error {
    // Report only known error categories and positions. The unparsed body may contain secrets.
    let message = if is_number_out_of_range(error) {
        "JSON number out of range"
    } else {
        "successful remote response could not be parsed safely"
    };
    match (ndjson_line, error.position()) {
        (Some(line), _) => anyhow!("{message} on NDJSON line {line}"),
        (None, Some(position)) => anyhow!("{message} in JSON response at {position}"),
        (None, None) => anyhow!("{message} in JSON response"),
    }
}

fn is_number_out_of_range(error: &json5::Error) -> bool {
    if let Some(code) = error.code() {
        return code == json5::ErrorCode::OverflowParsingNumber;
    }
    // The extended JSON scanner and deserializer can report overflow as custom messages.
    let position = error.position();
    [
        "JSON number out of range",
        "number too large to fit in target type",
        "number too small to fit in target type",
        "out of range integral type conversion attempted",
    ]
    .into_iter()
    .any(|message| {
        let expected = match position {
            Some(position) => json5::Error::custom_at(position, message),
            None => json5::Error::custom(message),
        };
        *error == expected
    })
}

pub(super) struct DecodedResponse {
    pub(super) value: Value,
    pub(super) identity: Option<String>,
}

pub(super) fn decode_response(
    values: Vec<Value>,
    operation: &Operation,
) -> Result<Vec<DecodedResponse>> {
    let response = operation.response_mapping();
    response_candidates(values, operation)?
        .into_iter()
        .map(|(map_identity, item)| {
            let pointer_identity = response
                .and_then(|mapping| mapping.identity_pointer.as_deref())
                .map(|pointer| {
                    item.pointer(pointer)
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .with_context(|| {
                            format!("response identity pointer {pointer} did not match")
                        })
                })
                .transpose()?;
            let identity = match (map_identity, pointer_identity) {
                (Some(map), Some(pointer)) if map != pointer => {
                    bail!("response identities disagree: {map} != {pointer}")
                }
                (Some(identity), _) | (_, Some(identity)) => Some(identity),
                (None, None) => None,
            };
            let value = if let Some(pointer) =
                response.and_then(|mapping| mapping.resource_pointer.as_deref())
            {
                item.pointer(pointer)
                    .cloned()
                    .with_context(|| format!("response Resource pointer {pointer} did not match"))?
            } else {
                item
            };
            Ok(DecodedResponse { value, identity })
        })
        .collect()
}

fn response_candidates(
    values: Vec<Value>,
    operation: &Operation,
) -> Result<Vec<(Option<String>, Value)>> {
    let candidates = match operation
        .response_mapping()
        .and_then(|mapping| mapping.collection)
    {
        Some(crate::CollectionShape::List) => {
            if operation.unbundle == Some(crate::PayloadFormat::Ndjson) {
                values.into_iter().map(|value| (None, value)).collect()
            } else {
                let [value]: [Value; 1] = values
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("list response must contain one JSON value"))?;
                value
                    .as_array()
                    .context("configured list response is not an array")?
                    .iter()
                    .cloned()
                    .map(|value| (None, value))
                    .collect()
            }
        }
        Some(crate::CollectionShape::Map) => {
            let [value]: [Value; 1] = values
                .try_into()
                .map_err(|_| anyhow::anyhow!("map response must contain one JSON value"))?;
            let map = value
                .as_object()
                .context("configured map response is not an object")?;
            let mut entries = map.iter().collect::<Vec<_>>();
            entries.sort_by_key(|(id, _)| *id);
            entries
                .into_iter()
                .map(|(id, value)| (Some(id.clone()), value.clone()))
                .collect()
        }
        None => values.into_iter().map(|value| (None, value)).collect(),
    };
    Ok(candidates)
}

pub(super) fn reconcile_identity(
    value: &mut Value,
    pointer: &str,
    decoded: Option<&str>,
    requested: Option<&str>,
) -> Result<Option<String>> {
    if let (Some(decoded), Some(requested)) = (decoded, requested)
        && decoded != requested
    {
        bail!("decoded Resource identity {decoded} disagrees with requested identity {requested}");
    }
    let wire_identity = pointer_string(value, pointer);
    let canonical_identity = pointer_string(value, TAKU_ID_POINTER);
    let identity = decoded
        .or(requested)
        .or(canonical_identity.as_deref())
        .or(wire_identity.as_deref());
    if let (Some(existing), Some(identity)) = (canonical_identity.as_deref(), identity)
        && existing != identity
    {
        bail!("decoded Resource identity {identity} disagrees with canonical identity {existing}");
    }
    if let Some(identity) = identity {
        if canonical_identity.as_deref() != Some(identity) {
            insert_pointer(value, TAKU_ID_POINTER, Value::String(identity.into()))?;
        }
        Ok(Some(identity.to_owned()))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::{PayloadFormat, parse_values, safe_parse_error};
    use serde_json::json;

    #[test]
    fn console_input_respects_physical_records() {
        let body = br####"{/*ignored*/script:"""// keep
x"""}"####;
        assert_eq!(parse_values(body, None).unwrap()[0]["script"], "// keep\nx");
        let error = parse_values(body, Some(PayloadFormat::Ndjson)).unwrap_err();
        assert!(error.to_string().contains("NDJSON line 1"));
        assert!(!error.to_string().contains("keep"));
    }

    #[test]
    fn composite_mappings_compare_wire_ids_before_qualifying_them() {
        let rt: crate::ResourceType = serde_yaml::from_str(
            r#"
id: { pointer: /key, pointers: [/type, /key], scope: universal }
display_name: {strategy: id}
operations:
  list:
    method: GET
    path: /items
    cardinality: many
    response: { collection: list, identity_pointer: /id, resource_pointer: /item }
  read:
    method: GET
    path: /items/{id}
    cardinality: many
    response: { collection: map }
"#,
        )
        .unwrap();
        let item = json!({"type": "config", "key": "a:b"});
        let expected = json!({"type": "config", "key": "a:b", "_taku": {"id": "config:a%3Ab"}});
        let list = rt.operations.list.as_ref().unwrap();
        let map = rt.operations.read.as_ref().unwrap();
        let normalize = |op: &crate::Operation, body| {
            let decoded = super::decode_response(vec![body], op)
                .unwrap()
                .pop()
                .unwrap();
            super::normalize(decoded, &rt, op, Default::default())
        };
        let entries = json!([{"id": "a:b", "item": item}]);
        assert_eq!(normalize(list, entries).unwrap().unwrap(), expected);
        assert_eq!(
            normalize(map, json!({"a:b": item})).unwrap().unwrap(),
            expected
        );
        assert!(normalize(list, json!([{"id": "other", "item": item}])).is_err());
        assert!(normalize(map, json!({"config:a%3Ab": item})).is_err());
    }

    #[test]
    fn composite_reads_reject_mismatches_even_for_many_responses() {
        let rt: crate::ResourceType = serde_yaml::from_str(
            r#"
id: { pointer: /id, pointers: [/type, /id], scope: universal }
display_name: {strategy: id}
operations:
  read: { method: POST, path: /export, cardinality: many, skip_unidentified: true }
"#,
        )
        .unwrap();
        let op = rt.operations.read.as_ref().unwrap();
        let input = super::OperationInput {
            id: Some("config:9.4.2"),
            ..Default::default()
        };
        let normalize = |value| {
            super::normalize(
                super::DecodedResponse {
                    value,
                    identity: None,
                },
                &rt,
                op,
                input,
            )
        };
        assert_eq!(normalize(json!({"exportedCount":1})).unwrap(), None);
        assert!(normalize(json!({"type":"config-global","id":"9.4.2"})).is_err());
        assert!(normalize(json!({"type":"config","id":"9.4.2","_taku":{"id":"other"}})).is_err());
        assert!(normalize(json!({"type":"config"})).is_err());
    }

    #[test]
    fn resource_responses_preserve_integer_boundaries() {
        let body = br#"{"min":-9223372036854775808,"max":18446744073709551615}"#;
        let expected = vec![json!({"min": i64::MIN, "max": u64::MAX})];
        for format in [None, Some(PayloadFormat::Ndjson)] {
            assert_eq!(parse_values(body, format).unwrap(), expected);
        }
    }

    #[test]
    fn resource_response_errors_identify_integer_overflow_and_location() {
        for integer in [
            "-9223372036854775809",
            "18446744073709551616",
            "-170141183460469231731687303715884105729",
            "340282366920938463463374607431768211456",
            "-0x80000000000000000000000000000001",
            "0x100000000000000000000000000000000",
        ] {
            let resource = format!(r#"{{"marker":"private-response-value","value":{integer}}}"#);
            let json = format!("\n{resource}");
            let ndjson = format!("{{}}\n\n{resource}");
            for (body, format, expected) in [
                (
                    &json,
                    None,
                    "JSON number out of range in JSON response at line 2",
                ),
                (
                    &ndjson,
                    Some(PayloadFormat::Ndjson),
                    "JSON number out of range on NDJSON line 3",
                ),
            ] {
                let error = parse_values(body.as_bytes(), format).unwrap_err();
                let diagnostic = format!("{error:#}");
                assert!(diagnostic.contains(expected), "{integer}: {diagnostic}");
                assert!(
                    !diagnostic.contains("private-response-value"),
                    "{diagnostic}"
                );
            }
        }
    }

    #[test]
    fn resource_response_errors_exclude_unknown_parser_messages() {
        let error = json5::Error::custom_at(
            json5::Position { line: 1, column: 2 },
            "private-response-value",
        );

        assert_eq!(
            format!("{:#}", safe_parse_error(&error, None)),
            "successful remote response could not be parsed safely in JSON response at line 2 column 3",
        );
    }
}
