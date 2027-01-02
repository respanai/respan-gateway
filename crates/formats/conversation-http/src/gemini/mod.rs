//! Google Gemini: `POST /v1beta/models/{model}:generateContent` and
//! `:streamGenerateContent?alt=sse`, JSON or SSE, of the conversation kind,
//! as a [`Schema`] ([`GeminiGenerate`]).
//!
//! The model is in the path, not the body: a client's request names it there
//! (`models/` is left off), and a call to a provider writes it there from the
//! input's model. A stream is asked for by the method (`streamGenerateContent`),
//! not by a field of the body: with `alt=sse` it is SSE, without it Gemini's
//! other framing, one JSON array whose elements are the same responses. The
//! provider is always asked for SSE.
//!
//! # Requests
//!
//! A field is read in JSON's spelling (`systemInstruction`) and in the API's
//! own (`system_instruction`), as Gemini does. One the kind has no form for
//! goes back in the spelling it came in.
//!
//! `contents` are messages (`user`; `model` is the assistant), their parts
//! the kind's: `text`, a `thought` part as reasoning, `inlineData` and
//! `fileData` as an image, audio or document by their MIME type,
//! `functionCall` as a tool call and `functionResponse` as its result. Gemini
//! names a call by tool and position unless it sends an `id`: a call without
//! one is given an id of this format's making (`gemini_call_..`), which its
//! answer finds by name, and which is never sent back to Gemini. A
//! `functionResponse`'s `response` object is the result's text, as JSON;
//! writing it, an object stays as it is, other text goes under `output`
//! (`error` for a failed call), and images and documents are its `parts`.
//! `systemInstruction` is a leading system message; `tools` are the function
//! declarations, their `parameters` (or `parametersJsonSchema`) JSON Schema;
//! `toolConfig` gives the tool choice;
//! `generationConfig` the output limit, `temperature`, `topP`, `topK`, `seed`,
//! stop sequences, structured output (`responseMimeType` with a schema) and
//! `thinkingConfig`: `thinkingLevel` is an effort, `thinkingBudget` a token
//! budget (`0` is off), `includeThoughts` the summary. A `thinkingBudget`
//! beside a `thinkingLevel`, or a dynamic one (`-1`), stays native.
//!
//! What the kind has no form for is this format's `native`, where it
//! appeared, and dropped by another format: `safetySettings`,
//! `cachedContent`, other `thinkingConfig` fields, other `generationConfig`
//! fields, tools Google runs but an empty `googleSearch`, a `toolConfig`
//! the kind has no choice for and video parts. A part's `thoughtSignature`
//! is the kind's `Content::Signature` after it.
//! An end user's id and one tool call at a time are dropped when written,
//! and a later system message is a user's; a request for several
//! candidates is refused.
//!
//! A Gemini 3 or later model refuses a function call in the current turn
//! that has no `thoughtSignature`, as a call made in another format has
//! none: written for one, the first call of each run of calls in a `model`
//! content of the current turn, without a signature of its own, takes
//! Google's placeholder ([`SIGNATURE_PLACEHOLDER`]). Gemini signs only the
//! first of parallel calls, but again a call after text. Earlier turns go
//! as they are, as the placeholder costs quality. A model before Gemini 3
//! takes none.
//!
//! # Responses as events
//!
//! A stream and a whole body decode into the same events, by these rules:
//!
//! - [`Output::Start`] comes from the first response's `responseId` and
//!   `modelVersion`; its `native` holds its other fields (`promptFeedback`).
//! - The first candidate's parts are blocks, numbered as they open:
//!   consecutive `text` parts are one [`Block::Text`] (a `thought` part a
//!   [`Block::Reasoning`]), a `functionCall` is a [`Block::ToolCall`] whose
//!   arguments are one delta. A part with fields beyond its content, such as
//!   a `thoughtSignature`, is a block of its own, and the fields come before
//!   it as its [`Output::BlockFields`].
//! - `finishReason` is the [`Output::Finish`]: `STOP` is a stop, or a
//!   tool use when the response made calls, `MAX_TOKENS` the token limit, and
//!   `SAFETY`, `RECITATION`, `BLOCKLIST` and the like are filtered; any other
//!   is native to this format. A prompt Gemini blocks (`promptFeedback`
//!   with no candidate) is filtered.
//! - `usageMetadata` gives [`Output::Usage`]: `promptTokenCount` and
//!   billable `toolUsePromptTokenCount` are the input, `candidatesTokenCount` and
//!   `thoughtsTokenCount` the output,
//!   `cachedContentTokenCount` the cached input.
//! - What else a response says is an [`Output::Native`] of this format, which
//!   another format drops: `candidate_fields`, `response_fields`,
//!   `usage_fields`, a part of another kind (`executableCode`, a response
//!   image), and a second candidate.
//!
//! A stream ends with its last response, which has the `finishReason`; one
//! that ends without it was cut. Encoders do the reverse: a stream is a
//! response per delta, a tool call whole once it ends, and the last with
//! the finish and usage; a body is written from the events collected.

