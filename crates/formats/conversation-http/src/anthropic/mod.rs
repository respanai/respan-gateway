//! Anthropic Messages: `POST /v1/messages`, JSON or SSE, of the
//! conversation kind, as a [`Schema`].
//!
//! # Responses as events
//!
//! A stream and a whole body decode into the same events, by these rules:
//!
//! - [`Output::Start`] comes from `message_start`, or the body's `id` and
//!   `model`; its `native` holds the message's other fields.
//! - Blocks are numbered by their `index`. A `text`, `tool_use` or
//!   `thinking` block opens a [`Block::Text`], [`Block::ToolCall`] or
//!   [`Block::Reasoning`]; `text_delta`, `input_json_delta` and
//!   `thinking_delta` are its deltas, and `content_block_stop` its end. A
//!   whole body's blocks are the same events, one delta each. A
//!   `thinking_delta` that says more than its text (`estimated_tokens`, the
//!   progress of thinking that is not shown) is also an
//!   [`Output::BlockNative`] of the event without the text.
//! - `message_delta`'s `stop_reason` is the [`Output::Finish`]; `usage` of
//!   `message_start` and `message_delta` are [`Output::Usage`] increments.
//! - A block's fields the kind has no place for are its
//!   [`Output::BlockFields`].
//! - What else the kind has no form for is a native of this format, as the
//!   stream event that carries it: an [`Output::BlockNative`] if it has an
//!   `index` (a block of another type, its deltas and stop, citations), else
//!   an [`Output::Native`] (`ping`, a `stop_sequence` as a `message_delta`,
//!   an event of an unknown type). The block's number is the `index` written.
//!   In a whole body a block of another type is a `content_block_start` of
//!   the whole block.
//!   `message_stop` ends the stream.
//!
//! Encoders do the reverse. A stream's blocks are written one at a time, as
//! Anthropic does: a block that opens while another is open waits, with its
//! deltas, until that one ends. A whole body is written from the events
//! collected, empty text blocks left out, as Anthropic refuses them.
//!
//! A call the gateway ran ([`Block::GatewayCall`]) is an `mcp_tool_use` block
//! of the server `respan-gateway`, and its result ([`Block::ToolResult`]) the
//! `mcp_tool_result` after it. A stream writes each whole as it ends: the
//! call's input is in its `content_block_start`, with no `input_json_delta`,
//! as an SDK without the beta types drops those deltas of an `mcp_tool_use`. A request's assistant message with such a
//! pair has it read back as the kind's tool call, and its result a user's
//! message after it; another server's blocks stay native.

mod decode;
mod encode;
mod output_schema;
mod request;
#[cfg(test)]
mod tests;

use crate::schema::{
    Asked, GATEWAY_SERVER, Names, Own, Schema, UsageFields, arguments_object, check_usage,
    claude_sampling, count, decode_content, decode_message, edit_native, encode_content,
    encode_message, merge_details, merge_fields, merge_into, merge_missing, own_fields,
    said_arguments, says, sealed, set, stop_json, unsupported_fields, unwritable_content,
    usage_extra,
};
use respan_gateway_conversation::{
    Assembled, AssembledItem, Block, CacheMark, Content, Finish, Input, Message, Output, Role,
    Usage,
};
use respan_gateway_core::Provider;
use respan_gateway_core::{Connection, Fault, Format};
use respan_gateway_http::{ClientIo, Encoder, ProviderIo, http};
use respan_gateway_http::{Connect, KeyIn, Upstream};
use serde_json::{Map, Value, json};
use std::marker::PhantomData;

use decode::AnthropicDecoder;
use encode::EventStream;
pub(crate) use request::{
    effort_name, effort_thinking, fit_effort, fit_sampling, fit_thinking, write_thinking,
};
use request::{
    ran_steps, read_effort, read_output, read_thinking, read_tools_of, signed, write_output,
    write_tools,
};

/// The `max_tokens` of a translated request without one, as it is required.
const DEFAULT_MAX_TOKENS: u64 = 4096;

