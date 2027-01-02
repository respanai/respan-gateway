#![warn(missing_docs)]
//! The conversation kind: chats with a language model. Formats translate
//! through these types, and plugins read any conversation through them:
//! `cx.filter(|c: &mut Input| ..)` for the input and
//! `cx.filter(|r: &mut Output| ..)` for the output, one [`Output`] per event of
//! the reply: an `Output` is one event, not a whole reply.
//!
//! A reply is a sequence of events that follows the lifecycle of a
//! stream: [`Output::Start`], then for each content block a
//! [`Output::BlockStart`], its [`Output::Delta`]s (each a [`Delta`] of its
//! block's own kind) and an [`Output::BlockEnd`],
//! with [`Output::Usage`], [`Output::Finish`] and [`Output::Native`] among them.
//! A response that was not streamed decodes into the same sequence, and an
//! encoder collects the events into one body or writes them as a stream, so a
//! plugin handles one shape. [`Assembled`] folds the events into the whole
//! reply for plugins that need it.
//!
//! Tools are the kind's too: the tools a request offers ([`Tool`],
//! [`ToolChoice`]), the calls an assistant made and their results
//! ([`Content::ToolCall`], [`Content::ToolResult`]), and the calls a
//! response makes ([`Block::ToolCall`]), whose arguments stream as JSON text.
//! A call the gateway ran itself is shown with its result after it
//! ([`Block::GatewayCall`], [`Block::ToolResult`]), for a client to keep in
//! its history, not to run.
//!
//! What the kind has no form for stays as the format that decoded it has it
//! ([`Native`], as in [`Content::Native`] and [`Output::Native`]): only that
//! format reads it, and another drops it: what has meaning across formats
//! belongs here.
//!
//! Values are plain data: they say what they hold and compare by it, a
//! native by which value it is. They keep nothing of the bytes they were
//! decoded from.
//!
//! Direction is gateway-wide: [`Input`] travels from client to provider;
//! [`Output`] travels from provider to client, on either transport edge.
//!
//! The crate is the kind's types alone, with no I/O; its formats over HTTP
//! are `respan-gateway-conversation-http`'s.

use respan_gateway_core::Fault;

use serde_json::Value;
use std::collections::HashMap;

use respan_gateway_core::Native;

mod media;
mod usage;
/// How a native is kept: as nothing, and read back as none.
// WARN: natives are not kept: one kept before reads back as none.
#[cfg(feature = "serde")]
mod dropped {
    use respan_gateway_core::Native;
    use serde::{Deserialize, Deserializer, Serializer, de::IgnoredAny};

    pub(crate) fn serialize<S: Serializer>(_: &Native, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_unit()
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Native, D::Error> {
        IgnoredAny::deserialize(d).map(|_| Native::default())
    }
}
pub use media::{Detail, Media, MediaSource};
pub use usage::{Totals, Usage};

/// Provider-neutral generation settings, independent of response framing.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct GenerationOptions {
    /// The processing tier asked for, as OpenAI names it.
    // WARN: Gemini says `default`, `flex` and `priority` alone; Anthropic and
    // Converse have tiers under fields of their own (Anthropic's names differ
    // too), and drop it.
    pub service_tier: Option<String>,
    /// The key used by OpenAI formats to group requests for prompt caching.
    pub prompt_cache_key: Option<String>,
    /// The maximum cache lifetime requested in OpenAI formats.
    pub prompt_cache_retention: Option<String>,
    /// The prompt cache policy object used by OpenAI formats.
    pub prompt_cache_options: Option<serde_json::Map<String, Value>>,
    /// The end-user safety identifier used by OpenAI formats.
    pub safety_identifier: Option<String>,
    /// Maximum generated tokens.
    pub max_output_tokens: Option<u64>,
    /// Sampling temperature.
    pub temperature: Option<f64>,
    /// Nucleus sampling cutoff.
    pub top_p: Option<f64>,
    /// Sampling from only the `top_k` likeliest tokens.
    // WARN: Chat Completions and Responses have none, and Converse has one
    // only for a Claude.
    pub top_k: Option<u64>,
    /// A seed, for samples that repeat.
    // WARN: Anthropic, Responses and Converse have none, and Gemini takes
    // only one of 32 bits.
    pub seed: Option<i64>,
    /// A penalty on each token already in the answer.
    // WARN: Anthropic, Responses and Converse have none, and Gemini's
    // models refuse one.
    pub presence_penalty: Option<f64>,
    /// A penalty on each token by how often it is already in the answer.
    // WARN: Anthropic, Responses and Converse have none, and Gemini's
    // models refuse one.
    pub frequency_penalty: Option<f64>,
    /// How hard the model thinks before it answers.
    pub reasoning: Option<Reasoning>,
    /// Stop sequences.
    // WARN: Responses has none.
    pub stop: Vec<String>,
    /// Tool selection policy.
    pub tool_choice: Option<ToolChoice>,
    /// Whether parallel tool calls are allowed.
    // WARN: Gemini and Converse cannot turn them off.
    pub parallel_tool_calls: Option<bool>,
    /// Required shape of the generated answer.
    pub response_format: Option<ResponseFormat>,
}

/// How much the model thinks before it answers, and whether it says so.
///
/// A vendor states this as a named effort or as a token budget; the two do
/// not convert exactly (the same effort buys different thinking from
/// different models), so a format that has only one writes the nearest of
/// it, by the budgets the gateway gives a Claude's efforts. Only [`Effort::Off`] is
/// the same in both. A plugin that wants another policy sets the one the
/// provider takes, in a filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Reasoning {
    /// A named effort.
    // WARN: Converse has none.
    pub effort: Option<Effort>,
    /// A limit on the thinking, in tokens.
    // WARN: Chat and Responses have none.
    pub budget_tokens: Option<u64>,
    /// Whether the thinking is returned, summarized where the provider only
    /// summarizes it. `Some(false)` asks that it is withheld.
    pub summary: Option<bool>,
}

impl Reasoning {
    /// Thinking of this named `effort`.
    pub fn effort(effort: Effort) -> Self {
        Self {
            effort: Some(effort),
            ..Self::default()
        }
    }