mod decode;
mod encode;
mod names;
mod request;
#[cfg(test)]
mod tests;

use crate::schema::{
    Asked, Names, Own, Schema, UsageFields, check_usage, count, is_gateway_step, merge_details,
    merge_fields, set, unwritable_content, usage_extra,
};
use respan_gateway_conversation::{Assembled, AssembledItem, Block, Finish, Input, Output, Usage};
use respan_gateway_core::Provider;
use respan_gateway_core::{Connection, Fault, Format};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::{self, StatusCode, request::Parts as RequestHead};
use respan_gateway_http::{ClientIo, Encoder, ProviderIo};
use respan_gateway_http::{Connect, KeyIn, Upstream};
use serde_json::{Map, Value, json};
use std::marker::PhantomData;

use decode::GeminiDecoder;
use encode::{EventStream, JsonArray, ResponseFields, part_of};
use names::{field, field_at};
use request::{
    effort_thinking, fit_call, read_config, read_messages, read_tools, sign_calls, split_system,
    write_config, write_messages, write_tools,
};
pub use request::{media_part, needs_signatures};

/// This format's name.
pub(crate) const GEMINI: &str = "gemini-generate";

/// What a Gemini 3 model accepts as the signature of a function call made
/// elsewhere, as Google documents it.
pub const SIGNATURE_PLACEHOLDER: &str = "skip_thought_signature_validator";

/// The field of a part that holds its signature.
const SIGNATURE: &str = "thoughtSignature";

/// What starts the id of a tool call Gemini named none for.
const SYNTHETIC: &str = "gemini_call_";

const ROLES: Names<respan_gateway_conversation::Role> = Names(
    &[
        ("user", respan_gateway_conversation::Role::User),
        ("model", respan_gateway_conversation::Role::Assistant),
    ],
    PhantomData,
);

/// The reasons the kind has; `STOP` is also a tool use, which a response
/// that made calls says so.
const FINISH: Names<Finish, GeminiGenerate> = Names(
    &[
        ("STOP", Finish::Stop),
        ("MAX_TOKENS", Finish::Length),
        ("STOP", Finish::ToolUse),
        ("SAFETY", Finish::Filtered),
    ],
    PhantomData,
);

/// The finish reason of a prompt Gemini blocked, which has no candidate.
const BLOCKED: &str = "PROMPT_BLOCKED";

