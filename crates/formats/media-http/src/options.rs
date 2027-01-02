//! The settings a client of OpenAI's media endpoints gives a provider-only
//! format through `provider.options`.
//!
//! A request's top-level `provider` is `{"options": {"<vendor id>": {..}}}`:
//! each vendor's own settings, as OpenRouter takes them. A provider-only
//! format receives those of the vendor its call goes to, and no other's,
//! and lets through the keys it lists; anything else is refused, 400.

use crate::Natives;
use respan_gateway_conversation_http::fields::invalid;
use respan_gateway_core::{Fault, Native};
use serde_json::{Map, Value};

/// A setting a format lets through: its key, and the objects of the body it
/// goes in, outermost first (none for the body itself).
pub(crate) type Setting = (&'static str, &'static [&'static str]);

/// Lay the settings `native`, of a client of format `C`, holds for `vendor`
/// into `body`, each of those `allowed` where it says. A key not allowed, or
/// one that a field the format already wrote holds, is refused, 400, naming
/// it; the settings of another vendor are not read.
pub(crate) fn pass<C: Natives>(
    native: &Native,
    vendor: Option<&str>,
    who: &str,
    allowed: &[Setting],
    body: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let Some(vendor) = vendor else {
        return Ok(());
    };
    let Some(provider) = C::fields(native).get("provider") else {
        return Ok(());
    };
    let Some(mine) = settings_of(provider, vendor)? else {
        return Ok(());
    };
    for (key, value) in &mine {
        let param = format!("provider.options.{vendor}.{key}");
        let Some((_, sections)) = allowed.iter().find(|(name, _)| name == key) else {
            let keys: Vec<&str> = allowed.iter().map(|(name, _)| *name).collect();
            let takes = match keys.is_empty() {
                true => "takes none".to_owned(),
                false => format!("takes {}", keys.join(", ")),
            };
            return Err(invalid(
                &param,
                &format!("is not a setting {who} lets through `provider.options`; it {takes}"),
            ));
        };
        let (top, laid) = match sections.split_first() {
            None => (key.as_str(), value.clone()),
            Some((first, rest)) => (*first, wrapped(rest, key, value)),
        };
        if !put(body, top, &laid) {
            return Err(invalid(
                &param,
                "is already set by a field the gateway maps; send one of them",
            ));
        }
    }
    Ok(())
}

/// The settings of `vendor` in a request's `provider`, if it gave any.
fn settings_of(provider: &Value, vendor: &str) -> Result<Option<Map<String, Value>>, Fault> {
    let parsed;
    let provider = match provider {
        // A form field is text: an object as JSON.
        Value::String(text) => {
            parsed = serde_json::from_str::<Value>(text).unwrap_or_default();
            &parsed
        }
        other => other,
    };
    let Some(provider) = provider.as_object() else {
        return Err(invalid("provider", "must be an object"));
    };
    let Some(options) = provider.get("options") else {
        return Ok(None);
    };
    let Some(options) = options.as_object() else {
        let what = "must be an object of each provider's settings, by its id";
        return Err(invalid("provider.options", what));
    };
    match options.get(vendor) {
        None => Ok(None),
        Some(Value::Object(mine)) => Ok(Some(mine.clone())),
        Some(_) => Err(invalid(
            &format!("provider.options.{vendor}"),
            "must be an object of settings",
        )),
    }
}

/// `value` at `key`, inside the objects `sections` name, outermost first.
fn wrapped(sections: &[&str], key: &str, value: &Value) -> Value {
    let inner = Value::Object(Map::from_iter([(key.to_owned(), value.clone())]));
    sections.iter().rev().fold(inner, |inner, section| {
        Value::Object(Map::from_iter([((*section).to_owned(), inner)]))
    })
}

/// Lay `value` at `key` of `body`, objects field by field; whether it fit,
/// no field of it already held.
fn put(body: &mut Map<String, Value>, key: &str, value: &Value) -> bool {
    match (body.get_mut(key), value) {
        (None, _) => {
            body.insert(key.to_owned(), value.clone());
            true
        }
        (Some(Value::Object(had)), Value::Object(more)) => {
            more.iter().all(|(key, value)| put(had, key, value))
        }
        (Some(_), _) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openai::OpenAiSpeech;
    use respan_gateway_core::FaultKind;
    use serde_json::json;

    const ALLOWED: [Setting; 2] = [("vol", &["voice_setting"]), ("language_boost", &[])];

    fn client(provider: Value) -> Native {
        OpenAiSpeech::with_fields(&Native::default(), |f| {
            f.insert("provider".into(), provider);
        })
    }

    fn passed(provider: Value, vendor: Option<&str>) -> Result<Value, Fault> {
        let mut body = Map::from_iter([("voice_setting".to_owned(), json!({ "speed": 1.5 }))]);
        let native = client(provider);
        pass::<OpenAiSpeech>(&native, vendor, "MiniMax", &ALLOWED, &mut body)?;
        Ok(body.into())
    }

    #[test]
    fn a_vendors_settings_go_where_its_format_says_and_another_vendors_are_ignored() {
        let provider = json!({ "options": {
            "minimax": { "vol": 2, "language_boost": "English" },
            "elsewhere": { "anything": true },
        }});
        let body = passed(provider.clone(), Some("minimax")).expect("laid in");
        assert_eq!(
            body,
            json!({ "voice_setting": { "speed": 1.5, "vol": 2 }, "language_boost": "English" })
        );
        let other = passed(provider.clone(), Some("zai")).expect("ignored");
        assert_eq!(other, json!({ "voice_setting": { "speed": 1.5 } }));
        let none = passed(provider, None).expect("ignored");
        assert_eq!(none, other);
    }

    #[test]
    fn a_form_gives_provider_as_json_text() {
        let text = json!({ "options": { "minimax": { "vol": 3 } } }).to_string();
        let body = passed(text.into(), Some("minimax")).expect("laid in");
        assert_eq!(body["voice_setting"]["vol"], 3);
    }

    #[test]
    fn a_key_the_format_does_not_list_is_refused_by_name() {
        let provider = json!({ "options": { "minimax": { "ratio": "16:9" } } });
        let fault = passed(provider, Some("minimax")).expect_err("refused");
        assert!(fault.is(FaultKind::Client));
        assert!(fault.message().contains("provider.options.minimax.ratio"));
        assert!(fault.message().contains("vol, language_boost"));
    }

    #[test]
    fn a_key_a_mapped_field_already_holds_is_refused() {
        let provider = json!({ "options": { "minimax": { "vol": 1 } } });
        let mut body = Map::from_iter([("voice_setting".to_owned(), json!({ "vol": 5 }))]);
        let native = client(provider);
        let fault = pass::<OpenAiSpeech>(&native, Some("minimax"), "MiniMax", &ALLOWED, &mut body)
            .expect_err("refused");
        assert!(fault.is(FaultKind::Client));
        assert!(fault.message().contains("provider.options.minimax.vol"));
    }

    #[test]
    fn a_malformed_provider_is_refused() {
        for provider in [
            json!(3),
            json!({ "options": [] }),
            json!({ "options": { "minimax": 1 } }),
        ] {
            let fault = passed(provider, Some("minimax")).expect_err("refused");
            assert!(fault.is(FaultKind::Client));
        }
    }
}