    /// Thinking of at most `tokens`.
    pub fn budget(tokens: u64) -> Self {
        Self {
            budget_tokens: Some(tokens),
            ..Self::default()
        }
    }
}

/// A named amount of thinking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Effort {
    /// No thinking.
    Off,
    /// The least thinking.
    // WARN: Anthropic has none.
    Minimal,
    /// Little thinking.
    Low,
    /// Moderate thinking.
    Medium,
    /// Much thinking.
    High,
    /// More thinking than [`Effort::High`].
    XHigh,
    /// The most thinking the model can do.
    // WARN: Chat Completions and Gemini write their nearest, `xhigh`.
    Max,
}

/// A common structured-output requirement.
#[derive(Debug, Clone, PartialEq)]
pub enum ResponseFormat {
    /// Ordinary text.
    Text,
    /// A JSON object, without a supplied schema.
    // WARN: Anthropic and Converse have no such mode.
    JsonObject,
    /// JSON matching a named schema.
    JsonSchema {
        /// Schema name.
        name: String,
        /// Optional schema description.
        description: Option<String>,
        /// JSON Schema definition.
        schema: Value,
        /// Whether the answer must hold to the schema exactly.
        // WARN: only OpenAI's two formats say it; Anthropic, Gemini and
        // Converse hold the answer to the schema, and drop it.
        strict: Option<bool>,
    },
}

/// The kind's input: a conversation request.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Input {
    /// The model asked for, if any.
    pub model: Option<String>,
    /// The messages, in order.
    pub messages: Vec<Message>,
    /// Generation behavior, independent of transport framing.
    pub options: GenerationOptions,
    /// The end user's id, as the client names them to the provider.
    pub user: Option<String>,
    /// The tools the model may call.
    pub tools: Vec<Tool>,
    /// The tools the provider runs itself while it answers.
    pub provider_tools: Vec<ProviderTool>,
    /// The request's fields the kind has no place for, such as a seed.
    pub native: Native,
}

impl Input {
    /// A request of these `messages` alone, such as a judge's own prompt.
    pub fn new(messages: impl IntoIterator<Item = Message>) -> Self {
        Self {
            messages: messages.into_iter().collect(),
            ..Self::default()
        }
    }

    /// The model asked for, if any.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// Asks for `model`.
    pub fn set_model(&mut self, model: String) {
        self.model = Some(model);
    }
}

/// A filter that asks for `model`, such as `cx.filter(set_model(m))`.
pub fn set_model(
    model: impl Into<String>,
) -> impl FnMut(&mut Input) -> Result<(), Fault> + Clone + Send + 'static {
    let model = model.into();
    move |chat: &mut Input| {
        chat.model = Some(model.clone());
        Ok(())
    }
}

/// One message of a conversation: its author and what it says.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Message {
    /// Its author.
    pub role: Role,
    /// What it says, part by part.
    pub content: Vec<Content>,
    /// The message's fields the kind has no place for, such as a name.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub native: Native,
}

impl Message {
    /// A message of one part.
    pub fn new(role: Role, content: impl Into<Content>) -> Self {
        Self {
            role,
            content: vec![content.into()],
            native: Native::default(),
        }
    }

    /// The message's text parts, joined; tool calls, results and other
    /// content are skipped.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .map(|c| match c {
                Content::Text { text, .. } => text.as_str(),
                _ => "",
            })
            .collect()
    }

    /// Whether the kind has a place for all of it: a known role, no native
    /// fields on the message, and text parts (whose own native fields, such as
    /// a cache marker, do not change what they say).
    pub fn is_plain(&self) -> bool {
        let text = |c: &Content| matches!(c, Content::Text { .. });
        !matches!(self.role, Role::Native(_))
            && self.native.is_empty()
            && self.content.iter().all(text)
    }
}

/// Who wrote a message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Role {
    /// Instructions for the model.
    System,
    /// Instructions for the model with a developer's authority; a format that has no
    /// such role writes them as system.
    // WARN: only OpenAI's formats have it; Anthropic, Gemini and Converse
    // write it as system.
    Developer,
    /// The person or program using the model.
    User,
    /// The model.
    Assistant,
    /// A role the kind has no form for, as its format names it; only a call
    /// in that format can send it.
    #[cfg_attr(feature = "serde", serde(with = "dropped"))]
    Native(Native),
}

/// A part of a message; a plugin that must see all of it refuses variants
/// it does not know.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Content {
    /// Text.
    #[non_exhaustive]
    Text {
        /// The text.
        text: String,
        /// A mark that the conversation up to the end of this text is kept
        /// in the provider's cache, for a later request to read.
        // WARN: only Anthropic and OpenAI's two formats mark a part; Gemini
        // and Converse drop it. A mark on a part that is no text, or on a
        // tool, stays native.
        #[cfg_attr(feature = "serde", serde(default))]
        cache: Option<CacheMark>,
        /// The part's fields the kind has no place for.
        #[cfg_attr(feature = "serde", serde(skip))]
        native: Native,
    },
    /// Reasoning retained in conversation history.
    Reasoning {
        /// Reasoning text.
        text: String,
        /// The part's fields the kind has no place for.
        #[cfg_attr(feature = "serde", serde(skip))]
        native: Native,
    },
    /// A provider's opaque signature over the part right before it, carried
    /// back untouched.
    // WARN: not every format can carry every signature: Anthropic, Bedrock
    // and Responses sign only reasoning, Gemini any part, and Chat
    // Completions only a call or a text, by Google's `extra_content`.
    Signature(String),
    /// Reasoning the provider withheld, as its opaque data, carried back
    /// untouched.
    // WARN: only Anthropic and Bedrock have a form for it.
    Withheld(String),
    /// An image with a typed source and MIME type.
    Image(Media),
    /// Audio with a typed source and MIME type.
    // WARN: Anthropic has no form for audio, and Responses takes none yet.
    Audio(Media),
    /// A document with a typed source and MIME type.
    Document(Media),
    /// A tool call an assistant made.
    #[non_exhaustive]
    ToolCall {
        /// The call's id, which its result names.
        id: String,
        /// The tool's name.
        name: String,
        /// Its arguments, as JSON text.
        arguments: String,
        /// The part's fields the kind has no place for.
        #[cfg_attr(feature = "serde", serde(skip))]
        native: Native,
    },
    /// What a tool answered a call.
    #[non_exhaustive]
    ToolResult {
        /// The id of the call it answers.
        id: String,
        /// What the tool said.
        content: Vec<Content>,
        /// Whether the call failed.
        is_error: bool,
        /// The part's fields the kind has no place for.
        #[cfg_attr(feature = "serde", serde(skip))]
        native: Native,
    },
    /// A part the kind has no form for, such as a provider-run tool's
    /// block, as its format has it; only a call in that format can send it.
    #[cfg_attr(feature = "serde", serde(with = "dropped"))]
    Native(Native),
}