const FINISH: Names<Finish, AnthropicMessages> = Names(
    &[
        ("end_turn", Finish::Stop),
        ("stop_sequence", Finish::Stop),
        ("max_tokens", Finish::Length),
        ("tool_use", Finish::ToolUse),
        ("refusal", Finish::Filtered),
    ],
    PhantomData,
);

/// A reason as a [`Finish`]: a full context window or compaction is the token
/// limit to another format.
fn finish_of(reason: &str) -> Finish {
    match reason {
        "model_context_window_exceeded" | "compaction" => {
            Finish::native(AnthropicMessages::native(reason), Some(Finish::Length))
        }
        // A tool loop Anthropic paused, such as a long web search: incomplete.
        "pause_turn" => Finish::native(AnthropicMessages::native(reason), Some(Finish::Length)),
        _ => FINISH.finish(reason),
    }
}

/// This format's name.
const ANTHROPIC: &str = "anthropic-messages";

/// Anthropic Messages, named `anthropic-messages`: a `POST` to any path
/// ending in `/v1/messages`. The provider's base URL leaves out the
/// version (`https://api.anthropic.com`); `anthropic-version: 2023-06-01`
/// is sent if none is set.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnthropicMessages;

impl AnthropicMessages {
    /// This format's name, `anthropic-messages`.
    pub fn name(&self) -> &'static str {
        ANTHROPIC
    }
}

impl Format<ClientIo, Input, Output> for AnthropicMessages {
    fn name(&self) -> &str {
        ANTHROPIC
    }
    fn matches(&self, io: &ClientIo) -> bool {
        self.accepts(io.request())
    }
    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        self.bind_client(io)
    }
}

/// Its spec's: the key in `x-api-key`, over HTTP.
impl Upstream for AnthropicMessages {
    fn name(&self) -> &str {
        ANTHROPIC
    }

    fn key(&self) -> KeyIn {
        KeyIn::Header("x-api-key")
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for AnthropicMessages {
    fn name(&self) -> &str {
        ANTHROPIC
    }
    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        self.bind_provider(io)
    }
}

/// Keys a conversation has a place for, or that change no output.
const KNOWN: &[&str] = &[
    "model",
    "messages",
    "system",
    "max_tokens",
    "temperature",
    "top_p",
    "top_k",
    "stop_sequences",
    "stream",
    "metadata",
];

/// Roles written in messages; leading instructions have their own field.
const ROLES: Names<Role> = Names(
    &[("user", Role::User), ("assistant", Role::Assistant)],
    PhantomData,
);

/// Clients can also send inline instructions in messages.
const READ_ROLES: Names<Role> = Names(
    &[
        ("system", Role::System),
        ("user", Role::User),
        ("assistant", Role::Assistant),
    ],
    PhantomData,
);

/// Whether `m` was read from an inline Anthropic `system` message in `messages`.
fn is_inline_system(m: &Message) -> bool {
    m.role == Role::System
        && AnthropicMessages::fields(&m.native).get("role") == Some(&Value::from("system"))
}

/// Whether a message belongs in Anthropic's top-level system prompt:
/// instructions other than an inline Anthropic `system` message.
fn is_top_system(m: &Message) -> bool {
    matches!(m.role, Role::System | Role::Developer) && !is_inline_system(m)
}

/// The parts of the leading system messages, as the system prompt, and
/// the rest, where a later translated system message is a user's.
// WARN: a system message's own fields have no place in the prompt; dropped.
fn split_system(chat: &Input) -> (Vec<Content>, &[Message]) {
    let lead = chat
        .messages
        .iter()
        .take_while(|m| is_top_system(m))
        .count();
    let (system, rest) = chat.messages.split_at(lead);
    let parts = system.iter().flat_map(|m| m.content.iter().cloned());
    (parts.collect(), rest)
}

/// `m` as Anthropic takes it: its signed reasoning a `thinking` block,
/// without reasoning it did not sign, which it refuses and lets an earlier
/// turn leave out, and without empty text parts if it says something else,
/// such as a tool call.
fn writable(m: &Message) -> std::borrow::Cow<'_, Message> {
    let mut m = std::borrow::Cow::Borrowed(m);
    if m.content
        .iter()
        .any(|c| matches!(c, Content::Reasoning { .. } | Content::Signature(_)))
    {
        let content = sealed(&m.content)
            .filter_map(|(part, signature)| match part {
                Content::Reasoning { text, native } => {
                    let mut block =
                        json!({ "type": "thinking", "thinking": text, "signature": signature? });
                    merge_missing(&mut block, AnthropicMessages::fields(native).clone());
                    Some(Content::Native(AnthropicMessages::native(block)))
                }
                // WARN: Anthropic signs only thinking; another part's signature is dropped here, silently.
                Content::Signature(_) => None,
                part => Some(part.clone()),
            })
            .collect();
        m.to_mut().content = content;
    }
    let empty = |c: &Content| matches!(c, Content::Text { text, .. } if text.is_empty());
    if m.content.iter().any(empty) && !m.content.iter().all(empty) {
        m.to_mut().content.retain(|c| !empty(c));
    }
    m
}