/// A reason as a [`Finish`]: Gemini's others stay its own for a client of
/// this format, and another writes the kind's nearest.
fn finish_of(reason: &str) -> Finish {
    match reason {
        "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION"
        | "IMAGE_OTHER"
        | "NO_IMAGE"
        | "ESCALATION"
        | "PUP_LIMITED_DISABLED"
        | "LANGUAGE" => Finish::native(GeminiGenerate::native(reason), Some(Finish::Filtered)),
        "CONTINUATION" => Finish::native(GeminiGenerate::native(reason), Some(Finish::Length)),
        "STOP" | "MAX_TOKENS" | "SAFETY" => FINISH.finish(reason),
        // OTHER, FINISH_REASON_UNSPECIFIED, MALFORMED_FUNCTION_CALL,
        // UNEXPECTED_TOOL_CALL, TOO_MANY_TOOL_CALLS, MALFORMED_RESPONSE,
        // MISSING_THOUGHT_SIGNATURE, and any Google adds.
        _ => Finish::native(GeminiGenerate::native(reason), Some(Finish::Stop)),
    }
}

/// The model, unescaped, and the method a Gemini path names:
/// `.../models/{model}:{method}`, `generateContent` or
/// `streamGenerateContent`.
pub fn call_of(uri: &http::Uri) -> Option<(String, &str)> {
    let known = |(_, method): &(String, &str)| {
        matches!(*method, "generateContent" | "streamGenerateContent")
    };
    method_of(uri).filter(known)
}

/// The model, unescaped, and the method, whichever it is, a Gemini path
/// names: `.../models/{model}:{method}`.
pub fn method_of(uri: &http::Uri) -> Option<(String, &str)> {
    let (rest, last) = uri.path().rsplit_once('/')?;
    let (model, method) = last.rsplit_once(':')?;
    let named = rest.rsplit('/').next() == Some("models") && !model.is_empty();
    let unescaped = || percent_encoding::percent_decode_str(model).decode_utf8_lossy();
    named.then(|| (unescaped().into_owned(), method))
}

/// Whether a streaming call at `uri` asks for server-sent events (`alt=sse`).
pub fn sse(uri: &http::Uri) -> bool {
    uri.query()
        .is_some_and(|q| q.split('&').any(|p| p == "alt=sse"))
}

/// Google Gemini's `generateContent`, named `gemini-generate`: a `POST` to a
/// path `.../models/{model}:generateContent` or `:streamGenerateContent`.
/// The provider's base URL includes the version, such as
/// `https://generativelanguage.googleapis.com/v1beta`, and its transport the
/// key (`x-goog-api-key`).
#[derive(Debug, Clone, Copy, Default)]
pub struct GeminiGenerate;

impl GeminiGenerate {
    /// This format's name, `gemini-generate`.
    pub fn name(&self) -> &'static str {
        GEMINI
    }
}

impl Format<ClientIo, Input, Output> for GeminiGenerate {
    fn name(&self) -> &str {
        GEMINI
    }
    fn matches(&self, io: &ClientIo) -> bool {
        self.accepts(io.request())
    }
    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        self.bind_client(io)
    }
}

/// Its spec's: the key in `x-goog-api-key`, over HTTP.
impl Upstream for GeminiGenerate {
    fn name(&self) -> &str {
        GEMINI
    }

    fn key(&self) -> KeyIn {
        KeyIn::Header("x-goog-api-key")
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for GeminiGenerate {
    fn name(&self) -> &str {
        GEMINI
    }
    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        self.bind_provider(io)
    }
}

/// Keys the kind has a place for, or that change no output.
const KNOWN: &[&str] = &[
    "contents",
    "systemInstruction",
    "system_instruction",
    "tools",
    "toolConfig",
    "tool_config",
    "generationConfig",
    "generation_config",
    "model",
];

/// Whether a model name is one a path can hold as it is.
fn is_segment(model: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    !model.is_empty() && model != "." && model != ".." && model.chars().all(plain)
}

impl GeminiGenerate {
    /// A call's request: its body, and the model its path names.
    fn decode_call(&self, head: &RequestHead, raw: Bytes) -> Result<Input, Fault> {
        let mut chat = self.decode_request(raw)?;
        chat.model = call_of(&head.uri).map(|(model, _)| model);
        Ok(chat)
    }
}

/// Gemini counts no cache writes.
const USAGE: UsageFields = UsageFields {
    cache_writes: false,
    reasoning: true,
};

impl Schema for GeminiGenerate {
    const NAME: &'static str = GEMINI;
    const PATH: &'static str = "/models/{model}:generateContent";
    const STREAM_FLAG: bool = false;
    const OWN: &'static [&'static str] = &["generationConfig", "tools", "toolConfig"];
    type Decoding = GeminiDecoder;

