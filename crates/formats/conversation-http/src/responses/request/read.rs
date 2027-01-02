//! Reading a Responses request's input items as messages.

use super::super::decode::SEALED;
use super::{ITEM_ROLE, MESSAGE, ROLES};
use crate::Schema;
use crate::responses::OpenAiResponses;
use crate::schema::openai_detail;
use crate::schema::{
    GATEWAY_SERVER, Own, data_media, only, remainder, says, source_url, unless_file_id,
    unreadable_media,
};
use respan_gateway_conversation::{Content, Input, Media, MediaSource, Message, Role};
use respan_gateway_core::Fault;
use serde_json::{Map, Value, json};

/// A text part of `text` with these fields of its own.
fn text_part(text: &str, fields: Map<String, Value>) -> Content {
    let mut part = Content::from(text);
    if let Content::Text { native, .. } = &mut part {
        *native = OpenAiResponses::native(fields);
    }
    part
}

/// A message content: a string, or parts.
pub(in crate::responses) fn read_content(v: &Value) -> Result<Vec<Content>, Fault> {
    Ok(match v {
        Value::String(text) => vec![Content::from(text.as_str())],
        Value::Array(parts) => parts.iter().map(read_part).collect::<Result<_, _>>()?,
        Value::Null => Vec::new(),
        other => vec![Content::Native(OpenAiResponses::native(other.clone()))],
    })
}

fn read_part(p: &Value) -> Result<Content, Fault> {
    let part = match p["type"].as_str() {
        Some("input_text" | "output_text") => read_text(p),
        _ => read_media(p)?,
    };
    Ok(part.unwrap_or_else(|| Content::Native(OpenAiResponses::native(p.clone()))))
}

/// An `input_text` or `output_text` part; its fields that say something,
/// such as annotations, are its native.
fn read_text(p: &Value) -> Option<Content> {
    let text = p["text"].as_str()?;
    let fields = remainder(p, &["type", "text"]);
    let fields = fields.into_iter().filter(|(_, v)| says(v)).collect();
    Some(text_part(text, fields))
}

/// An image or file part the kind can say, whose other fields are its
/// media's native, `None` for one it has no form for; one whose `data:` URL
/// does not decode is refused.
pub(super) fn read_media(p: &Value) -> Result<Option<Content>, Fault> {
    let mut fields = match p["type"].as_str() {
        Some("input_image") => remainder(p, &["type", "image_url"]),
        Some("input_file") => remainder(p, &["type", "file_data", "file_url", "filename"]),
        _ => return Ok(None),
    };
    fields.retain(|_, v| !v.is_null());
    let mut detail = None;
    let mut media = if p["type"] == "input_image" {
        detail = fields.get("detail").and_then(openai_detail);
        // The default detail says nothing.
        if detail.is_some() || fields.get("detail") == Some(&json!("auto")) {
            fields.shift_remove("detail");
        }
        let Some(url) = p["image_url"].as_str() else {
            return unless_file_id(p, "`image_url` or `file_id`");
        };
        let (mime, source) = source_url(url, "image/*", "`image_url`")?;
        Media::new(mime, source)
    } else {
        let (mime, source) = match (p["file_data"].as_str(), p["file_url"].as_str()) {
            (Some(data), None) => {
                let field = "`file_data`";
                let Some((mime, bytes)) = data_media(data, field)? else {
                    return Err(unreadable_media(field, "must be a `data:` URL"));
                };
                (mime, MediaSource::Bytes(bytes.into()))
            }
            (None, Some(url)) => (
                "application/octet-stream".into(),
                MediaSource::Url(url.into()),
            ),
            (None, None) => return unless_file_id(p, "`file_data`, `file_url` or `file_id`"),
            _ => return Ok(None),
        };
        let mut media = Media::new(mime, source);
        media.name = p["filename"].as_str().map(str::to_owned);
        media
    };
    media.detail = detail;
    media.native = OpenAiResponses::native(fields);
    Ok(Some(match p["type"] == "input_image" {
        true => Content::Image(media),
        false => Content::Document(media),
    }))
}

/// The request's `instructions` and `input` as messages.
pub(in crate::responses) fn read_input(v: &Value, chat: &mut Input) -> Result<(), Fault> {
    if says(&v["instructions"]) {
        let mut system = Message::new(Role::System, "");
        system.content = read_content(&v["instructions"])?;
        chat.messages.push(system);
    }
    match &v["input"] {
        Value::Null => {}
        Value::String(text) => chat.messages.push(Message::new(Role::User, text.as_str())),
        Value::Array(items) => {
            for item in items {
                push_item(&mut chat.messages, item)?;
            }
        }
        other => chat.messages.push(opaque(other)),
    }
    Ok(())
}

/// An item the kind has no form for.
fn opaque(item: &Value) -> Message {
    let mut message = Message::new(Role::Native(OpenAiResponses::native(ITEM_ROLE)), "");
    message.content = vec![Content::Native(OpenAiResponses::native(item.clone()))];
    message
}

/// The assistant message the next item of an assistant joins.
fn assistant(out: &mut Vec<Message>) -> &mut Message {
    if !matches!(out.last(), Some(m) if m.role == Role::Assistant) {
        let mut message = Message::new(Role::Assistant, "");
        message.content.clear();
        out.push(message);
    }
    let last = out.len() - 1;
    &mut out[last]
}