/// Whether a message says nothing: no content, or only empty text, and no
/// fields but those another format drops.
fn is_empty(m: &Message) -> bool {
    let empty = |c: &Content| matches!(c, Content::Text { text, .. } if text.is_empty());
    m.content.iter().all(empty) && unsaid(m)
}

/// Whether a message's fields are none Anthropic writes beyond its own role.
fn unsaid(m: &Message) -> bool {
    AnthropicMessages::fields(&m.native)
        .keys()
        .all(|k| k == "role")
}

/// Anthropic counts no reasoning apart from the output.
const USAGE: UsageFields = UsageFields {
    cache_writes: true,
    reasoning: false,
};

impl Schema for AnthropicMessages {
    const NAME: &'static str = ANTHROPIC;
    const PATH: &'static str = "/v1/messages";
    /// The API version sent when the client names none.
    const HEADERS: &'static [(&'static str, &'static str)] = &[("anthropic-version", "2023-06-01")];
    const CARRIED: &'static [&'static str] = &["anthropic-version", "anthropic-beta"];
    const CARRIED_QUERY: &'static [&'static str] = &["beta"];
    const OWN: &'static [&'static str] = &["metadata", "output_config", "thinking"];
    type Decoding = AnthropicDecoder;

    fn cache_field(mark: CacheMark) -> Option<(&'static str, Value)> {
        let field = match mark {
            CacheMark::Default => json!({ "type": "ephemeral" }),
            CacheMark::Long => json!({ "type": "ephemeral", "ttl": "1h" }),
            _ => return None,
        };
        Some(("cache_control", field))
    }

    /// A lifetime it spells out that is its default stays the part's own.
    fn cache_mark(fields: &Map<String, Value>) -> Option<(&'static str, CacheMark)> {
        let key = "cache_control";
        [CacheMark::Default, CacheMark::Long]
            .into_iter()
            .find(|mark| Self::cache_field(*mark).is_some_and(|(_, f)| fields.get(key) == Some(&f)))
            .map(|mark| (key, mark))
    }

    /// A client of another format names its reasoning by an effort alone:
    /// Claude thinks as its model does for it (`effort_thinking`), to an
    /// effort it has (`fit_effort`), and is sent only the sampling it takes
    /// (`fit_sampling`).
    fn translated(_: &Input, v: &mut Map<String, Value>) {
        effort_thinking(v);
        fit_effort(v);
        fit_sampling(v);
    }

    /// Claude is sent only the thinking its model takes (`fit_thinking`).
    fn prepare_call(v: &mut Map<String, Value>) {
        fit_thinking(v);
    }

    /// The thinking, tool choice and sampling a Messages client wrote, as it
    /// wrote them, before its model's fit ([`Schema::prepare_call`]).
    fn respell(original: &Value, v: &mut Map<String, Value>) {
        for key in [
            "thinking",
            "tool_choice",
            "max_tokens",
            "temperature",
            "top_p",
        ] {
            if let Some(value) = original.get(key).filter(|value| !value.is_null()) {
                v.insert(key.into(), value.clone());
            }
        }
    }

    fn decoder(&self) -> AnthropicDecoder {
        AnthropicDecoder::default()
    }

    fn decode_body(&self, v: &Value, out: &mut Vec<Output>) -> Result<(), Fault> {
        self.decoder().body(v, out)
    }

    fn decode_part(p: &Value) -> Result<Option<Content>, Fault> {
        request::decode_part(p)
    }

    fn encode_part(c: &Content) -> Result<Value, Fault> {
        request::encode_part(c)
    }

    fn stream_encoder(&self, _asked: Asked) -> Box<dyn Encoder<Output>> {
        Box::new(EventStream::default())
    }

    /// Anthropic's 529 (`overloaded_error`) says what HTTP's 503 does: the
    /// service is overloaded, try later. So it reads as a 503, which retry
    /// ([`retryable`](respan_gateway_http_faults::retryable)), routing and a client
    /// of any format understand; the answer as it came, 529, stays for a
    /// relay of its error body
    /// ([`ProviderError`](respan_gateway_http_faults::ProviderError)).
    fn status(status: http::StatusCode) -> http::StatusCode {
        match status.as_u16() {
            529 => http::StatusCode::SERVICE_UNAVAILABLE,
            _ => status,
        }
    }

    /// The system prompt becomes a leading system message.
    fn decode_json(&self, v: &Value) -> Result<Input, Fault> {
        let mut chat = Input::default();
        chat.options.max_output_tokens = v["max_tokens"].as_u64();
        chat.options.temperature = v["temperature"].as_f64();
        chat.options.top_p = v["top_p"].as_f64();
        chat.options.top_k = v["top_k"].as_u64();
        chat.options.stop = v["stop_sequences"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(Into::into))
            .collect();
        chat.user = v["metadata"]["user_id"].as_str().map(Into::into);
        chat.native = AnthropicMessages::native(unsupported_fields(v, KNOWN, &[]));
        // Metadata beside the user id is kept for this format to write again.
        let others = v["metadata"].as_object().into_iter().flatten();
        let others: Map<String, Value> = others
            .filter(|(k, x)| *k != "user_id" && says(x))
            .map(|(k, x)| (k.clone(), x.clone()))
            .collect();
        if !others.is_empty() {
            edit_native::<Self, _>(&mut chat.native, |f| {
                f.insert("metadata".into(), others.into())
            });
        }
        if says(&v["system"]) {
            let mut system = Message::new(Role::System, "");
            system.content = decode_content::<Self>(&v["system"])?;
            chat.messages.push(system);
        }
        for m in v["messages"].as_array().into_iter().flatten() {
            let mut message = decode_message::<Self>(m, &READ_ROLES)?;
            if message.role == Role::System {
                edit_native::<Self, _>(&mut message.native, |f| {
                    f.insert("role".into(), "system".into());
                });
            }
            signed(&mut message, &m["content"]);
            chat.messages.extend(ran_steps(message)?);
        }
        read_tools_of(v, &mut chat);
        read_output(v, &mut chat);
        read_thinking(&mut chat);
        read_effort(&mut chat);
        crate::schema::lift_marks::<Self>(&mut chat);
        Ok(chat)
    }

    fn encode_json(&self, chat: &Input) -> Result<Map<String, Value>, Fault> {
        let (system, rest) = split_system(chat);
        let thinking = write_thinking(chat);
        // Anthropic's `max_tokens` must exceed the thinking budget.
        let budget = thinking.as_ref().and_then(|t| t["budget_tokens"].as_u64());
        let mut v = Map::new();
        let o = &chat.options;
        let max = o.max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        let (max_tokens, temperature, top_p) = claude_sampling(o, Some(max), budget);
        v.insert("max_tokens".into(), max_tokens.unwrap_or(max).into());
        set(
            &mut v,
            "system",
            (!system.is_empty())
                .then(|| encode_content::<Self>(&system))
                .transpose()?,
        );
        // Anthropic refuses an empty turn but the last; dropping one leaves
        // consecutive turns of a role, which it combines.
        let last = rest.len().saturating_sub(1);
        let kept = rest
            .iter()
            .map(writable)
            .enumerate()
            .filter(|(i, m)| *i == last || !is_empty(m));
        let messages = kept.map(|(_, m)| {
            let mut encoded = encode_message::<Self>(&m, &ROLES)?;
            if is_inline_system(&m)
                && m.content.is_empty()
                && let Some(obj) = encoded.as_object_mut()
            {
                obj.insert("content".into(), json!([]));
            }
            Ok::<_, Fault>(encoded)
        });
        let mut messages: Vec<Value> = messages.collect::<Result<_, _>>()?;
        // WARN: a message whose every part was dropped is left out, except a
        // directive-only inline system message carrying its own fields.
        messages.retain(|m| {
            m["content"] != json!([])
                || (m["role"] == "system" && m.as_object().is_some_and(|o| o.len() > 2))
        });
        if messages.is_empty() {
            return Err(Fault::bad_request(
                "Anthropic needs at least one user or assistant message",
            ));
        }
        v.insert("messages".into(), messages.into());
        set(&mut v, "temperature", temperature.map(Into::into));
        set(&mut v, "top_p", top_p.map(Into::into));
        set(&mut v, "top_k", o.top_k.map(Into::into));
        set(&mut v, "stop_sequences", stop_json(&chat.options.stop));
        let mut metadata = Value::Object(Map::new());
        if let Some(user) = chat
            .user
            .as_ref()
            .or(chat.options.safety_identifier.as_ref())
        {
            metadata["user_id"] = user.as_str().into();
        }
        if let Some(more) = Self::fields(&chat.native)
            .get("metadata")
            .and_then(Value::as_object)
        {
            merge_fields(&mut metadata, more);
        }
        let empty = metadata.as_object().is_none_or(Map::is_empty);
        set(&mut v, "metadata", (!empty).then_some(metadata));
        write_tools(chat, &mut v)?;
        write_output(chat, &mut v)?;
        set(&mut v, "thinking", thinking);
        Ok(v)
    }

    fn is_response(v: &Value) -> bool {
        v["type"] == "message"
    }

    /// The blocks in the order they came, empty text left out.
    fn encode_whole(&self, whole: &Assembled) -> Result<Value, Fault> {
        check_usage(&whole.usage, USAGE)?;
        let mut content: Vec<Value> = Vec::new();
        // Where each block, by number, is in `content`, and the JSON text of
        // the input of an event-made block, which is parsed at the end.
        let mut at: Vec<(u32, usize)> = Vec::new();
        let mut input: Vec<(usize, String)> = Vec::new();
        // The fields of blocks that come next.
        let mut fields: Vec<(u32, Map<String, Value>)> = Vec::new();
        let mut stop = StopFields::default();
        for item in whole.items() {
            match item {
                AssembledItem::Block(part) => {
                    let block = match &part.kind {
                        Block::Text if part.text.is_empty() => continue,
                        Block::Text => json!({ "type": "text", "text": part.text }),
                        Block::Reasoning => {
                            let mut b = json!({ "type": "thinking", "thinking": part.text });
                            if let Some(s) = whole.signature(part.block) {
                                b["signature"] = s.into();
                            }
                            b
                        }
                        Block::ToolCall { id, name } => {
                            let input = said_arguments(&part.text);
                            json!({ "type": "tool_use", "id": id, "name": name, "input": input })
                        }
                        Block::GatewayCall { id, name } => {
                            let input =
                                arguments_object(&part.text).map_err(|_| unwritable_content())?;
                            ran_call(id, name, input)
                        }
                        Block::ToolResult { id, is_error } => ran_result(id, *is_error, &part.text),
                        _ => return Err(unwritable_content()),
                    };
                    let mut block = block;
                    if let Some(i) = fields.iter().position(|(b, _)| *b == part.block) {
                        merge_fields(&mut block, &fields.remove(i).1);
                    }
                    at.push((part.block, content.len()));
                    content.push(block);
                }
                AssembledItem::Signature { block: None, data } => {
                    content.push(json!({ "type": "redacted_thinking", "data": data }));
                }
                // WARN: Anthropic signs only thinking; another block's signature is dropped here, silently.
                AssembledItem::Signature { .. } => {}
                AssembledItem::BlockFields { block, native } if Self::value(native).is_some() => {
                    let native = Self::fields(native);
                    match at.iter().find(|(b, _)| b == block) {
                        Some((_, place)) => merge_fields(&mut content[*place], native),
                        None => fields.push((*block, native.clone())),
                    }
                }
                AssembledItem::Native(n) if Self::value(n).is_some() => {
                    let raw = Self::value(n).unwrap_or_default();
                    match raw["type"].as_str() {
                        Some("ping") => {}
                        Some("message_delta") => stop.add(raw),
                        // WARN: an event of a type a body has no place for is dropped.
                        _ => {}
                    }
                }
                AssembledItem::BlockNative { block, native } if Self::value(native).is_some() => {
                    let raw = Self::value(native).unwrap_or_default();
                    let place = at.iter().find(|(b, _)| b == block).map(|(_, place)| *place);
                    match (raw["type"].as_str(), place) {
                        (Some("content_block_start"), _) => {
                            at.push((*block, content.len()));
                            content.push(raw["content_block"].clone());
                        }
                        (Some("content_block_stop"), _) => {}
                        (Some("content_block_delta"), Some(place)) => {
                            let delta = &raw["delta"];
                            match delta["type"].as_str() {
                                Some("citations_delta") => {
                                    let cites = &mut content[place]["citations"];
                                    if !cites.is_array() {
                                        *cites = json!([]);
                                    }
                                    if let Some(cites) = cites.as_array_mut() {
                                        cites.push(delta["citation"].clone());
                                    }
                                }
                                Some("input_json_delta") => {
                                    let json = delta["partial_json"].as_str().unwrap_or_default();
                                    match input.iter_mut().find(|(p, _)| *p == place) {
                                        Some((_, text)) => text.push_str(json),
                                        None => input.push((place, json.to_owned())),
                                    }
                                }
                                // WARN: a delta a body has no place for is dropped.
                                _ => {}
                            }
                        }
                        // WARN: so is an event of a block that never started.
                        _ => {}
                    }
                }
                // Another format's: only a client of that format could read it.
                _ => {}
            }
        }
        for (place, text) in input {
            content[place]["input"] = said_arguments(&text);
        }
        let finish = whole.finish.as_ref().unwrap_or(&Finish::Stop);
        let (id, model) = whole
            .start
            .as_ref()
            .map(|s| (s.id.as_str(), s.model.as_str()))
            .unwrap_or_default();
        let mut body = Map::new();
        body.insert("id".into(), id.into());
        body.insert("type".into(), "message".into());
        body.insert("role".into(), "assistant".into());
        body.insert("model".into(), model.into());
        body.extend(own_fields::<AnthropicMessages>(whole.start.as_ref()));
        body.insert("content".into(), content.into());
        body.insert("stop_reason".into(), stop.reason(finish)?.into());
        let sequence = stop.delta.get("stop_sequence").cloned();
        body.insert("stop_sequence".into(), sequence.unwrap_or(Value::Null));
        body.insert("usage".into(), usage_body(&whole.usage, &stop.usage));
        body.extend(stop.top);
        Ok(body.into())
    }

    fn error_body(fault: &Fault) -> Value {
        let error = json!({ "type": fault.code(), "message": fault.message() });
        json!({ "type": "error", "error": merge_details(error, fault) })
    }
}