    fn decoder(&self) -> GeminiDecoder {
        GeminiDecoder::default()
    }

    fn decode_body(&self, v: &Value, out: &mut Vec<Output>) -> Result<(), Fault> {
        self.decoder().body(v, out)
    }

    fn accepts<B>(&self, request: &http::Request<B>) -> bool {
        request.method() == http::Method::POST && call_of(request.uri()).is_some()
    }

    fn read_request(
        &self,
        head: &http::request::Parts,
    ) -> Box<dyn respan_gateway_http::Decoder<Input>> {
        let (schema, head) = (*self, head.clone());
        Box::new(move |raw: Bytes, out: &mut Vec<Input>| {
            out.push(schema.decode_call(&head, raw)?);
            Ok(())
        })
    }

    /// The model is in the path, not in the body.
    fn encode_request(&self, chat: &Input) -> Result<Map<String, Value>, Fault> {
        let chat = &*crate::schema::own_shapes::<Self>(chat);
        let mut native = GeminiGenerate::fields(&chat.native).clone();
        native.retain(|key, _| !Self::OWN.contains(&key.as_str()));
        let mut v = self.encode_json(chat)?;
        v.extend(native);
        if needs_signatures(chat.model.as_deref()) {
            sign_calls(&mut v);
        }
        Ok(v)
    }

    fn target(&self, input: &Input, stream: bool) -> Result<Option<String>, Fault> {
        let model = input.model.as_deref().unwrap_or_default();
        let model = model.strip_prefix("models/").unwrap_or(model);
        if !is_segment(model) {
            return Err(Fault::bad_request(
                "a Gemini call needs a model, such as gemini-2.5-flash",
            ));
        }
        Ok(Some(match stream {
            true => format!("/models/{model}:streamGenerateContent?alt=sse"),
            false => format!("/models/{model}:generateContent"),
        }))
    }

    /// The streaming method is named in the path.
    fn streams(uri: &http::Uri) -> bool {
        call_of(uri).is_some_and(|(_, method)| method == "streamGenerateContent")
    }

    /// A stream without `alt=sse` is Gemini's other framing: a JSON array,
    /// its elements the responses the SSE events carry.
    fn response_encoder(
        &self,
        head: &mut http::response::Parts,
        request: &http::Request<Bytes>,
    ) -> Box<dyn Encoder<Output>> {
        let encoder = crate::schema::response_encoder(*self, head, request);
        let array = Self::streams(request.uri()) && !sse(request.uri()) && head.status.is_success();
        if !array {
            return encoder;
        }
        head.headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        Box::new(JsonArray::new(encoder))
    }

    fn decode_part(_: &Value) -> Result<Option<respan_gateway_conversation::Content>, Fault> {
        Ok(None)
    }

    fn encode_part(_: &respan_gateway_conversation::Content) -> Result<Value, Fault> {
        Err(unwritable_content())
    }

    fn stream_encoder(&self, _asked: Asked) -> Box<dyn Encoder<Output>> {
        Box::new(EventStream::default())
    }

    fn decode_json(&self, v: &Value) -> Result<Input, Fault> {
        let mut chat = Input::default();
        let mut rest = crate::schema::unsupported_fields(v, KNOWN, &[]);
        names::respell(&mut rest, &["serviceTier"]);
        chat.native = GeminiGenerate::native(rest);
        read_messages(v, &mut chat)?;
        read_tools(v, &mut chat);
        read_config(v, &mut chat);
        // Gemini's tiers, by OpenAI's names, as the kind says them.
        let tier = |t: &Value| match t.as_str()? {
            "standard" => Some("default".to_owned()),
            tier @ ("flex" | "priority") => Some(tier.to_owned()),
            _ => None,
        };
        chat.options.service_tier =
            crate::schema::take_native::<Self, _>(&mut chat.native, "serviceTier", tier);
        Ok(chat)
    }