impl Content {
    /// A call of tool `name`, with its `id` and its `arguments` as JSON text.
    pub fn tool_call(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Content::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
            native: Native::default(),
        }
    }

    /// The answer to call `id`: what the tool said, and whether it failed.
    pub fn tool_result(id: impl Into<String>, content: Vec<Content>, is_error: bool) -> Self {
        Content::ToolResult {
            id: id.into(),
            content,
            is_error,
            native: Native::default(),
        }
    }
}

/// How long a provider keeps what a [`Content::Text`] marks for its cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum CacheMark {
    /// As long as the provider does unless told: Anthropic's five minutes,
    /// OpenAI's thirty.
    Default,
    /// The longer of the provider's two lifetimes: Anthropic's hour,
    /// OpenAI's twelve.
    Long,
}

/// A tool a request offers the model.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Tool {
    /// Its name, which a call names.
    pub name: String,
    /// What it does, for the model.
    pub description: Option<String>,
    /// The JSON schema of its arguments.
    pub parameters: Value,
    /// Whether its arguments must match the schema, `None` leaving it to the
    /// format's default, which only a format with a default of its own says.
    pub strict: Option<bool>,
    /// Its fields the kind has no place for, such as a cache marker.
    pub native: Native,
}

impl Tool {
    /// A tool `name` whose arguments `parameters`, a JSON schema, describes.
    pub fn new(name: impl Into<String>, parameters: Value) -> Self {
        Self {
            name: name.into(),
            description: None,
            parameters,
            strict: Some(false),
            native: Native::default(),
        }
    }
}

/// A tool the provider runs itself while it answers.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ProviderTool {
    /// A search of the web, bounded by its domains and where the user is.
    /// What else bounds it is its format's `native`, which only that format
    /// sends.
    WebSearch {
        /// The only domains searched, if any.
        // WARN: Chat Completions and Gemini have none.
        allowed_domains: Vec<String>,
        /// Domains not searched.
        // WARN: only Anthropic has them.
        blocked_domains: Vec<String>,
        /// Roughly where the user is, for local results.
        // WARN: Gemini has none.
        user_location: Option<Location>,
        /// Its fields the kind has no place for.
        native: Native,
    },
    /// Code the model writes and the provider runs, in a sandbox of its own.
    /// What the sandbox is, such as a container, is its format's `native`.
    // WARN: Chat Completions has none. What was run and what it printed
    // come back as the provider's own blocks, which only its format sends.
    CodeExecution {
        /// Its fields the kind has no place for.
        native: Native,
    },
    /// Fetching the pages whose URLs the conversation names.
    // WARN: only Anthropic and Gemini have one.
    UrlFetch {
        /// Its fields the kind has no place for.
        native: Native,
    },
}

/// Roughly where someone is, each part as its vendors name it: a city, a
/// region, an ISO 3166-1 country code and an IANA time zone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Location {
    /// The city.
    pub city: Option<String>,
    /// The region or state.
    pub region: Option<String>,
    /// The two-letter country code.
    pub country: Option<String>,
    /// The time zone.
    pub timezone: Option<String>,
}

/// Whether, or which, tool the model must call.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolChoice {
    /// The model decides.
    Auto,
    /// No tool.
    None,
    /// Some tool.
    Required,
    /// The tool of this name.
    Tool(String),
    /// A tool of these names alone, if the model calls one, or, `required`,
    /// one of them.
    // WARN: Anthropic and Converse cannot narrow the tools, and Gemini only
    // when a call is required: they write `Auto` or `Required`.
    Allowed {
        /// The tools it may call.
        names: Vec<String>,
        /// Whether it must call one.
        required: bool,
    },
}

impl From<&str> for Content {
    fn from(text: &str) -> Self {
        Content::Text {
            text: text.into(),
            cache: None,
            native: Native::default(),
        }
    }
}

impl From<String> for Content {
    fn from(text: String) -> Self {
        Content::Text {
            text,
            cache: None,
            native: Native::default(),
        }
    }
}

/// The kind's output: one event of a reply, streamed or not (an `Output` is
/// not a whole reply; [`Assembled`] is the whole reply, folded from its
/// events). Filters see every event, those that are no content ([`Output::is_content`]) included,
/// such as a usage report.
///
/// Blocks are numbered by the format that decodes them, and may be open
/// together; an event names its block.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Output {
    /// The response begins: its id and model.
    Start(Start),
    /// Content block `block` opens.
    BlockStart {
        /// The block: a number unique in the response, which a format
        /// gives in the order blocks open, and a plugin may give its own.
        block: u32,
        /// What it holds.
        kind: Block,
    },
    /// The next part of block `block`, of the block's own kind.
    Delta {
        /// The block it belongs to.
        block: u32,
        /// The part, which says what it holds.
        delta: Delta,
    },
    /// Block `block` is complete.
    BlockEnd {
        /// The block that is complete.
        block: u32,
    },
    /// Usage the provider reports, as an increment. A plugin that meters a
    /// call sums it in a provider-edge filter, which sees every event.
    Usage(Usage),
    /// Why the model stopped.
    Finish(Finish),
    /// The provider's opaque signature over block `block`
    /// ([`Content::Signature`]), or, `None`, reasoning withheld
    /// ([`Content::Withheld`]).
    Signature {
        /// The block it seals.
        block: Option<u32>,
        /// The signature, untouched.
        data: String,
    },
    /// Fields of block `block` the kind has no place for, as their format
    /// has them: a client of that format gets them with the block,
    /// [`Assembled::replay`] keeps them on its part, and another format drops
    /// them.
    BlockFields {
        /// The block they are of.
        block: u32,
        /// The fields.
        native: Native,
    },
    /// An event about block `block` the kind has no form for, as its format
    /// has it (a block of a tool the provider runs, an annotation): sent
    /// only in that format, which names the block `block`.
    BlockNative {
        /// The block it is about, which only such events may carry.
        block: u32,
        /// The event.
        native: Native,
    },
    /// An event the kind has no form for, as its format has it (pings,
    /// provider-specific events). Sent only in that format.
    Native(Native),
}

