//! The names of a request's fields: Gemini reads each in JSON's spelling
//! (`systemInstruction`) and in the API's own (`system_instruction`), which
//! Google's REST examples use. A field no reader here asks for keeps the
//! spelling it came in.

use serde_json::{Map, Value};

/// Whether `name` is the field `camel`, in either spelling.
pub(super) fn is_field(name: &str, camel: &str) -> bool {
    name == camel || is_snake(name, camel)
}

/// Whether `name` is `camel` in the API's own spelling.
fn is_snake(name: &str, camel: &str) -> bool {
    let mut name = name.bytes();
    let same = camel.bytes().all(|c| match c.is_ascii_uppercase() {
        true => name.next() == Some(b'_') && name.next() == Some(c.to_ascii_lowercase()),
        false => name.next() == Some(c),
    });
    same && name.next().is_none()
}

/// The field `camel` of `v`, in either spelling; JSON's, if it says both.
pub(super) fn field<'a>(v: &'a Value, camel: &str) -> Option<&'a Value> {
    let fields = v.as_object()?;
    let said = fields.get(camel);
    if said.is_some_and(|v| !v.is_null()) {
        return said;
    }
    let snake = fields.iter().find(|(k, _)| is_snake(k, camel));
    snake.map(|(_, v)| v).or(said)
}

/// The field of `v` that the names in `path` lead to.
pub(super) fn field_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, name| field(v, name))
}

/// The fields of `v` but those named `known`, in either spelling.
pub(super) fn remainder(v: &Value, known: &[&str]) -> Map<String, Value> {
    let fields = v.as_object().into_iter().flatten();
    let rest = fields.filter(|(k, _)| !known.iter().any(|name| is_field(k, name)));
    rest.map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// Give each of `names` that `fields` has JSON's spelling.
pub(super) fn respell(fields: &mut Map<String, Value>, names: &[&str]) {
    for camel in names {
        if fields.get(*camel).is_some_and(|v| !v.is_null()) {
            continue;
        }
        let snake = fields.keys().find(|k| is_snake(k, camel)).cloned();
        if let Some(value) = snake.and_then(|k| fields.shift_remove(&k)) {
            fields.insert((*camel).into(), value);
        }
    }
}