    fn encode_json(&self, chat: &Input) -> Result<Map<String, Value>, Fault> {
        let (system, rest) = split_system(chat)?;
        let contents = write_messages(rest)?;
        if contents.is_empty() {
            return Err(Fault::bad_request(
                "Gemini needs at least one user or model message",
            ));
        }
        let mut v = Map::new();
        set(&mut v, "systemInstruction", system);
        v.insert("contents".into(), contents.into());
        write_tools(chat, &mut v)?;
        write_config(chat, &mut v)?;
        // WARN: a tier Gemini has no name for, such as `auto` or `scale`, is dropped.
        let tier = match chat.options.service_tier.as_deref() {
            Some("default") => Some("standard"),
            Some(tier @ ("flex" | "priority")) => Some(tier),
            _ => None,
        };
        set(&mut v, "serviceTier", tier.map(Into::into));
        Ok(v)
    }

    fn is_response(v: &Value) -> bool {
        ["candidates", "promptFeedback", "usageMetadata"]
            .iter()
            .any(|k| v.get(*k).is_some())
    }

    fn encode_whole(&self, whole: &Assembled) -> Result<Value, Fault> {
        check_usage(&whole.usage, USAGE)?;
        let mut body = ResponseFields::default();
        let mut parts: Vec<Value> = Vec::new();
        let mut fields: Vec<(u32, Map<String, Value>)> = Vec::new();
        for item in whole.items() {
            match item {
                // WARN: a call the gateway ran and its result are dropped.
                AssembledItem::Block(part) if is_gateway_step(&part.kind) => {}
                AssembledItem::Block(part) => {
                    let signature = whole.signature(part.block);
                    let mut written = match &part.kind {
                        Block::Text | Block::Reasoning if part.text.is_empty() => {
                            if signature.is_none() && !fields.iter().any(|(b, _)| *b == part.block)
                            {
                                continue;
                            }
                            part_of(&part.kind, "")?
                        }
                        kind => part_of(kind, &part.text)?,
                    };
                    if let Some(i) = fields.iter().position(|(b, _)| *b == part.block) {
                        merge_fields(&mut written, &fields.remove(i).1);
                    }
                    if let Some(s) = signature {
                        written[SIGNATURE] = s.into();
                    }
                    parts.push(written);
                }
                // WARN: Gemini has no part for reasoning withheld; it is dropped here, silently.
                AssembledItem::Signature { .. } => {}
                AssembledItem::BlockFields { block, native } if Self::value(native).is_some() => {
                    fields.push((*block, Self::fields(native).clone()));
                }
                AssembledItem::Native(n) if Self::value(n).is_some() => {
                    let raw = Self::value(n).unwrap_or_default();
                    match raw["type"].as_str() {
                        Some("part") => parts.push(raw["part"].clone()),
                        _ if body.add(raw) => {}
                        _ => return Err(unwritable_content()),
                    }
                }
                // Another format's: only a client of that format could read it.
                _ => {}
            }
        }
        let finish = whole.finish.as_ref().unwrap_or(&Finish::Stop);
        body.finish(whole.start.as_ref(), parts, finish, &whole.usage)
    }

    /// A client of another format names its reasoning by an effort: Gemini
    /// thinks as its model does for it (`effort_thinking`), and is sent only
    /// what it takes (`fit_call`).
    fn translated(input: &Input, v: &mut Map<String, Value>) {
        let model = input.model.as_deref().unwrap_or_default();
        effort_thinking(model, v);
        fit_call(model, v);
    }

