//! OpenAI Responses: `POST /responses`, JSON or SSE, of the conversation
//! kind, as a [`Schema`] ([`OpenAiResponses`]).
//!
//! # Requests
//!
//! `instructions` is a leading system message and `input` the messages after
//! it; a leading system message is written back as `instructions` only if it
//! came so, any other as a message item of its role. A string is one user
//! message, and an array's items are messages (`input_text`, `input_image`
//! and `input_file` parts), an assistant's function calls and reasoning, and
//! function call outputs as the results of a user message. Consecutive items
//! of an assistant are one assistant message (`request` says how an item's own
//! fields are kept). An `mcp_call` of the server `respan-gateway`, a call the
//! gateway ran, is the assistant's tool call, and its output or error a user's
//! message of its result after it. Function
//! tools, `tool_choice`, `parallel_tool_calls`, `max_output_tokens`,
//! `temperature`, `top_p`, `user`, `text.format` and `reasoning` (its `effort`,
//! and a `summary` of `auto`) are the kind's.
//!
//! A call whose client speaks another format, which can name no response,
//! asks to store nothing (`store: false`) and, unless its model is a GPT
//! before GPT-5, which has no reasoning and refuses the ask, for its
//! reasoning encrypted (`include: ["reasoning.encrypted_content"]`), as that
//! reasoning's signature, which its client sends back, is the only way it
//! reaches a later call. A call in this format to such a GPT is written
//! that ask only if the request it came as made it: one a plugin added to
//! the call, before the model it is sent was chosen, is not. (Responses over
//! WebSocket adds the ask to a `store: false` turn before it is a request,
//! so there it reads as the client's own.)
//!
//! What the kind has no form for stays native to this format and is dropped
//! in translation: `previous_response_id` and `conversation` (another
//! provider cannot resolve them; the gateway's `plugins.responses` resolves
//! both itself), `include`, `truncation`,
//! the rest of `reasoning` (`generate_summary`, a summary but `auto`), `metadata`, built-in tools (web search,
//! file search, computer use, code interpreter, MCP) and the items they
//! make, and the rest of what the request says beyond the spec's defaults.
//! Namespaces of function tools are flattened to `{namespace}__{name}` for
//! other formats and rebuilt for Responses, with matching calls mapped back
//! to `{name, namespace}`.
//! A request with stop sequences cannot be written, as Responses has none.
//!
//! # Responses as events
//!
//! A stream and a whole body decode into the same events, by these rules:
//!
//! - [`Output::Start`] comes from `response.created` (or the body), with the
//!   response's own fields, such as the settings it echoes, in its `native`;
//!   those a later event changes are one [`Output::Native`]
//!   `{"type": "response_fields", "fields": {..}}`.
//! - A message's output text is a [`Block::Text`](respan_gateway_conversation::Block::Text) (one per content part), a
//!   `function_call` a [`Block::ToolCall`](respan_gateway_conversation::Block::ToolCall) named by its `call_id`, and a
//!   `reasoning` item a [`Block::Reasoning`](respan_gateway_conversation::Block::Reasoning) of its summary, whose parts are
//!   joined as paragraphs. A message's text streamed without its part's
//!   `response.content_part.added`, as some vendors send it, opens the part
//!   at its first delta. Blocks are numbered in the order they open;
//!   `output_index`, `content_index`, `summary_index` and `sequence_number`
//!   are not the kind's, and are written anew.
//! - The terminal event gives the usage ([`Output::Usage`]), and the status
//!   the [`Output::Finish`]: `completed` is a stop, or a tool use if the
//!   response called a function, and `incomplete` its reason
//!   (`max_output_tokens` the token limit, `content_filter` a filter, else a
//!   native reason). `response.failed` and `error` are the stream's failure.
//! - The item's fields the kind has no place for, such as its `id`, are its
//!   [`Output::BlockFields`] before its block opens, and an annotation one
//!   [`Output::BlockNative`] of its block; the usage object's other fields
//!   are `{"type": "usage_fields", ..}`. Another format drops them all.
//! - An item the kind has no form for (a built-in tool's call, a refusal)
//!   is a native of each of its events as they came, or, from a whole body,
//!   one `response.output_item.done`; any other format drops it.
//!
//! Encoders do the reverse. A stream is written as the documented sequence
//! (`response.created`, `response.in_progress`, each item's `added`, content
//! part, delta, `done` events, and the terminal event with the response
//! whole), one item at a time, with ids and indexes made when the events
//! have none. A whole body is the response, its `output` the blocks in the
//! order they opened. A call the gateway ran ([`Block::GatewayCall`]) and its
//! result ([`Block::ToolResult`]) are one `mcp_call` item of the server
//! `respan-gateway`, named by the call's id: its arguments stream as
//! `response.mcp_call_arguments.delta`, and it ends, `completed` or
//! `failed`, with its result.
//!
//! [`Block::GatewayCall`]: respan_gateway_conversation::Block::GatewayCall
//! [`Block::ToolResult`]: respan_gateway_conversation::Block::ToolResult
//!
//! Not carried: log probabilities, which are written empty.
//!
//! # Conversations
//!
//! OpenAI's Conversations API is this format's too ([`conversations`]): its
//! requests are clients of it, answered by whoever keeps conversations.