fn push_item(out: &mut Vec<Message>, item: &Value) -> Result<(), Fault> {
    let kind = match item.get("type") {
        None | Some(Value::Null) => "message",
        Some(kind) => kind.as_str().unwrap_or_default(),
    };
    let done = match kind {
        "message" => push_message(out, item)?,
        "function_call" => push_call(out, item),
        "function_call_output" => push_result(out, item)?,
        "reasoning" => push_reasoning(out, item),
        "mcp_call" => push_ran(out, item),
        _ => None,
    };
    if done.is_none() {
        out.push(opaque(item));
    }
    Ok(())
}

fn push_message(out: &mut Vec<Message>, item: &Value) -> Result<Option<()>, Fault> {
    let Some(name) = item["role"].as_str() else {
        return Ok(None);
    };
    let mut content = read_content(&item["content"])?;
    let extras = remainder(item, &["type", "role", "content"]);
    match ROLES.value(name) {
        Some(Role::Assistant) => {
            // The item's own fields ride on its first text part.
            let first = content.iter_mut().find_map(|c| match c {
                Content::Text { native, .. } => Some(native),
                _ => None,
            });
            let Some(first) = first else {
                return Ok(None);
            };
            let mut fields = OpenAiResponses::fields(first).clone();
            if !extras.is_empty() {
                fields.insert(MESSAGE.into(), extras.into());
            }
            *first = OpenAiResponses::native(fields);
            assistant(out).content.extend(content);
        }
        role => {
            let role = role.unwrap_or_else(|| Role::Native(OpenAiResponses::native(name)));
            let mut message = Message::new(role, "");
            message.content = content;
            message.native = OpenAiResponses::native(extras);
            out.push(message);
        }
    }
    Ok(Some(()))
}

fn push_call(out: &mut Vec<Message>, item: &Value) -> Option<()> {
    let (id, name) = (item["call_id"].as_str()?, item["name"].as_str()?);
    let name = match item["namespace"].as_str() {
        Some(namespace) => format!("{namespace}__{name}"),
        None => name.to_owned(),
    };
    let mut call = Content::tool_call(id, name, item["arguments"].as_str()?);
    if let Content::ToolCall { native, .. } = &mut call {
        let taken = ["type", "call_id", "name", "arguments"];
        *native = OpenAiResponses::native(remainder(item, &taken));
    }
    assistant(out).content.push(call);
    Some(())
}

fn push_result(out: &mut Vec<Message>, item: &Value) -> Result<Option<()>, Fault> {
    let Some(id) = item["call_id"].as_str() else {
        return Ok(None);
    };
    let content = match &item["output"] {
        Value::String(_) | Value::Array(_) => read_content(&item["output"])?,
        _ => return Ok(None),
    };
    let mut result = Content::tool_result(id, content, false);
    if let Content::ToolResult { native, .. } = &mut result {
        let taken = ["type", "call_id", "output"];
        *native = OpenAiResponses::native(remainder(item, &taken));
    }
    push_answer(out, result);
    Ok(Some(()))
}

/// `result` in the user's message of results it joins: the last message, if
/// it is one, else a new one.
fn push_answer(out: &mut Vec<Message>, result: Content) {
    let results = |m: &Message| {
        m.role == Role::User
            && m.native.is_empty()
            && m.content
                .iter()
                .all(|c| matches!(c, Content::ToolResult { .. }))
    };
    match out.last_mut().filter(|m| results(m)) {
        Some(last) => last.content.push(result),
        None => {
            let mut message = Message::new(Role::User, "");
            message.content = vec![result];
            out.push(message);
        }
    }
}

/// A call the gateway ran, an `mcp_call` of its server ([`GATEWAY_SERVER`])
/// that has its output or error: the call in the assistant's message, and its
/// result, a user's message after it. Another server's stays an item.
fn push_ran(out: &mut Vec<Message>, item: &Value) -> Option<()> {
    if item["server_label"] != GATEWAY_SERVER {
        return None;
    }
    let (id, name) = (item["id"].as_str()?, item["name"].as_str()?);
    let arguments = item["arguments"].as_str()?;
    let (answer, is_error) = match (&item["output"], &item["error"]) {
        (Value::String(output), Value::Null) => (output.clone(), false),
        (_, Value::Null) => return None,
        (_, error) => (failure(error)?, true),
    };
    assistant(out)
        .content
        .push(Content::tool_call(id, name, arguments));
    let answer = vec![Content::from(answer)];
    push_answer(out, Content::tool_result(id, answer, is_error));
    Some(())
}

/// The text of an `mcp_call`'s `error`: a tool execution error's text
/// content, a protocol or HTTP error's message, or the error if it is text.
fn failure(error: &Value) -> Option<String> {
    match error["type"].as_str() {
        Some("mcp_tool_execution_error") => match &error["content"] {
            Value::String(text) => Some(text.clone()),
            Value::Array(parts) => (parts.iter())
                .map(|part| part["text"].as_str())
                .collect::<Option<Vec<_>>>()
                .map(|texts| texts.join("\n")),
            _ => None,
        },
        Some("mcp_protocol_error" | "http_error") => error["message"].as_str().map(str::to_owned),
        _ => error.as_str().map(str::to_owned),
    }
}

fn push_reasoning(out: &mut Vec<Message>, item: &Value) -> Option<()> {
    let mut texts = Vec::new();
    for part in item["summary"].as_array()? {
        match (part["type"].as_str()?, part["text"].as_str()) {
            ("summary_text", Some(text)) if only(part, &["type", "text"]) => texts.push(text),
            _ => return None,
        }
    }
    let native = OpenAiResponses::native(remainder(item, &["type", "summary", SEALED]));
    let text = texts.join("\n\n");
    let content = &mut assistant(out).content;
    content.push(Content::Reasoning { text, native });
    if let Some(data) = item[SEALED].as_str() {
        content.push(Content::Signature(data.into()));
    }
    Some(())
}