    /// Preserve native Gemini fields that encoding normalizes: the exact
    /// spelling of `thinkingLevel` when it matches case-insensitively,
    /// `responseMimeType: "text/plain"`, `responseSchema`, and tool
    /// `functionDeclarations[].parameters` when untouched by translation.
    fn respell(original: &Value, v: &mut Map<String, Value>) {
        let config_of = |path: &[&str]| field_at(field(original, "generationConfig")?, path);
        if let Some(original_level) =
            config_of(&["thinkingConfig", "thinkingLevel"]).and_then(Value::as_str)
            && let Some(thinking) = v
                .get_mut("generationConfig")
                .and_then(|c| c.get_mut("thinkingConfig"))
                .and_then(Value::as_object_mut)
            && thinking
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .is_some_and(|level| level.eq_ignore_ascii_case(original_level))
        {
            thinking.insert("thinkingLevel".into(), original_level.into());
        }
        if config_of(&["responseMimeType"]) == Some(&json!("text/plain")) {
            let config = v.entry("generationConfig").or_insert_with(|| json!({}));
            if let Some(config) = config.as_object_mut() {
                config
                    .entry("responseMimeType")
                    .or_insert_with(|| "text/plain".into());
            }
        }
        if let Some(orig_schema) = config_of(&["responseSchema"])
            && let Some(config) = v.get_mut("generationConfig").and_then(Value::as_object_mut)
            && config.get("responseJsonSchema") == Some(&request::json_schema(orig_schema))
        {
            config.shift_remove("responseJsonSchema");
            config.insert("responseSchema".into(), orig_schema.clone());
        }
        if let (Some(orig_tools), Some(tools)) = (
            original.get("tools").and_then(Value::as_array),
            v.get_mut("tools").and_then(Value::as_array_mut),
        ) {
            let orig_params = |name: &str| {
                orig_tools
                    .iter()
                    .filter_map(|t| field(t, "functionDeclarations").and_then(Value::as_array))
                    .flatten()
                    .find(|d| d.get("name").and_then(Value::as_str) == Some(name))
                    .and_then(|d| d.get("parameters"))
            };
            for decl in tools
                .iter_mut()
                .filter_map(|t| {
                    t.get_mut("functionDeclarations")
                        .and_then(Value::as_array_mut)
                })
                .flatten()
            {
                let Some(decl) = decl.as_object_mut() else {
                    continue;
                };
                let Some(name) = decl.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let Some(orig) = orig_params(name) else {
                    continue;
                };
                if decl.get("parametersJsonSchema") == Some(&request::json_schema(orig)) {
                    decl.shift_remove("parametersJsonSchema");
                    decl.insert("parameters".into(), orig.clone());
                }
            }
        }
    }

    fn error_body(fault: &Fault) -> Value {
        let status = respan_gateway_http_faults::status(fault);
        let error = json!({
            "code": status.as_u16(),
            "message": fault.message(),
            "status": google_status(status),
        });
        let mut error = merge_details(error, fault);
        // A provider of another format sends a code of its own, as a string.
        error["code"] = status.as_u16().into();
        if !error["status"].as_str().is_some_and(is_status_name) {
            error["status"] = google_status(status).into();
        }
        json!({ "error": error })
    }
}

/// Whether `name` is a `google.rpc.Code` name, such as `NOT_FOUND`.
pub fn is_status_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
}

/// The HTTP status Google answers a `google.rpc.Code` name with; 500 for
/// one it does not know.
pub fn status_code(name: &str) -> u16 {
    match name {
        "INVALID_ARGUMENT" | "FAILED_PRECONDITION" | "OUT_OF_RANGE" => 400,
        "UNAUTHENTICATED" => 401,
        "PERMISSION_DENIED" => 403,
        "NOT_FOUND" => 404,
        "ABORTED" | "ALREADY_EXISTS" => 409,
        "RESOURCE_EXHAUSTED" => 429,
        "CANCELLED" => 499,
        "UNIMPLEMENTED" => 501,
        "UNAVAILABLE" => 503,
        "DEADLINE_EXCEEDED" => 504,
        _ => 500,
    }
}

