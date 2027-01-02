//! A request in Converse's terms: the `system` blocks, `messages` and their
//! content blocks, `toolConfig`, `inferenceConfig` and the reasoning of
//! `additionalModelRequestFields`. What the kind has but Converse has no
//! field for is dropped, or written as its nearest.

use base64::{Engine, engine::general_purpose::STANDARD};
use respan_gateway_conversation::{
    Content, Input, Media, MediaSource, Message, ResponseFormat, Role, Tool, ToolChoice,
};
use respan_gateway_core::Fault;
use serde_json::{Map, Value, json};

use super::{AUDIO, DOCUMENTS, IMAGES, ROLES, format_of};
use crate::anthropic::{
    effort_name, effort_thinking, fit_effort, fit_sampling, fit_thinking, write_thinking,
};
use crate::schema::{arguments_object, claude_sampling, sealed, set, stop_json, untranslatable};

/// The leading system messages as `system` blocks, and the rest, where a
/// later system message is a user's ([`write_messages`]).
pub(super) fn split_system(chat: &Input) -> (Vec<Value>, &[Message]) {
    let is_system = |m: &Message| matches!(m.role, Role::System | Role::Developer);
    let lead = chat.messages.iter().take_while(|m| is_system(m)).count();
    let (system, rest) = chat.messages.split_at(lead);
    // WARN: Anthropic's `cache_control`, on a part or tool, is no `cachePoint`;
    // dropped here, silently, and the prompt cache with it.
    // WARN: a system prompt's media and other parts are dropped.
    let parts = system.iter().flat_map(|m| &m.content);
    let blocks = parts.filter_map(|part| match part {
        Content::Text { text, .. } if !text.trim().is_empty() => Some(json!({ "text": text })),
        _ => None,
    });
    (blocks.collect(), rest)
}

/// The messages as Converse's: its content blocks, and, as it needs the
/// roles to alternate, a message of the role before it joined to that one.
/// A message with nothing to say is left out. Converse refuses a `toolUse`
/// or `toolResult` block in a request with no `toolConfig`, so without
/// `tools_offered` ([`is_offering_tools`]) a call and its result are written
/// as text: a history that turned tools off, or a last step that forbids
/// them, still reads what the tools did.
pub(super) fn write_messages(
    messages: &[Message],
    tools_offered: bool,
) -> Result<Vec<Value>, Fault> {
    let mut out: Vec<Value> = Vec::new();
    for m in messages {
        // WARN: a role Converse lacks, such as a later system message's, is a user's.
        let role = ROLES.name(&m.role).unwrap_or("user");
        let mut blocks: Vec<Value> = Vec::new();
        for (part, signature) in sealed(&m.content) {
            match (part, signature) {
                (Content::Reasoning { text, .. }, Some(signature)) => {
                    let text = json!({ "text": text, "signature": signature });
                    blocks.push(json!({ "reasoningContent": { "reasoningText": text } }));
                    continue;
                }
                (Content::Withheld(data), _) => {
                    blocks.push(json!({ "reasoningContent": { "redactedContent": data } }));
                    continue;
                }
                // Reasoning Bedrock did not sign it refuses, and an earlier turn may leave out.
                // WARN: Bedrock signs only reasoning; another part's signature is dropped here, silently.
                (Content::Reasoning { .. } | Content::Signature(_), _) => continue,
                _ => {}
            }
            match tools_offered {
                true => blocks.extend(block(part)?),
                false => blocks.extend(block_without_tools(part)?),
            }
        }
        if blocks.is_empty() {
            continue;
        }
        match out.last_mut().filter(|last| last["role"] == role) {
            Some(last) => {
                if let Some(content) = last["content"].as_array_mut() {
                    content.extend(blocks);
                }
            }
            None => out.push(json!({ "role": role, "content": blocks })),
        }
    }
    Ok(out)
}

/// A part as a content block, if Converse has one: `None` for a text that
/// says nothing, too.
fn block(part: &Content) -> Result<Option<Value>, Fault> {
    Ok(Some(match part {
        Content::Text { text, .. } if text.trim().is_empty() => return Ok(None),
        Content::Text { text, .. } => json!({ "text": text }),
        Content::Image(media) => return Ok(media_block("image", media)),
        Content::Audio(media) => return Ok(media_block("audio", media)),
        Content::Document(media) => return Ok(media_block("document", media)),
        Content::ToolCall {
            id,
            name,
            arguments,
            ..
        } => {
            let input = arguments_object(arguments)?;
            json!({ "toolUse": { "toolUseId": id, "name": name, "input": input } })
        }
        Content::ToolResult {
            id,
            content: content_of,
            is_error,
            ..
        } => {
            // WARN: a result's audio and other parts are dropped.
            let said = |c: &&Content| {
                matches!(
                    c,
                    Content::Text { .. } | Content::Image(_) | Content::Document(_)
                )
            };
            let mut content = Vec::new();
            for c in content_of.iter().filter(said) {
                content.extend(block(c)?);
            }
            if content.is_empty() {
                content.push(json!({ "text": EMPTY_RESULT }));
            }
            let mut result = json!({ "toolUseId": id, "content": content });
            if *is_error {
                result["status"] = "error".into();
            }
            json!({ "toolResult": result })
        }
        _ => return Ok(None),
    }))
}