/// Which response the events belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Start {
    /// The response's id.
    pub id: String,
    /// The model that replied.
    pub model: String,
    /// The response's fields the kind has no place for, such as a
    /// fingerprint.
    pub native: Native,
}

/// What a content block holds.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Block {
    /// Text.
    Text,
    /// A tool call the model makes; its [`Delta::Arguments`] are its
    /// arguments, as JSON text.
    ToolCall {
        /// The call's id, which its result names.
        id: String,
        /// The tool's name.
        name: String,
    },
    /// The model's reasoning.
    Reasoning,
    /// A tool call the gateway ran itself, as its tool loop does, which the
    /// client is not to run: its [`Delta::Arguments`] are its arguments, as
    /// JSON text, and the [`Block::ToolResult`] of its id follows it. A
    /// format with no form for the pair drops both.
    GatewayCall {
        /// The call's id, which its result names.
        id: String,
        /// The tool's name, as the model called it.
        name: String,
    },
    /// What the tool of the [`Block::GatewayCall`] `id` answered, as the
    /// model read it: its [`Delta::Result`]s are the answer.
    ToolResult {
        /// The id of the call it answers.
        id: String,
        /// Whether the call failed; the answer then says why.
        is_error: bool,
    },
}

/// The next part of a block, of the block's own kind.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Delta {
    /// Text of a [`Block::Text`].
    Text(String),
    /// The next part of a [`Block::ToolCall`]'s or a [`Block::GatewayCall`]'s
    /// arguments, as JSON text.
    Arguments(String),
    /// Reasoning of a [`Block::Reasoning`].
    Reasoning(String),
    /// The next part of a [`Block::ToolResult`]'s answer.
    Result(String),
}

impl Delta {
    /// The text it holds, whatever its kind.
    pub fn as_str(&self) -> &str {
        match self {
            Delta::Text(s) | Delta::Arguments(s) | Delta::Reasoning(s) | Delta::Result(s) => s,
        }
    }

    /// The text it holds, to append to.
    pub fn as_mut_string(&mut self) -> &mut String {
        match self {
            Delta::Text(s) | Delta::Arguments(s) | Delta::Reasoning(s) | Delta::Result(s) => s,
        }
    }
}

impl Start {
    /// The start of a response of this `id` and `model`.
    pub fn new(id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            model: model.into(),
            native: Native::default(),
        }
    }
}

impl Output {
    /// The start of a response of this `id` and `model`.
    pub fn start(id: impl Into<String>, model: impl Into<String>) -> Self {
        Output::Start(Start::new(id, model))
    }

    /// Block `block` opens as `kind`.
    pub fn block_start(block: u32, kind: Block) -> Self {
        Output::BlockStart { block, kind }
    }

    /// The next text of the [`Block::Text`] `block`.
    pub fn text(block: u32, text: impl Into<String>) -> Self {
        Output::Delta {
            block,
            delta: Delta::Text(text.into()),
        }
    }

    /// The next part of the arguments of the [`Block::ToolCall`] `block`.
    pub fn arguments(block: u32, json: impl Into<String>) -> Self {
        Output::Delta {
            block,
            delta: Delta::Arguments(json.into()),
        }
    }

    /// The next reasoning of the [`Block::Reasoning`] `block`.
    pub fn reasoning(block: u32, text: impl Into<String>) -> Self {
        Output::Delta {
            block,
            delta: Delta::Reasoning(text.into()),
        }
    }

    /// The next part of the answer of the [`Block::ToolResult`] `block`.
    pub fn result(block: u32, text: impl Into<String>) -> Self {
        Output::Delta {
            block,
            delta: Delta::Result(text.into()),
        }
    }

    /// Block `block` is complete.
    pub fn block_end(block: u32) -> Self {
        Output::BlockEnd { block }
    }

    /// The provider's signature over `block`, or over reasoning withheld.
    pub fn signature(block: Option<u32>, data: impl Into<String>) -> Self {
        Output::Signature {
            block,
            data: data.into(),
        }
    }

    /// Usage the provider reports, as an increment.
    pub fn usage(usage: Usage) -> Self {
        Output::Usage(usage)
    }

    /// The model stopped for this reason.
    pub fn finished(finish: Finish) -> Self {
        Output::Finish(finish)
    }

    /// Fields of block `block` the kind has no place for
    /// ([`Output::BlockFields`]).
    pub fn block_fields(block: u32, native: Native) -> Self {
        Output::BlockFields { block, native }
    }

    /// An event about block `block` the kind has no form for
    /// ([`Output::BlockNative`]).
    pub fn block_native(block: u32, native: Native) -> Self {
        Output::BlockNative { block, native }
    }

    /// Whether it is content: a start, a block event or a finish. Usage and
    /// natives are not.
    pub fn is_content(&self) -> bool {
        !matches!(
            self,
            Output::Usage(_)
                | Output::BlockFields { .. }
                | Output::BlockNative { .. }
                | Output::Native(_)
        )
    }
}

/// Why the model stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Finish {
    /// A natural end or a stop sequence.
    Stop,
    /// The token limit.
    Length,
    /// The model wants a tool called.
    ToolUse,
    /// A safety filter.
    Filtered,
    /// A reason the kind has no form for, as its format names it; only a
    /// response in that format can say it, and another writes its
    /// `fallback`, if it has one.
    #[non_exhaustive]
    Native {
        /// The reason, as its format names it.
        native: Native,
        /// The kind's reason nearest to it, which another format writes.
        fallback: Option<Box<Finish>>,
    },
}

