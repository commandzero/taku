use anyhow::{Result, bail};
use serde_json::{Map, Value};

pub fn insert_pointer(root: &mut Value, pointer: &str, inserted: Value) -> Result<()> {
    let tokens: Vec<String> = pointer
        .split('/')
        .skip(1)
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect();
    if tokens.is_empty() {
        *root = inserted;
        return Ok(());
    }
    let mut current = root;
    for token in &tokens[..tokens.len() - 1] {
        if !current.is_object() {
            *current = Value::Object(Map::new());
        }
        current = current
            .as_object_mut()
            .unwrap()
            .entry(token)
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if !current.is_object() {
        bail!("Transformation pointer parent is not an object");
    }
    current
        .as_object_mut()
        .unwrap()
        .insert(tokens.last().unwrap().clone(), inserted);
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