/// What a tool result with nothing to say holds, as Converse takes no blank
/// text and needs at least one block.
const EMPTY_RESULT: &str = "(no output)";

/// A part as [`block`] has it, but a tool call or result as text, for a
/// request that offers no tools.
fn block_without_tools(part: &Content) -> Result<Vec<Value>, Fault> {
    Ok(match part {
        Content::ToolCall {
            id,
            name,
            arguments,
            ..
        } => {
            let arguments = match arguments.trim() {
                "" => "{}",
                said => said,
            };
            vec![json!({ "text": format!("[tool call {id}: {name} {arguments}]") })]
        }
        Content::ToolResult {
            id,
            content,
            is_error,
            ..
        } => {
            let flag = if *is_error { ", failed" } else { "" };
            let mut text = format!("[tool result {id}{flag}]");
            let mut media = Vec::new();
            for c in content {
                match c {
                    Content::Text { text: said, .. } => {
                        text.push('\n');
                        text.push_str(said);
                    }
                    // WARN: a result's audio and other parts are dropped, as in a `toolResult`.
                    Content::Image(_) | Content::Document(_) => media.extend(block(c)?),
                    _ => {}
                }
            }
            let mut blocks = vec![json!({ "text": text })];
            blocks.extend(media);
            blocks
        }
        _ => block(part)?.into_iter().collect(),
    })
}

/// Whether the request is written with a `toolConfig`: it has tools, and its
/// tool choice is not the kind's `None`, which Converse has no form for.
pub(super) fn is_offering_tools(chat: &Input) -> bool {
    !chat.tools.is_empty() && chat.options.tool_choice != Some(ToolChoice::None)
}

/// An `image`, `audio` or `document` block of `media`.
// WARN: Converse takes media as bytes of the types it names, and an image
// has no name; media by URL or of another type is dropped, as is the name.
fn media_block(kind: &str, media: &Media) -> Option<Value> {
    let MediaSource::Bytes(bytes) = &media.source else {
        return None;
    };
    let mime = match media.mime_type.as_str() {
        "image/jpg" => "image/jpeg",
        mime => mime,
    };
    let table = match kind {
        "image" => IMAGES,
        "audio" => AUDIO,
        _ => DOCUMENTS,
    };
    let source = json!({ "bytes": STANDARD.encode(bytes) });
    let mut block = json!({ "format": format_of(table, mime)?, "source": source });
    if kind == "document" {
        block["name"] = document_name(media.name.as_deref().unwrap_or("document")).into();
    }
    Some(json!({ kind: block }))
}

/// A document's name as Bedrock allows it: letters, digits, single spaces,
/// hyphens, parentheses and square brackets.
fn document_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        let c = match c {
            c if c.is_alphanumeric() || "-()[]".contains(c) => c,
            c if c.is_whitespace() => ' ',
            _ => '-',
        };
        if c != ' ' || !out.ends_with(' ') {
            out.push(c);
        }
    }
    match out.trim() {
        "" => "document".to_owned(),
        name => name.to_owned(),
    }
}

/// `toolConfig`: the tools and their choice. No tool choice of the kind's
/// `None` offers none.
pub(super) fn write_tools(chat: &Input, v: &mut Map<String, Value>) -> Result<(), Fault> {
    // WARN: Converse cannot turn off parallel tool calls; the ask is dropped.
    let tool = |t: &Tool| {
        let mut spec = Map::new();
        spec.insert("name".into(), t.name.as_str().into());
        if let Some(text) = &t.description {
            spec.insert("description".into(), text.as_str().into());
        }
        let schema = match t.parameters.is_object() {
            true => t.parameters.clone(),
            false => json!({ "type": "object" }),
        };
        spec.insert("inputSchema".into(), json!({ "json": schema }));
        json!({ "toolSpec": spec })
    };
    if !is_offering_tools(chat) {
        return Ok(());
    }
    let choice = match &chat.options.tool_choice {
        // WARN: Converse cannot narrow the tools; any is allowed.
        None
        | Some(
            ToolChoice::Auto
            | ToolChoice::Allowed {
                required: false, ..
            },
        ) => None,
        Some(ToolChoice::None) => return Ok(()),
        Some(ToolChoice::Required | ToolChoice::Allowed { required: true, .. }) => {
            Some(json!({ "any": {} }))
        }
        Some(ToolChoice::Tool(name)) => Some(json!({ "tool": { "name": name } })),
        Some(_) => return Err(untranslatable("a tool choice this format has no form for")),
    };
    let tools: Vec<Value> = chat.tools.iter().map(tool).collect();
    let mut config = json!({ "tools": tools });
    if let Some(choice) = choice {
        config["toolChoice"] = choice;
    }
    v.insert("toolConfig".into(), config);
    Ok(())
}