impl Finish {
    /// A reason the kind has no form for, which another format writes as
    /// `fallback`, if any.
    pub fn native(native: Native, fallback: Option<Finish>) -> Self {
        let fallback = fallback.map(Box::new);
        Finish::Native { native, fallback }
    }

    /// The nearest non-`Native` reason following `fallback`, if any.
    pub fn canonical(&self) -> Option<&Finish> {
        match self {
            Finish::Native { fallback, .. } => fallback.as_deref().and_then(Finish::canonical),
            other => Some(other),
        }
    }

    /// Whether this reason, or its canonical fallback, is [`Finish::Filtered`].
    pub fn is_filtered(&self) -> bool {
        matches!(self.canonical(), Some(Finish::Filtered))
    }
}

/// A response block with its deltas joined. Its text is ordinary text,
/// JSON argument text, or reasoning, according to `kind`.
#[derive(Debug, Clone, PartialEq)]
pub struct AssembledBlock {
    /// The block's identifier in the event stream.
    pub block: u32,
    /// What the block holds.
    pub kind: Block,
    /// The concatenated deltas, without parsing or rewriting them.
    pub text: String,
    ended: bool,
}

/// A block or opaque event in an assembled response. Blocks occupy the
/// position of their first start; opaque events retain their arrival order.
#[derive(Debug, Clone, PartialEq)]
pub enum AssembledItem {
    /// An assembled content block.
    Block(AssembledBlock),
    /// A signature, over `block` or over reasoning withheld.
    Signature {
        /// The block it seals.
        block: Option<u32>,
        /// The signature.
        data: String,
    },
    /// Fields of a block ([`Output::BlockFields`]).
    BlockFields {
        /// The block they are of.
        block: u32,
        /// The fields.
        native: Native,
    },
    /// A format-specific event about a block ([`Output::BlockNative`]).
    BlockNative {
        /// The block it is about.
        block: u32,
        /// The event.
        native: Native,
    },
    /// A format-specific event, kept without interpretation.
    Native(Native),
}

/// Response events collected for inspection or whole-body encoding.
/// Text, tool calls, reasoning and opaque events stay in one ordered list.
/// This is a fold, not a check that the source completed: stream termination
/// and truncation belong to its reader. [`Assembled::replay`] reads it as the
/// assistant message that holds what was said.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Assembled {
    /// The response's start, if one came.
    pub start: Option<Start>,
    /// Why the model stopped, if it said.
    pub finish: Option<Finish>,
    /// All reported usage increments, summed.
    pub usage: Usage,
    items: Vec<AssembledItem>,
}

impl Assembled {
    /// The blocks and opaque events, in order. Read-only while assembling
    /// so callers cannot invalidate the state used by subsequent deltas.
    pub fn items(&self) -> &[AssembledItem] {
        &self.items
    }

    /// The provider's signature over block `block`, if it signed it.
    pub fn signature(&self, block: u32) -> Option<&str> {
        self.items.iter().find_map(|item| match item {
            AssembledItem::Signature {
                block: Some(b),
                data,
            } if *b == block => Some(data.as_str()),
            _ => None,
        })
    }

    /// The content blocks, in the order they opened.
    pub fn blocks(&self) -> impl Iterator<Item = &AssembledBlock> {
        self.items.iter().filter_map(|item| match item {
            AssembledItem::Block(part) => Some(part),
            _ => None,
        })
    }

    /// Join text blocks, skipping tool arguments, reasoning and opaque events.
    pub fn text(&self) -> String {
        self.blocks()
            .filter(|part| part.kind == Block::Text)
            .map(|part| part.text.as_str())
            .collect()
    }

    /// What the model said, as the assistant message holds it: its text,
    /// reasoning and tool calls in order, each with the fields its format kept
    /// beside it and its signatures after it. A call the gateway ran is not
    /// one the assistant's message holds: [`Assembled::messages`] keeps it,
    /// with its result.
    pub fn replay(&self) -> Vec<Content> {
        self.parts(false)
    }

    /// What was said, as the messages of a conversation that holds it: the
    /// assistant's ([`Assembled::replay`]), in which each call the gateway
    /// ran ([`Block::GatewayCall`]) is a tool call, and its result
    /// ([`Block::ToolResult`]) a user's message after it, those of one run
    /// together, before the assistant's next. Without such a call, one
    /// assistant message, empty if nothing was said.
    pub fn messages(&self) -> Vec<Message> {
        let message = |role, content| Message {
            role,
            content,
            native: Native::default(),
        };
        let mut messages = vec![message(Role::Assistant, Vec::new())];
        for part in self.parts(true) {
            let role = match part {
                Content::ToolResult { .. } => Role::User,
                _ => Role::Assistant,
            };
            match messages.last_mut() {
                Some(last) if last.role == role => last.content.push(part),
                _ => messages.push(message(role, vec![part])),
            }
        }
        messages
    }