pub mod conversations;
mod decode;
mod encode;
mod request;
#[cfg(test)]
mod tests;

use crate::openai::error_type;
use crate::schema::{
    Asked, Own, Schema, UsageFields, count, edit_native, merge_details, merge_fields, own_fields,
    unsupported_fields, unwritable_content, usage_extra,
};

use respan_gateway_conversation::{
    Assembled, CacheMark, Content, Finish, Input, Output, Start, Usage,
};
use respan_gateway_core::Provider;
use respan_gateway_core::{Connection, Fault, Format};
use respan_gateway_http::{ClientIo, Encoder, ProviderIo};
use respan_gateway_http::{Connect, Upstream};
use serde_json::{Map, Value, json};

pub use decode::ResponsesDecoder;

/// The wire format's name ([`Schema::NAME`]).
const RESPONSES: &str = "openai-responses";

/// The type of the native that carries the usage's other fields.
const USAGE_FIELDS: &str = "usage_fields";
/// The type of the native that carries the response's fields that changed.
const RESPONSE_FIELDS: &str = "response_fields";

/// OpenAI Responses, `openai-responses`: a `POST` to any path ending in
/// `/responses`, and a client of the Conversations API ([`conversations`]). The provider's base URL includes the version, such as
/// `https://api.openai.com/v1`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenAiResponses;

impl OpenAiResponses {
    /// Whether a request `body` has `instructions`, which this format reads
    /// as its leading system message, as it reads them; reading no more of
    /// the body than that field.
    pub fn instructed(body: &[u8]) -> bool {
        #[derive(serde::Deserialize)]
        struct Instructions {
            #[serde(default)]
            instructions: Value,
        }
        serde_json::from_slice::<Instructions>(body)
            .is_ok_and(|b| crate::schema::says(&b.instructions))
    }
}

/// Whether the model of the call `v` may be asked for its reasoning
/// encrypted; one that names none may.
fn takes_encrypted_reasoning(v: &Map<String, Value>) -> bool {
    let model = v.get("model").and_then(Value::as_str).unwrap_or_default();
    crate::openai::takes_encrypted_reasoning(model)
}

impl Format<ClientIo, Input, Output> for OpenAiResponses {
    fn name(&self) -> &str {
        RESPONSES
    }
    fn matches(&self, io: &ClientIo) -> bool {
        self.accepts(io.request()) || conversations::is_route(io.request())
    }
    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        match conversations::is_route(io.request()) {
            true => conversations::bind(io),
            false => self.bind_client(io),
        }
    }
}