/// A call the gateway ran, as an `mcp_tool_use` block of its server
/// ([`GATEWAY_SERVER`]).
fn ran_call(id: &str, name: &str, input: Value) -> Value {
    json!({
        "type": "mcp_tool_use", "id": id, "name": name, "server_name": GATEWAY_SERVER,
        "input": input,
    })
}

/// What the tool of a call the gateway ran answered, as an
/// `mcp_tool_result` block.
fn ran_result(id: &str, is_error: bool, text: &str) -> Value {
    let content = json!([{ "type": "text", "text": text }]);
    json!({
        "type": "mcp_tool_result", "tool_use_id": id, "is_error": is_error, "content": content,
    })
}

/// What a `message_delta` [`Output::Native`] says beyond the finish and usage:
/// fields of its `delta`, such as the stop sequence, and its own.
#[derive(Debug, Default)]
struct StopFields {
    delta: Map<String, Value>,
    top: Map<String, Value>,
    /// The usage fields that have no unit, such as the cache breakdown.
    usage: Map<String, Value>,
}

impl StopFields {
    /// The reason to write for `finish`: a stop that hit a sequence says so.
    fn reason<'a>(&self, finish: &'a Finish) -> Result<&'a str, Fault> {
        match (finish, self.delta.get("stop_sequence")) {
            (Finish::Stop, Some(Value::String(_))) => Ok("stop_sequence"),
            _ => FINISH.reason(finish),
        }
    }

    fn add(&mut self, raw: &Value) {
        for (key, value) in raw.as_object().into_iter().flatten() {
            match (key.as_str(), value.as_object()) {
                ("type", _) => {}
                ("usage", Some(usage)) => merge_into(&mut self.usage, usage),
                ("delta", Some(delta)) => self.delta.extend(delta.clone()),
                _ => _ = self.top.insert(key.clone(), value.clone()),
            }
        }
    }
}

