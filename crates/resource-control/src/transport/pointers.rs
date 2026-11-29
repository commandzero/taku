use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

/// Set the value at a JSON Pointer, creating missing object entries as needed.
/// Array tokens must select existing elements. Traversal errors leave the document intact.
pub fn insert_pointer(root: &mut Value, pointer: &str, inserted: Value) -> Result<()> {
    let mut current = root;
    for token in pointer.split('/').skip(1) {
        current = match current {
            Value::Object(fields) => fields
                .entry(token.replace("~1", "/").replace("~0", "~"))
                .or_insert_with(|| Value::Object(Map::new())),
            Value::Array(_) => current.pointer_mut(&format!("/{token}")).with_context(|| {
                format!("Transformation pointer {pointer:?} has no array element at {token:?}")
            })?,
            _ => bail!("Transformation pointer {pointer:?} cannot traverse a scalar at {token:?}"),
        };
    }
    *current = inserted;
    Ok(())
}

pub fn remove_pointer(root: &mut Value, pointer: &str) -> Result<()> {
    let Some((parent, token)) = pointer_parent_mut(root, pointer)? else {
        return Ok(());
    };
    match parent {
        Value::Object(map) => {
            map.remove(&token);
        }
        Value::Array(values) => {
            if let Ok(index) = token.parse::<usize>()
                && index < values.len()
            {
                values.remove(index);
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn array_slot_mut<'a>(
    root: &'a mut Value,
    pointer: &str,
) -> Result<Option<&'a mut Value>> {
    let Some((Value::Array(values), token)) = pointer_parent_mut(root, pointer)? else {
        return Ok(None);
    };
    Ok(token
        .parse::<usize>()
        .ok()
        .and_then(|index| values.get_mut(index)))
}

fn pointer_parent_mut<'a>(
    root: &'a mut Value,
    pointer: &str,
) -> Result<Option<(&'a mut Value, String)>> {
    let mut tokens: Vec<&str> = pointer.split('/').skip(1).collect();
    let Some(last) = tokens.pop() else {
        bail!("cannot remove document root");
    };
    let mut current = root;
    for raw in tokens {
        let token = raw.replace("~1", "/").replace("~0", "~");
        let next = match current {
            Value::Object(map) => map.get_mut(&token),
            Value::Array(values) => token
                .parse::<usize>()
                .ok()
                .and_then(|index| values.get_mut(index)),
            _ => None,
        };
        let Some(next) = next else {
            return Ok(None);
        };
        current = next;
    }
    Ok(Some((current, last.replace("~1", "/").replace("~0", "~"))))
}

pub(super) fn remove_pointers(root: &mut Value, pointers: &[String]) -> Result<()> {
    let mut pointers = pointers.iter().map(String::as_str).collect::<Vec<_>>();
    pointers.sort_by(|left, right| {
        let left = left.split('/').skip(1);
        let right = right.split('/').skip(1);
        for (left, right) in left.zip(right) {
            if left == right {
                continue;
            }
            return match (left.parse::<usize>(), right.parse::<usize>()) {
                (Ok(left), Ok(right)) => right.cmp(&left),
                _ => left.cmp(right),
            };
        }
        std::cmp::Ordering::Equal
    });
    for pointer in pointers {
        remove_pointer(root, pointer)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::insert_pointer;
    use serde_json::json;

    #[test]
    fn insert_pointer_traverses_nested_arrays_and_escaped_object_keys() {
        let mut document = json!({"a/b": [[{"~key": {"keep": true}}, "inner"], "outer"]});

        insert_pointer(&mut document, "/a~1b/0/0/~0key/added", json!(42)).unwrap();

        assert_eq!(
            document,
            json!({"a/b": [[{"~key": {"keep": true, "added": 42}}, "inner"], "outer"]})
        );
    }

    #[test]
    fn insert_pointer_replaces_only_the_selected_array_element() {
        let mut document = json!(["first", "old", "last"]);

        insert_pointer(&mut document, "/1", json!("new")).unwrap();

        assert_eq!(document, json!(["first", "new", "last"]));
    }

    #[test]
    fn insert_pointer_preserves_numeric_object_keys() {
        let mut document = json!({"0": {"keep": true}});

        insert_pointer(&mut document, "/0/01/2", json!(42)).unwrap();

        assert_eq!(document, json!({"0": {"keep": true, "01": {"2": 42}}}));
    }

    #[test]
    fn insert_pointer_rejects_invalid_array_indexes_without_changes() {
        let original = json!({"items": [{"keep": true}, {"keep": false}]});
        let mut document = original.clone();
        for index in ["", "-", "-1", "+0", "01", "2", "x", "18446744073709551616"] {
            for suffix in ["", "/added"] {
                let pointer = format!("/items/{index}{suffix}");
                assert!(
                    insert_pointer(&mut document, &pointer, json!(42)).is_err(),
                    "{pointer}"
                );
                assert_eq!(document, original, "{pointer}");
            }
        }
    }

    #[test]
    fn insert_pointer_rejects_traversal_into_existing_scalar_contents() {
        let original = json!({"items": ["keep", "sibling"]});
        let mut document = original.clone();

        assert!(insert_pointer(&mut document, "/items/0/child/added", json!(42)).is_err());
        assert_eq!(document, original);
    }
}