/// `inferenceConfig` and the reasoning in `additionalModelRequestFields`.
pub(super) fn write_config(chat: &Input, v: &mut Map<String, Value>) -> Result<(), Fault> {
    let o = &chat.options;
    // WARN: an end user's id has no field in Converse; dropped silently.
    match &o.response_format {
        None | Some(ResponseFormat::Text) => {}
        Some(ResponseFormat::JsonSchema {
            name,
            description,
            schema,
            ..
        }) => {
            let mut json_schema = json!({ "schema": schema.to_string(), "name": name });
            if let Some(description) = description {
                json_schema["description"] = description.as_str().into();
            }
            let structure = json!({ "jsonSchema": json_schema });
            let format = json!({ "type": "json_schema", "structure": structure });
            v.insert("outputConfig".into(), json!({ "textFormat": format }));
        }
        // WARN: JSON without a schema has no field; the prompt asks for it.
        Some(_) => {}
    }
    // Converse's `thinking`, `output_config` and `top_k` are Claude's: another model refuses them.
    // WARN: another model's reasoning, which it names its own way, is dropped,
    // as is an ask to withhold the thinking.
    let mut call = claude_call(chat, v);
    let mut config = Map::new();
    set(&mut config, "maxTokens", call.get("max_tokens").cloned());
    set(&mut config, "temperature", call.get("temperature").cloned());
    set(&mut config, "topP", call.get("top_p").cloned());
    set(&mut config, "stopSequences", stop_json(&o.stop));
    if !config.is_empty() {
        v.insert("inferenceConfig".into(), config.into());
    }
    call.retain(|key, _| matches!(key.as_str(), "thinking" | "output_config" | "top_k"));
    if !call.is_empty() {
        v.insert("additionalModelRequestFields".into(), call.into());
    }
    Ok(())
}

/// The Anthropic call of `chat` beside the Converse call `v`, but its
/// messages, as the Anthropic writer writes it and fits it to a Claude
/// ([`fit_thinking`]); a tool choice the Claude refuses to force leaves `v`.
/// Converse's temperature is at most 1, too.
fn claude_call(chat: &Input, v: &mut Map<String, Value>) -> Map<String, Value> {
    let o = &chat.options;
    let claude = chat
        .model
        .as_deref()
        .is_some_and(|m| m.to_ascii_lowercase().contains("claude"));
    // WARN: an effort Anthropic has no level for is dropped.
    let effort = o.reasoning.as_ref().and_then(|r| r.effort);
    let effort = effort.and_then(|e| effort_name(e).ok().flatten());
    let choice = v.get("toolConfig").and_then(|c| c.get("toolChoice"));
    let choice = choice.and_then(|c| c.as_object()?.keys().next().cloned());
    let call = [
        ("model", chat.model.clone().map(Into::into)),
        ("thinking", write_thinking(chat).filter(|_| claude)),
        (
            "output_config",
            effort.filter(|_| claude).map(|e| json!({ "effort": e })),
        ),
        ("tool_choice", choice.map(|c| json!({ "type": c }))),
        ("max_tokens", o.max_output_tokens.map(Into::into)),
        ("top_k", o.top_k.filter(|_| claude).map(Into::into)),
    ];
    for (key, value) in call.clone() {
        set(v, key, value);
    }
    // An effort thinks to its budget before a temperature beside it is dropped.
    effort_thinking(v);
    fit_effort(v);
    // Thinking adaptively is no budget, but takes no other sampling either.
    let thinking = v.get("thinking").filter(|t| t["type"] != "disabled");
    let budget = thinking.map(|t| t["budget_tokens"].as_u64().unwrap_or(0));
    let max = v.get("max_tokens").and_then(Value::as_u64);
    let (max, temperature, top_p) = claude_sampling(o, max, budget);
    let sampling = [
        ("max_tokens", max.map(Into::into)),
        ("temperature", temperature.map(Into::into)),
        ("top_p", top_p.map(Into::into)),
    ];
    for (key, value) in sampling.clone() {
        set(v, key, value);
    }
    fit_sampling(v);
    fit_thinking(v);
    let call: Map<String, Value> = call
        .iter()
        .chain(&sampling)
        .filter_map(|(key, _)| Some((key.to_string(), v.shift_remove(*key)?)))
        .collect();
    let unforced = call.get("tool_choice").is_some_and(|c| c["type"] == "auto");
    if let Some(Value::Object(config)) = v.get_mut("toolConfig").filter(|_| unforced) {
        config.remove("toolChoice");
    }
    call
}