/// Usage as this format reports it: the cache reads and writes beside the
/// input they are part of, and reasoning as `thinking_tokens`.
fn usage_body(u: &Usage, native: &Map<String, Value>) -> Value {
    let (cached, written) = (u.cached_input_tokens, u.cache_write_input_tokens);
    let mut body = json!({
        "input_tokens": u.input_tokens.saturating_sub(cached).saturating_sub(written),
        "output_tokens": u.output_tokens,
    });
    if cached > 0 {
        body["cache_read_input_tokens"] = json!(cached);
    }
    if written > 0 {
        body["cache_creation_input_tokens"] = json!(written);
    }
    // A usage read in this format says its own lifetimes, in `native`.
    let long = u.cache_write_long_input_tokens.min(written);
    if long > 0 {
        body["cache_creation"] = json!({
            "ephemeral_5m_input_tokens": written - long,
            "ephemeral_1h_input_tokens": long,
        });
    }
    if u.reasoning_tokens > 0 {
        body["output_tokens_details"] = json!({ "thinking_tokens": u.reasoning_tokens });
    }
    merge_fields(&mut body, native);
    body
}

/// What a usage object says that has no unit: the cache breakdown, the
/// service tier, and details beside the thinking count.
fn extra_usage(u: &Value) -> Map<String, Value> {
    let known = [
        "input_tokens",
        "output_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ];
    let details: [(&str, &[&str]); 1] = [("output_tokens_details", &["thinking_tokens"])];
    usage_extra(u, &known, &details)
}

/// Usage totals; [`Usage::input_tokens`] includes the cache reads and
/// writes Anthropic counts apart.
fn usage_of(u: &Value) -> Result<Usage, Fault> {
    let n = |key: &str| count(u.get(key));
    let mut usage = Usage::default();
    let input = n("input_tokens")?;
    let cached = n("cache_read_input_tokens")?;
    let written = n("cache_creation_input_tokens")?;
    let long = count(u.pointer("/cache_creation/ephemeral_1h_input_tokens"))?;
    if input.is_some() || cached.is_some() || written.is_some() || long.is_some() {
        let cached = cached.unwrap_or(0);
        let written = written.unwrap_or(0);
        usage.input_tokens = input
            .unwrap_or(0)
            .saturating_add(cached)
            .saturating_add(written);
        usage.cached_input_tokens = cached;
        usage.cache_write_input_tokens = written;
        usage.cache_write_long_input_tokens = long.unwrap_or(0).min(written);
    }
    usage.output_tokens = n("output_tokens")?.unwrap_or(0);
    let thinking = u.pointer("/output_tokens_details/thinking_tokens");
    usage.reasoning_tokens = count(thinking)?.unwrap_or(0);
    Ok(usage)
}