/// Its spec's: a bearer key, over HTTP, beside its base URL.
impl Upstream for OpenAiResponses {
    fn name(&self) -> &str {
        RESPONSES
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for OpenAiResponses {
    fn name(&self) -> &str {
        RESPONSES
    }
    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        self.bind_provider(io)
    }
}

/// Keys a conversation has a place for, or that change no output.
const KNOWN: &[&str] = &[
    "model",
    "input",
    "instructions",
    "stream",
    "stream_options",
    "max_output_tokens",
    "temperature",
    "top_p",
];

/// Keys that change nothing at these values, as SDKs send by default.
const DEFAULTS: &[(&str, f64)] = &[("store", 1.0), ("background", 0.0)];

const USAGE: UsageFields = UsageFields {
    cache_writes: true,
    reasoning: true,
};

impl Schema for OpenAiResponses {
    const NAME: &'static str = RESPONSES;
    const PATH: &'static str = "/responses";
    const CARRIED: &'static [&'static str] =
        &["openai-beta", "openai-organization", "openai-project"];
    /// The structured output requirement is in `text`; whether the request
    /// had `instructions` is said by `request::write_input`, and namespace
    /// descriptions are kept once under `NAMESPACE_DESCRIPTIONS`.
    const OWN: &'static [&'static str] = &[
        "text",
        "reasoning",
        request::INSTRUCTIONS,
        request::NAMESPACE_DESCRIPTIONS,
    ];
    type Decoding = ResponsesDecoder;

    fn cache_field(mark: CacheMark) -> Option<(&'static str, Value)> {
        crate::schema::openai_cache_field(mark, true)
    }

    fn cache_mark(fields: &Map<String, Value>) -> Option<(&'static str, CacheMark)> {
        crate::schema::openai_cache_mark(fields, true)
    }

    /// A client of another format can name no response: none is stored,
    /// and its reasoning comes signed, for its client to send back, where its
    /// model has any (`takes_encrypted_reasoning`). It is sent only the
    /// effort and sampling its model takes (`fit_gpt`).
    fn translated(_: &Input, v: &mut Map<String, Value>) {
        crate::openai::fit_gpt(v, true);
        v.entry("store").or_insert(false.into());
        // WARN: a GPT that refuses the ask for its reasoning encrypted is
        // not asked.
        if takes_encrypted_reasoning(v) {
            let include = v.entry("include").or_insert_with(|| json!([]));
            if let Some(include) = include.as_array_mut() {
                let encrypted = json!(conversations::ENCRYPTED);
                if !include.contains(&encrypted) {
                    include.push(encrypted);
                }
            }
        }
    }

    /// A model with no reasoning (`takes_encrypted_reasoning`) is asked for
    /// it encrypted only if the client's `original` request asked: what a
    /// plugin added to the call, before the model it is sent was chosen, is
    /// not written, as the model refuses the ask.
    fn respell(original: &Value, v: &mut Map<String, Value>) {
        let encrypted = json!(conversations::ENCRYPTED);
        let original = original.get("include");
        let asked = original
            .and_then(Value::as_array)
            .is_some_and(|include| include.contains(&encrypted));
        if asked || takes_encrypted_reasoning(v) {
            return;
        }
        let Some(include) = v.get_mut("include").and_then(Value::as_array_mut) else {
            return;
        };
        // WARN: an ask for encrypted reasoning this GPT refuses is dropped,
        // and with it an `include` it leaves empty.
        include.retain(|i| *i != encrypted);
        if include.is_empty() {
            v.remove("include");
        }
    }

    fn decoder(&self) -> ResponsesDecoder {
        ResponsesDecoder::default()
    }

    fn decode_body(&self, v: &Value, out: &mut Vec<Output>) -> Result<(), Fault> {
        self.decoder().body(v, out)
    }

    fn decode_json(&self, v: &Value) -> Result<Input, Fault> {
        let mut chat = Input::default();
        chat.options.max_output_tokens = v["max_output_tokens"].as_u64();
        chat.options.temperature = v["temperature"].as_f64();
        chat.options.top_p = v["top_p"].as_f64();
        chat.native = OpenAiResponses::native(unsupported_fields(v, KNOWN, DEFAULTS));
        crate::schema::read_openai_options::<Self>(&mut chat);
        // Its leading system message goes back as `instructions` alone.
        if crate::schema::says(&v["instructions"]) {
            let instructions = request::INSTRUCTIONS.into();
            edit_native::<Self, _>(&mut chat.native, |f| f.insert(instructions, true.into()));
        }
        request::read_input(v, &mut chat)?;
        request::read_tools(v, &mut chat);
        edit_native::<Self, _>(&mut chat.native, |_| {});
        request::read_format(v, &mut chat);
        request::read_reasoning(&mut chat);
        crate::schema::lift_marks::<Self>(&mut chat);
        Ok(chat)
    }

    fn encode_json(&self, chat: &Input) -> Result<Map<String, Value>, Fault> {
        // WARN: Responses has no stop sequences; they are dropped.
        let mut v = Map::new();
        request::write_input(chat, &mut v)?;
        request::write_tools(chat, &mut v)?;
        crate::schema::write_openai_options(chat, &mut v);
        crate::schema::set(
            &mut v,
            "max_output_tokens",
            chat.options.max_output_tokens.map(Into::into),
        );
        crate::schema::set(
            &mut v,
            "temperature",
            chat.options.temperature.map(Into::into),
        );
        crate::schema::set(&mut v, "top_p", chat.options.top_p.map(Into::into));
        request::write_format(chat, &mut v);
        request::write_reasoning(chat, &mut v)?;
        Ok(v)
    }

    fn decode_part(p: &Value) -> Result<Option<Content>, Fault> {
        request::decode_part(p)
    }

    fn encode_part(c: &Content) -> Result<Value, Fault> {
        request::encode_part(c)
    }

    fn is_response(v: &Value) -> bool {
        v["object"] == "response"
    }

    fn encode_whole(&self, whole: &Assembled) -> Result<Value, Fault> {
        encode::whole(whole)
    }

    fn stream_encoder(&self, _asked: Asked) -> Box<dyn Encoder<Output>> {
        Box::new(encode::Events::default())
    }

    fn response_encoder(
        &self,
        head: &mut respan_gateway_http::http::response::Parts,
        request: &respan_gateway_http::http::Request<respan_gateway_http::bytes::Bytes>,
    ) -> Box<dyn Encoder<Output>> {
        let encoder = crate::schema::response_encoder(*self, head, request);
        encode::Namespaced::wrap(encoder, request.body())
    }

    fn error_body(fault: &Fault) -> Value {
        let code = fault.code();
        let error = json!({ "message": fault.message(), "type": error_type(fault), "param": null, "code": code });
        json!({ "error": merge_details(error, fault) })
    }
}