    /// The parts said, with the calls the gateway ran and their results if
    /// `ran`.
    fn parts(&self, ran: bool) -> Vec<Content> {
        // A block's latest fields are what its format last said of it.
        let mut kept: HashMap<u32, &Native> = HashMap::new();
        for item in self.items() {
            if let AssembledItem::BlockFields { block, native } = item {
                kept.insert(*block, native);
            }
        }
        let native_of = |block: u32| kept.get(&block).map(|n| (*n).clone()).unwrap_or_default();
        // A call's arguments, `{}` if it said none.
        fn arguments(text: &str) -> &str {
            Some(text).filter(|t| !t.trim().is_empty()).unwrap_or("{}")
        }
        let mut parts = Vec::new();
        for item in self.items() {
            match item {
                AssembledItem::Block(b) => {
                    let native = native_of(b.block);
                    // A part a provider signed is kept for its signature, even empty.
                    let signed = self.signature(b.block).is_some();
                    match &b.kind {
                        Block::Text if !b.text.is_empty() || signed => {
                            let mut part = Content::from(b.text.clone());
                            if let Content::Text { native: n, .. } = &mut part {
                                *n = native;
                            }
                            parts.push(part);
                        }
                        Block::Reasoning if !b.text.is_empty() || !native.is_empty() || signed => {
                            parts.push(Content::Reasoning {
                                text: b.text.clone(),
                                native,
                            });
                        }
                        Block::ToolCall { id, name } => {
                            let mut part = Content::tool_call(id, name, arguments(&b.text));
                            if let Content::ToolCall { native: n, .. } = &mut part {
                                *n = native;
                            }
                            parts.push(part);
                        }
                        Block::GatewayCall { id, name } if ran => {
                            parts.push(Content::tool_call(id, name, arguments(&b.text)));
                        }
                        Block::ToolResult { id, is_error } if ran => {
                            let answer = vec![Content::from(b.text.clone())];
                            parts.push(Content::tool_result(id, answer, *is_error));
                        }
                        _ => {}
                    }
                }
                AssembledItem::Signature { block, data } => parts.push(match block {
                    Some(_) => Content::Signature(data.clone()),
                    None => Content::Withheld(data.clone()),
                }),
                _ => {}
            }
        }
        parts
    }

    /// Fold the next event. Reject duplicate response starts, conflicting
    /// block starts, mismatched deltas, and events for unopened or closed
    /// blocks. Repeating the same start of an open block is allowed, so a
    /// filter can append to it without opening another block.
    pub fn push(&mut self, reply: &Output) -> Result<(), Fault> {
        match reply {
            Output::Start(start) => match self.start {
                Some(_) => return Err(malformed("the response starts twice")),
                None => self.start = Some(start.clone()),
            },
            Output::BlockStart { block, kind } => match self.part(*block) {
                Some(part) if part.kind == *kind && !part.ended => {}
                Some(_) => return Err(malformed("a block opens twice")),
                None => self.items.push(AssembledItem::Block(AssembledBlock {
                    block: *block,
                    kind: kind.clone(),
                    text: String::new(),
                    ended: false,
                })),
            },
            Output::Delta { block, delta } => {
                let part = self.open_part(*block)?;
                if !matches!(
                    (&part.kind, delta),
                    (Block::Text, Delta::Text(_))
                        | (Block::ToolCall { .. }, Delta::Arguments(_))
                        | (Block::Reasoning, Delta::Reasoning(_))
                        | (Block::GatewayCall { .. }, Delta::Arguments(_))
                        | (Block::ToolResult { .. }, Delta::Result(_))
                ) {
                    return Err(malformed("a delta is not of its block's kind"));
                }
                part.text.push_str(delta.as_str());
            }
            Output::BlockEnd { block } => self.open_part(*block)?.ended = true,
            Output::Usage(usage) => self.usage += usage,
            Output::Finish(finish) => self.finish = Some(finish.clone()),
            // A signature follows the block it seals; reasoning withheld, what came before.
            Output::Signature { block, data } => {
                if block.is_some_and(|b| self.part(b).is_none()) {
                    return Err(malformed("a signature names a block that never opened"));
                }
                // After its block and the signatures it already has.
                let sealed = |i: &_| match i {
                    AssembledItem::Block(b) => Some(b.block) == *block,
                    AssembledItem::Signature { block: b, .. } => b.is_some() && b == block,
                    _ => false,
                };
                let at =
                    (self.items.iter().rposition(sealed)).map_or(self.items.len(), |at| at + 1);
                let (block, data) = (*block, data.clone());
                self.items
                    .insert(at, AssembledItem::Signature { block, data });
            }
            Output::BlockFields { block, native } => self.items.push(AssembledItem::BlockFields {
                block: *block,
                native: native.clone(),
            }),
            Output::BlockNative { block, native } => self.items.push(AssembledItem::BlockNative {
                block: *block,
                native: native.clone(),
            }),
            Output::Native(native) => self.items.push(AssembledItem::Native(native.clone())),
        }
        Ok(())
    }

    fn part(&mut self, block: u32) -> Option<&mut AssembledBlock> {
        self.items.iter_mut().find_map(|item| match item {
            AssembledItem::Block(part) if part.block == block => Some(part),
            _ => None,
        })
    }

    fn open_part(&mut self, block: u32) -> Result<&mut AssembledBlock, Fault> {
        match self.part(block) {
            Some(part) if !part.ended => Ok(part),
            Some(_) => Err(malformed("an event names a block that has ended")),
            None => Err(malformed("an event names a block that never opened")),
        }
    }
}