/// The `google.rpc.Code` name Google gives an HTTP `status`.
fn google_status(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        409 => "ABORTED",
        429 => "RESOURCE_EXHAUSTED",
        499 => "CANCELLED",
        501 => "UNIMPLEMENTED",
        502 | 503 => "UNAVAILABLE",
        504 => "DEADLINE_EXCEEDED",
        s if s >= 500 => "INTERNAL",
        _ => "FAILED_PRECONDITION",
    }
}

/// Usage as `usageMetadata` has it, if there is any: the output without the
/// thoughts as `candidatesTokenCount`, and their sum as the total.
pub fn usage_body(u: &Usage, native: &Map<String, Value>) -> Option<Value> {
    usage_body_grounded(u, native, false)
}

/// Usage written with grounding known to be free of input-token charges.
pub fn usage_body_grounded(
    u: &Usage,
    native: &Map<String, Value>,
    search_grounded: bool,
) -> Option<Value> {
    if u.is_empty() && native.is_empty() {
        return None;
    }
    let tool_use = native
        .get("toolUsePromptTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut body = json!({
        "promptTokenCount": u
            .input_tokens
            .saturating_sub(if search_grounded { 0 } else { tool_use }),
        "totalTokenCount": u
            .input_tokens
            .saturating_add(u.output_tokens)
            .saturating_add(if search_grounded { tool_use } else { 0 }),
    });
    let candidates = u.output_tokens.saturating_sub(u.reasoning_tokens);
    if candidates > 0 {
        body["candidatesTokenCount"] = candidates.into();
    }
    if u.cached_input_tokens > 0 {
        body["cachedContentTokenCount"] = u.cached_input_tokens.into();
    }
    if u.reasoning_tokens > 0 {
        body["thoughtsTokenCount"] = u.reasoning_tokens.into();
    }
    merge_fields(&mut body, native);
    Some(body)
}

/// Usage totals of a `usageMetadata`; the thoughts are part of the output.
pub fn usage_of(u: &Value) -> Result<Usage, Fault> {
    usage_of_grounded(u, false)
}

/// Usage as `usageMetadata`, excluding free search-grounding context.
pub fn usage_of_grounded(u: &Value, search_grounded: bool) -> Result<Usage, Fault> {
    let n = |key: &str| count(u.get(key));
    let thoughts = n("thoughtsTokenCount")?.unwrap_or(0);
    let tool_use = n("toolUsePromptTokenCount")?.unwrap_or(0);
    Ok(Usage {
        input_tokens: n("promptTokenCount")?
            .unwrap_or(0)
            .saturating_add(if search_grounded { 0 } else { tool_use }),
        output_tokens: n("candidatesTokenCount")?
            .unwrap_or(0)
            .saturating_add(thoughts),
        cached_input_tokens: n("cachedContentTokenCount")?.unwrap_or(0),
        reasoning_tokens: thoughts,
        ..Usage::default()
    })
}

/// Whether Gemini's grounding metadata describes Google Search or Maps.
pub fn search_grounded(v: &Value) -> bool {
    let metadata = &v["groundingMetadata"];
    metadata["webSearchQueries"]
        .as_array()
        .is_some_and(|queries| !queries.is_empty())
        || metadata["groundingChunks"]
            .as_array()
            .is_some_and(|chunks| chunks.iter().any(|chunk| chunk["maps"].is_object()))
}

/// What a usage object says that has no unit.
fn extra_usage(u: &Value) -> Map<String, Value> {
    let known = [
        "promptTokenCount",
        "candidatesTokenCount",
        "thoughtsTokenCount",
        "cachedContentTokenCount",
        "totalTokenCount",
    ];
    usage_extra(u, &known, &[])
}