/// A response's usage, as the kind counts it, from its usage object `u`.
pub(crate) fn usage_of(u: &Value) -> Result<Usage, Fault> {
    let n = |ptr| Ok::<_, Fault>(count(u.pointer(ptr))?.unwrap_or(0));
    let mut usage = Usage::new(n("/input_tokens")?, n("/output_tokens")?);
    usage.cached_input_tokens = n("/input_tokens_details/cached_tokens")?;
    usage.cache_write_input_tokens = n("/input_tokens_details/cache_write_tokens")?;
    let long = n("/input_tokens_details/cache_write_tokens_details/ttl_12h_tokens")?;
    usage.cache_write_long_input_tokens = long.min(usage.cache_write_input_tokens);
    usage.reasoning_tokens = n("/output_tokens_details/reasoning_tokens")?;
    Ok(usage)
}

/// What a usage object `u` says that has no unit.
pub(crate) fn extra_usage(u: &Value) -> Map<String, Value> {
    let known = ["input_tokens", "output_tokens", "total_tokens"];
    let details: [(&str, &[&str]); 2] = [
        (
            "input_tokens_details",
            &[
                "cached_tokens",
                "cache_write_tokens",
                "cache_write_tokens_details",
            ],
        ),
        ("output_tokens_details", &["reasoning_tokens"]),
    ];
    usage_extra(u, &known, &details)
}