/// A sequence of events that is no response.
fn malformed(what: &str) -> Fault {
    Fault::upstream(format!("the response is malformed: {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::FaultKind;
    use serde_json::json;

    fn fold(events: &[Output]) -> Result<Assembled, Fault> {
        let mut all = Assembled::default();
        events.iter().try_for_each(|e| all.push(e))?;
        Ok(all)
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_message_is_read_back_as_it_was_kept() {
        let native = Native::new(json!({"cache": "x"}));
        let mut message = Message::new(Role::User, "hi");
        message.content.extend([
            Content::Reasoning {
                text: "why".into(),
                native: Native::default(),
            },
            Content::Signature("s".into()),
            Content::tool_call("c1", "lookup", "{}"),
            Content::tool_result("c1", vec![Content::from("42")], false),
            Content::Image(Media::new(
                "image/png",
                MediaSource::Bytes(bytes::Bytes::from_static(b"png")),
            )),
            Content::Document(Media::new(
                "application/pdf",
                MediaSource::Url("https://x.test/a.pdf".into()),
            )),
        ]);
        let mut natives = message.clone();
        natives.native = native.clone();
        if let Content::Reasoning { native: n, .. } = &mut natives.content[1] {
            *n = native;
        }
        natives.content.push(Content::Native(Native::new(1)));
        message.content.push(Content::Native(Native::default()));
        // A native is not kept: it reads back as none.
        let kept = serde_json::to_vec(&natives).expect("kept");
        let back = serde_json::from_slice::<Message>(&kept).expect("read back");
        assert_eq!(back, message);
        // One kept as a format's JSON before reads back as none.
        let old = json!({"format": "openai", "value": {"cache": "x"}});
        let mut kept = serde_json::to_value(&message).expect("kept");
        kept["native"] = old.clone();
        kept["content"][1]["Reasoning"]["native"] = old.clone();
        kept["content"][7]["Native"] = old;
        kept["role"] = json!({"Native": {"format": "openai", "name": "critic"}});
        let back = serde_json::from_value::<Message>(kept).expect("read back");
        assert_eq!(
            (back.role, back.content),
            (Role::Native(Native::default()), message.content)
        );
    }

    #[test]
    fn plain_values_compare_by_what_they_say() {
        let a = Message::new(Role::User, "hi");
        let mut b = a.clone();
        assert_eq!(a, b);
        b.native = Native::new(json!({"name": "x"}));
        assert_ne!(a, b);
        assert!(a.is_plain() && !b.is_plain());
        let tagged = Message::new(Role::Native(Native::new("tool")), "x");
        assert!(!tagged.is_plain());
    }

    #[test]
    fn parts_roles_and_finishes_carry_their_format_and_extra() {
        struct Other;
        let mut cached = Message::new(Role::User, "hi");
        if let Content::Text { native, .. } = &mut cached.content[0] {
            *native = Native::new(json!({"cache_control": 1}));
        }
        // A part's native does not change what it says.
        assert!(cached.is_plain());
        assert_ne!(cached, Message::new(Role::User, "hi"));
        // A native is the one value it holds, readable only as its type.
        let critic = Native::new("critic");
        assert_eq!(Role::Native(critic.clone()), Role::Native(critic.clone()));
        assert_ne!(
            Role::Native(critic.clone()),
            Role::Native(Native::new("critic"))
        );
        assert_ne!(
            Finish::native(Native::new("x"), None),
            Finish::native(Native::new(Other), None)
        );
        assert_eq!(critic.get::<&str>(), Some(&"critic"));
        assert!(critic.get::<Other>().is_none());
        assert!(Native::new(Other).get::<&str>().is_none());
    }

    #[test]
    fn events_fold_into_the_whole_answer() {
        let usage = Usage::new(3, 0);
        let fields = Native::new(json!({"index": 0}));
        let all = fold(&[
            Output::start("r1", "m"),
            Output::block_start(0, Block::Reasoning),
            Output::reasoning(0, "hm"),
            Output::signature(Some(0), "sig"),
            Output::block_end(0),
            Output::signature(None, "withheld"),
            Output::block_start(1, Block::Text),
            Output::text(1, "Hel"),
            Output::text(1, "lo"),
            Output::block_end(1),
            Output::block_fields(2, fields.clone()),
            Output::block_start(
                2,
                Block::ToolCall {
                    id: "t".into(),
                    name: "f".into(),
                },
            ),
            Output::arguments(2, "{\"a\":"),
            Output::arguments(2, "1}"),
            Output::signature(Some(2), "call"),
            Output::signature(Some(2), "again"),
            Output::block_end(2),
            Output::Native(Native::new(json!({"type": "ping"}))),
            Output::usage(usage),
            Output::usage(usage),
            Output::finished(Finish::ToolUse),
        ])
        .expect("a response");
        assert_eq!(all.start.as_ref().map(|s| s.id.as_str()), Some("r1"));
        let blocks: Vec<_> = all.blocks().map(|p| (&p.kind, p.text.as_str())).collect();
        assert_eq!(
            blocks,
            [
                (&Block::Reasoning, "hm"),
                (&Block::Text, "Hello"),
                (
                    &Block::ToolCall {
                        id: "t".into(),
                        name: "f".into()
                    },
                    "{\"a\":1}"
                ),
            ]
        );
        assert_eq!(all.text(), "Hello");
        // Each signature follows the part it seals; reasoning withheld stays in place.
        let mut call = Content::tool_call("t", "f", "{\"a\":1}");
        if let Content::ToolCall { native, .. } = &mut call {
            *native = fields;
        }
        let reasoning = Content::Reasoning {
            text: "hm".into(),
            native: Native::default(),
        };
        assert_eq!(
            all.replay(),
            [
                reasoning,
                Content::Signature("sig".into()),
                Content::Withheld("withheld".into()),
                Content::from("Hello"),
                call,
                Content::Signature("call".into()),
                Content::Signature("again".into()),
            ]
        );
        assert_eq!(all.finish, Some(Finish::ToolUse));
        assert_eq!(all.usage.input_tokens, 6);
        assert!(matches!(all.items().last(), Some(AssembledItem::Native(n))
            if n.get::<Value>() == Some(&json!({"type": "ping"}))));
    }

    #[test]
    fn a_call_the_gateway_ran_is_a_tool_turn_of_its_own_with_its_result() {
        let ran = |block, id: &str, arguments: &str| {
            let call = Block::GatewayCall {
                id: id.into(),
                name: "gh__search".into(),
            };
            [
                Output::block_start(block, call),
                Output::arguments(block, arguments),
                Output::block_end(block),
            ]
        };
        let answered = |block, id: &str, text: &str, is_error| {
            let result = Block::ToolResult {
                id: id.into(),
                is_error,
            };
            [
                Output::block_start(block, result),
                Output::result(block, text),
                Output::block_end(block),
            ]
        };
        let mut events = vec![
            Output::start("r1", "m"),
            Output::block_start(0, Block::Text),
            Output::text(0, "Looking."),
            Output::block_end(0),
        ];
        events.extend(ran(1, "c1", "{\"q\":\"a\"}"));
        events.extend(answered(2, "c1", "found a", false));
        events.extend(ran(3, "c2", ""));
        events.extend(answered(4, "c2", "no access", true));
        events.extend([
            Output::block_start(5, Block::Text),
            Output::text(5, "Done."),
            Output::block_end(5),
            Output::finished(Finish::Stop),
        ]);
        let all = fold(&events).expect("a response");
        // The text alone is the assistant's, and the calls are not its to replay.
        assert_eq!(all.text(), "Looking.Done.");
        assert_eq!(
            all.replay(),
            [Content::from("Looking."), Content::from("Done.")]
        );
        let result = |id: &str, text: &str, is_error| {
            Content::tool_result(id, vec![Content::from(text)], is_error)
        };
        let turn = |role, content: Vec<Content>| Message {
            role,
            content,
            native: Native::default(),
        };
        assert_eq!(
            all.messages(),
            [
                turn(
                    Role::Assistant,
                    vec![
                        Content::from("Looking."),
                        Content::tool_call("c1", "gh__search", "{\"q\":\"a\"}"),
                    ]
                ),
                turn(Role::User, vec![result("c1", "found a", false)]),
                turn(
                    Role::Assistant,
                    vec![Content::tool_call("c2", "gh__search", "{}")]
                ),
                turn(Role::User, vec![result("c2", "no access", true)]),
                turn(Role::Assistant, vec![Content::from("Done.")]),
            ]
        );
        // A reply without such a call is one message, as `replay` says it.
        let plain = fold(&events[..4]).expect("a response");
        assert_eq!(
            plain.messages(),
            [turn(Role::Assistant, vec![Content::from("Looking.")])]
        );
        let empty = Assembled::default().messages();
        assert_eq!(empty, [turn(Role::Assistant, Vec::new())]);
    }

    #[test]
    fn a_sequence_that_is_no_response_is_refused() {
        let text = || Output::block_start(0, Block::Text);
        for events in [
            vec![Output::text(0, "x")],
            vec![Output::block_end(0)],
            vec![Output::signature(Some(0), "s")],
            vec![text(), Output::block_end(0), Output::text(0, "x")],
            vec![text(), Output::block_end(0), Output::block_end(0)],
            vec![text(), Output::block_end(0), text()],
            vec![text(), Output::block_start(0, Block::Reasoning)],
            vec![text(), Output::reasoning(0, "x")],
            vec![text(), Output::arguments(0, "{}")],
            vec![
                Output::block_start(0, Block::Reasoning),
                Output::text(0, "x"),
            ],
            vec![Output::start("a", "m"), Output::start("b", "m")],
        ] {
            let end = fold(&events).err();
            assert!(end.is_some_and(|f| f.is(FaultKind::Provider)), "{events:?}");
        }
        // A start repeated for an open block, as a filter adding to it writes.
        assert!(fold(&[text(), Output::text(0, "a"), text(), Output::text(0, "b")]).is_ok());
    }

    #[test]
    fn interleaved_blocks_keep_their_place_beside_opaque_events() {
        let signature = json!({"index": 9, "signature": "signed"});
        let mut all = fold(&[
            Output::block_start(9, Block::Reasoning),
            Output::reasoning(9, "think"),
            Output::Native(Native::new(signature.clone())),
            Output::block_start(2, Block::Text),
            Output::text(2, "ans"),
            Output::reasoning(9, "ing"),
            Output::block_end(9),
            Output::text(2, "wer"),
        ])
        .expect("interleaved response");
        assert!(matches!(&all.items()[0], AssembledItem::Block(p)
            if p.block == 9 && p.kind == Block::Reasoning && p.text == "thinking"));
        assert!(matches!(&all.items()[1], AssembledItem::Native(n)
            if n.get::<Value>() == Some(&signature)));
        assert!(matches!(&all.items()[2], AssembledItem::Block(p)
            if p.block == 2 && p.kind == Block::Text && p.text == "answer"));
        assert_eq!(all.text(), "answer");

        let before = all.clone();
        assert!(all.push(&Output::arguments(2, "wrong kind")).is_err());
        assert_eq!(all, before, "a rejected delta changes nothing");
        all.push(&Output::text(2, "!")).expect("still open");
        all.push(&Output::block_end(2)).expect("closes");
        assert_eq!(all.text(), "answer!");
    }

    #[test]
    fn a_delta_of_another_kind_than_its_block_is_refused() {
        let call = Block::ToolCall {
            id: "t".into(),
            name: "f".into(),
        };
        let ran = Block::GatewayCall {
            id: "t".into(),
            name: "f".into(),
        };
        let result = Block::ToolResult {
            id: "t".into(),
            is_error: false,
        };
        for (kind, wrong) in [
            (Block::Text, Output::arguments(0, "{}")),
            (Block::Text, Output::reasoning(0, "x")),
            (Block::Text, Output::result(0, "x")),
            (call.clone(), Output::text(0, "x")),
            (call.clone(), Output::reasoning(0, "x")),
            (call, Output::result(0, "x")),
            (Block::Reasoning, Output::text(0, "x")),
            (Block::Reasoning, Output::arguments(0, "{}")),
            (ran.clone(), Output::text(0, "x")),
            (ran, Output::result(0, "x")),
            (result.clone(), Output::text(0, "x")),
            (result, Output::arguments(0, "{}")),
        ] {
            let mut all = Assembled::default();
            all.push(&Output::block_start(0, kind.clone()))
                .expect("opens");
            let end = all.push(&wrong).err();
            assert!(
                end.is_some_and(|f| f.is(FaultKind::Provider)),
                "{kind:?} {wrong:?}"
            );
        }
    }
    #[test]
    fn only_usage_and_other_events_are_no_content() {
        assert!(Output::start("a", "m").is_content());
        assert!(Output::text(0, "x").is_content());
        assert!(Output::finished(Finish::Stop).is_content());
        assert!(!Output::usage(Usage::default()).is_content());
        assert!(!Output::Native(Native::new(1)).is_content());
    }

    #[test]
    fn finish_canonical_and_is_filtered_unwrap_native_fallbacks() {
        assert_eq!(Finish::Stop.canonical(), Some(&Finish::Stop));
        assert!(Finish::Filtered.is_filtered());
        assert!(!Finish::Stop.is_filtered());
        let nested = Finish::native(
            Native::new("outer"),
            Some(Finish::native(Native::new("inner"), Some(Finish::Filtered))),
        );
        assert_eq!(nested.canonical(), Some(&Finish::Filtered));
        assert!(nested.is_filtered());
        let bare = Finish::native(Native::new("unknown"), None);
        assert_eq!(bare.canonical(), None);
        assert!(!bare.is_filtered());
    }
}
