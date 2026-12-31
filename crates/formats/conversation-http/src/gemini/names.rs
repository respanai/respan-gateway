//! The names of a request's fields: Gemini reads each in JSON's spelling
//! (`systemInstruction`) and in the API's own (`system_instruction`), which
//! Google's REST examples use.

use serde_json::{Map, Value};
use std::borrow::Cow;

/// Fields whose value is the client's own JSON, not Gemini's.
const OPAQUE: &[&str] = &[
    "args",
    "response",
    "parametersJsonSchema",
    "responseJsonSchema",
    "schema",
    "default",
    "example",
    "labels",
    "headers",
    "partMetadata",
];

/// `body` with its fields in JSON's spelling, borrowed if they all are.
pub(super) fn in_camel_case(body: &Value) -> Cow<'_, Value> {
    match renamed(body) {
        Some(body) => Cow::Owned(body),
        None => Cow::Borrowed(body),
    }
}

/// `v` with its fields renamed, if any is to be.
fn renamed(v: &Value) -> Option<Value> {
    match v {
        Value::Array(items) => {
            let new: Vec<_> = items.iter().map(renamed).collect();
            new.iter().any(Option::is_some).then(|| {
                let both = new.into_iter().zip(items);
                both.map(|(new, old)| new.unwrap_or_else(|| old.clone()))
                    .collect()
            })
        }
        Value::Object(fields) => rebuilt(fields, |key, value| {
            // A name said in both spellings stays as it is.
            let name = camel(key).filter(|name| !fields.contains_key(name));
            let value = match name.as_deref().unwrap_or(key) {
                key if OPAQUE.contains(&key) => None,
                // The names of a schema's properties are the client's.
                "properties" => value
                    .as_object()
                    .and_then(|named| rebuilt(named, |_, schema| (None, renamed(schema)))),
                _ => renamed(value),
            };
            (name, value)
        }),
        _ => None,
    }
}

/// `fields` with the new name and value `edit` gives each, if it gives any.
fn rebuilt(
    fields: &Map<String, Value>,
    edit: impl Fn(&str, &Value) -> (Option<String>, Option<Value>),
) -> Option<Value> {
    let new: Vec<_> = fields.iter().map(|(k, v)| edit(k, v)).collect();
    new.iter()
        .any(|(k, v)| k.is_some() || v.is_some())
        .then(|| {
            let both = new.into_iter().zip(fields);
            both.map(|((name, value), (k, v))| {
                (
                    name.unwrap_or_else(|| k.clone()),
                    value.unwrap_or_else(|| v.clone()),
                )
            })
            .collect()
        })
}

/// `name` in JSON's spelling, if it is not already.
fn camel(name: &str) -> Option<String> {
    let mut words = name.split('_');
    let mut out = words.next().filter(|w| !w.is_empty())?.to_owned();
    let mut changed = false;
    for word in words {
        let mut chars = word.chars();
        out.push(chars.next()?.to_ascii_uppercase());
        out.push_str(chars.as_str());
        changed = true;
    }
    changed.then_some(out)
}