/// Usage as this format reports it.
fn usage_body(u: &Usage, more: &Map<String, Value>) -> Value {
    // Both are required, 0 included: a client that validates replies refuses
    // a usage without either.
    let long = u
        .cache_write_long_input_tokens
        .min(u.cache_write_input_tokens);
    let mut input = json!({
        "cached_tokens": u.cached_input_tokens,
        "cache_write_tokens": u.cache_write_input_tokens,
    });
    // A usage read in this format says its own lifetimes, in `more`.
    if long > 0 {
        input["cache_write_tokens_details"] = json!({
            "ttl_30m_tokens": u.cache_write_input_tokens - long,
            "ttl_12h_tokens": long,
        });
    }
    let mut body = json!({
        "input_tokens": u.input_tokens,
        "input_tokens_details": input,
        "output_tokens": u.output_tokens,
        "output_tokens_details": { "reasoning_tokens": u.reasoning_tokens },
        "total_tokens": u.input_tokens.saturating_add(u.output_tokens),
    });
    merge_fields(&mut body, more);
    body
}

/// The fields of a response object that are the response's own, not the
/// kind's: all but its id, model, status, output and usage, and what the
/// terminal event sets.
pub(crate) fn response_fields(r: &Value) -> Map<String, Value> {
    let known = [
        "id",
        "model",
        "object",
        "status",
        "completed_at",
        "output",
        "usage",
        "incomplete_details",
        "error",
    ];
    unsupported_fields(r, &known, &[])
}

/// The status a response with this `finish` has, and its reason if it is
/// incomplete.
pub(crate) fn status_of(finish: &Finish) -> Result<(&'static str, Option<String>), Fault> {
    Ok(match finish {
        Finish::Stop | Finish::ToolUse => ("completed", None),
        Finish::Length => ("incomplete", Some("max_output_tokens".into())),
        Finish::Filtered => ("incomplete", Some("content_filter".into())),
        Finish::Native {
            native, fallback, ..
        } => match (OpenAiResponses::value(native), fallback) {
            (Some(reason), _) => (
                "incomplete",
                reason
                    .as_str()
                    .filter(|r| *r != "incomplete")
                    .map(Into::into),
            ),
            (None, Some(fallback)) => status_of(fallback)?,
            // WARN: a native reason without a fallback is written as a stop.
            (None, None) => ("completed", None),
        },
        _ => return Err(unwritable_content()),
    })
}

/// The response object: what a response says of its request when the
/// provider did not, then the provider's own fields, then the kind's.
pub(crate) fn response_body(
    start: Option<&Start>,
    created: u64,
    status: &str,
    reason: Option<&str>,
    output: Vec<Value>,
    usage: Option<(&Usage, &Map<String, Value>)>,
    changed: &Map<String, Value>,
) -> Map<String, Value> {
    let (id, model) = start
        .map(|s| (s.id.as_str(), s.model.as_str()))
        .unwrap_or_default();
    let defaults = [
        ("created_at", json!(created)),
        ("instructions", Value::Null),
        ("max_output_tokens", Value::Null),
        ("metadata", json!({})),
        ("parallel_tool_calls", json!(true)),
        ("previous_response_id", Value::Null),
        ("temperature", Value::Null),
        ("tool_choice", json!("auto")),
        ("tools", json!([])),
        ("top_p", Value::Null),
    ];
    let mut body = Map::new();
    body.extend(defaults.map(|(k, v)| (k.to_owned(), v)));
    let mut fields = Value::Object(own_fields::<OpenAiResponses>(start));
    merge_fields(&mut fields, changed);
    if let Value::Object(fields) = fields {
        body.extend(fields);
    }
    body.insert("id".into(), id.into());
    body.insert("object".into(), "response".into());
    body.insert("model".into(), model.into());
    body.insert("status".into(), status.into());
    body.insert("completed_at".into(), Value::Null);
    body.insert("error".into(), Value::Null);
    let details = reason.map(|r| json!({ "reason": r }));
    body.insert("incomplete_details".into(), details.unwrap_or(Value::Null));
    body.insert("output".into(), output.into());
    let usage = usage.map(|(u, more)| usage_body(u, more));
    body.insert("usage".into(), usage.unwrap_or(Value::Null));
    body
}
