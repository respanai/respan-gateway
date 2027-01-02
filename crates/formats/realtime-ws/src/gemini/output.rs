//! What the model says: the Live API's server messages as the kind's
//! [`Output`], read at the provider's edge and written at the client's.
//!
//! A message may say several things, each an event. What a message says
//! beyond its events stays on the first event its client writes a message
//! of, so a message is written back as it came; a message whose events
//! would be written as several, such as a turn of two parts, reaches its
//! client as several, each saying its part.

use respan_gateway_http::native::Json;
use std::sync::atomic::Ordering;

use respan_gateway_core::{ErrorCode, Fault, Native};
use respan_gateway_http::Decoder;
use respan_gateway_http::bytes::Bytes;
use respan_gateway_realtime::{Audio, AudioFormat, Cause, Output, Purpose, Status, Usage};
use respan_gateway_ws::{CloseCode, ProviderClose};
use serde_json::{Map, Value, json};

use super::{Answering, Key, NAME, Shared, State};
use crate::audio::Convert;
use crate::foreign;
use crate::json::{self, at, count, merge, set, string, take, text, untranslatable_output};

/// What a turn the client cancelled says that is dropped: its content, and
/// its end, as its response already ended.
const CANCELLED: &[&[&str]] = &[
    &["serverContent", "modelTurn"],
    &["serverContent", "outputTranscription"],
    &["serverContent", "turnComplete"],
    &["serverContent", "turnCompleteReason"],
    &["toolCall"],
];

/// A canonical transcript already carried by a native model-turn frame.
#[derive(Debug)]
struct InModelTurn;

/// A provider's messages as events.
#[derive(Debug)]
pub(super) struct Provider {
    /// What it shares with the writer of the client's events.
    shared: Shared,
    /// Whether the turn's response ended, by its calls or an interruption,
    /// before the turn did.
    ended: bool,
    /// Whether `voiceActivity` said the user began speaking, since the
    /// last interruption.
    spoke: bool,
    /// Whether an interruption said the user began speaking before
    /// `voiceActivity`, which the Live API sends just after it.
    told: bool,
    /// What was heard of the user's turn, in a transcription.
    heard: String,
    /// Whether the model answers the user's turn, in a transcription,
    /// whose answer is dropped.
    answered: bool,
    /// Whether the current response used Google Search or Maps grounding.
    search_grounded: bool,
    /// Whether the provider announced the end of the session (`goAway`).
    going_away: bool,
}

impl Provider {
    pub(super) fn new(shared: Shared) -> Self {
        Self {
            shared,
            ended: false,
            spoke: false,
            told: false,
            heard: String::new(),
            answered: false,
            search_grounded: false,
            going_away: false,
        }
    }

    pub(super) fn read(&mut self, raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
        let mut v = json::provider_event(&raw)?;
        if !v.is_object() {
            out.push(Output::Native(Native::json::<Key>(v)));
            return Ok(());
        }
        self.going_away |= v.get("goAway").is_some();
        // A model that only transcribes ends its generation, never a turn.
        let generated = v["serverContent"]["generationComplete"] == true;
        self.search_grounded |= search_grounded(&v);
        let used = usage(&mut v, self.search_grounded);
        let mut events = Vec::new();
        let shared = self.shared.clone();
        let mut said = Vec::new();
        if self.decode(&mut shared.lock(), &mut v, &mut events) {
            // Its own, as its client's writer tells a response of another's.
            let native = Native::own::<Key>();
            said.push(Output::ResponseStart { native });
        }
        said.extend(used.map(Output::Usage));
        let ended = events
            .iter()
            .any(|event| matches!(event, Output::ResponseDone { .. }))
            || v["serverContent"]["turnComplete"] == true
            || v["serverContent"]["interrupted"] == true
            || generated;
        if ended {
            self.search_grounded = false;
        }
        let rest = v.as_object().filter(|rest| !rest.is_empty());
        match events
            .iter_mut()
            .find(|e| !matches!(e, Output::ToolCall { .. }))
        {
            Some(first) => keep(first, rest),
            None => {
                events.extend(rest.map(|rest| Output::Native(Native::json::<Key>(rest.clone()))))
            }
        }
        said.extend(events);
        let purpose = shared.lock().applied.as_ref().and_then(|s| s.purpose);
        if purpose != Some(Purpose::Transcription) {
            out.extend(said);
            return Ok(());
        }
        for event in said {
            self.transcribed(event, out);
        }
        if generated && !self.answered {
            out.extend(self.whole());
        }
        Ok(())
    }

    /// `event` in a transcription, which the Live API answers all the
    /// same: its answer is dropped, and the user's transcript is whole when
    /// the answer is (all the user said of its turn has come by then), or
    /// when the user's next turn begins.
    fn transcribed(&mut self, event: Output, out: &mut Vec<Output>) {
        match event {
            Output::InputTranscript {
                ref text,
                complete: false,
                ..
            } => {
                self.heard.push_str(text);
                out.push(event);
            }
            Output::SpeechStarted { .. } => {
                out.extend(self.whole());
                out.push(event);
            }
            Output::ResponseStart { .. } => self.answered = true,
            Output::ResponseDone { status, .. } => {
                self.answered = false;
                if status == Status::Completed {
                    out.extend(self.whole());
                }
            }
            Output::Audio { .. }
            | Output::Text { .. }
            | Output::Transcript { .. }
            | Output::ToolCall { .. } => {}
            event => out.push(event),
        }
    }

    /// The user's whole transcript of its turn, if anything was heard.
    fn whole(&mut self) -> Option<Output> {
        (!self.heard.is_empty()).then(|| Output::InputTranscript {
            text: std::mem::take(&mut self.heard),
            complete: true,
            native: Native::default(),
        })
    }

    /// The events of what `v` says, taken from it; whether a response
    /// begins before them.
    fn decode(&mut self, state: &mut State, v: &mut Value, events: &mut Vec<Output>) -> bool {
        let mut starts = false;
        let mut start = |open: &mut bool, ended: &mut bool| {
            starts |= !*open;
            (*open, *ended) = (true, false);
        };
        if state.cancelled {
            let content = &v["serverContent"];
            // An interrupted turn still ends, which says nothing more.
            self.ended |= content["interrupted"] == true;
            state.cancelled = content["turnComplete"] != true && content["interrupted"] != true;
            for path in CANCELLED {
                json::remove(v, path);
            }
        }
        if let Some(ids) = at(v, &["toolCallCancellation", "ids"]).and_then(Value::as_array) {
            let ids = ids.iter().filter_map(Value::as_str).map(str::to_owned);
            state.withdrawn.extend(ids);
        }
        if let Some(Value::Object(complete)) = v.get("setupComplete").cloned() {
            json::remove(v, &["setupComplete"]);
            let mut session = state.applied.clone().unwrap_or_default();
            session.native = match complete.is_empty() {
                true => Native::default(),
                false => Native::json::<Key>(json!({"setupComplete": complete})),
            };
            events.push(Output::Updated(session));
        }
        let activity = at(v, &["voiceActivity", "type"]).and_then(Value::as_str);
        let activity = activity.map(str::to_owned);
        let activity_event = |v: &mut Value| {
            let at_ms = take(v, &["voiceActivity", "audioOffset"], millis, offset);
            let native = Native::json::<Key>(json!({"voiceActivity": v["voiceActivity"]}));
            json::remove(v, &["voiceActivity"]);
            (at_ms, native)
        };
        match activity.as_deref() {
            // The interruption already said so.
            Some("ACTIVITY_START") if std::mem::take(&mut self.told) => {}
            Some("ACTIVITY_START") => {
                self.spoke = true;
                let (at_ms, native) = activity_event(v);
                events.push(Output::SpeechStarted { at_ms, native });
            }
            Some("ACTIVITY_END") => {
                let (at_ms, native) = activity_event(v);
                events.push(Output::SpeechStopped { at_ms, native });
            }
            _ => {}
        }
        if at(v, &["serverContent", "interrupted"]) == Some(&Value::Bool(true)) {
            // An interruption of no response stays the Live API's to say.
            let said = state.open;
            if !self.spoke {
                self.told = true;
                events.push(Output::SpeechStarted {
                    at_ms: None,
                    native: Native::default(),
                });
            }
            if state.open {
                events.push(Output::ResponseDone {
                    status: Status::Interrupted,
                    native: Native::default(),
                });
                (state.open, self.ended) = (false, true);
            }
            self.spoke = false;
            if said {
                json::remove(v, &["serverContent", "interrupted"]);
            }
        }
        let path = ["serverContent", "inputTranscription", "text"];
        if let Some(heard) = take(v, &path, string, text) {
            events.push(Output::InputTranscript {
                text: heard,
                complete: false,
                native: Native::default(),
            });
        }
        let path = ["serverContent", "modelTurn", "parts"];
        let model_turn = events.len();
        let parts = at(v, &path).and_then(Value::as_array);
        if let Some(parts) = parts.and_then(|p| p.iter().map(part).collect::<Option<Vec<_>>>()) {
            self.told = false;
            start(&mut state.open, &mut self.ended);
            events.extend(parts);
            json::remove(v, &path);
        }
        let path = ["serverContent", "outputTranscription"];
        if let Some(said) = at(v, &path).and_then(|v| string(&v["text"])) {
            start(&mut state.open, &mut self.ended);
            let native = if let Some(part) = events.get_mut(model_turn) {
                let value = json::remove(v, &path);
                let fields = json!({"serverContent": {"outputTranscription": value}});
                keep(part, fields.as_object());
                Native::new(InModelTurn)
            } else {
                json::remove(v, &["serverContent", "outputTranscription", "text"]);
                Native::default()
            };
            events.push(Output::Transcript { text: said, native });
        }
        let path = ["toolCall", "functionCalls"];
        let calls = at(v, &path).and_then(Value::as_array);
        if let Some(calls) = calls.and_then(|c| c.iter().map(call).collect::<Option<Vec<_>>>()) {
            start(&mut state.open, &mut self.ended);
            for call in &calls {
                if let Output::ToolCall { id, name, .. } = call {
                    state.calls.insert(id.clone(), name.clone());
                }
            }
            events.extend(calls);
            events.push(Output::ResponseDone {
                status: Status::Completed,
                native: Native::default(),
            });
            json::remove(v, &path);
            (state.open, self.ended) = (false, true);
        }
        // A turn whose response already ended says nothing more: its end
        // stays the Live API's.
        if at(v, &["serverContent", "turnComplete"]) == Some(&Value::Bool(true)) && !self.ended {
            start(&mut state.open, &mut self.ended);
            json::remove(v, &["serverContent", "turnComplete"]);
            let reason = take(v, &["serverContent", "turnCompleteReason"], string, text);
            events.push(Output::ResponseDone {
                status: reason.map_or(Status::Completed, status),
                native: Native::default(),
            });
            state.open = false;
        } else if at(v, &["serverContent", "turnComplete"]).is_some() {
            self.ended = false;
        }
        starts
    }
}

/// The provider's messages, and its Close explained: one after its
/// `goAway` is the end of the session it announced, not a failure.
impl Decoder<Output> for Provider {
    fn decode(&mut self, raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
        self.read(raw, out)
    }

    fn end(&mut self, end: Result<(), Fault>, _: &mut Vec<Output>) -> Result<(), Fault> {
        match end {
            Err(closed) if self.going_away && closed.get::<ProviderClose>().is_some() => {
                let ended = Fault::upstream(
                    "the provider ended the session at the time limit it announced",
                )
                .with(ErrorCode("session_limit".into()))
                .with(CloseCode(1001));
                Err(crate::session::carry(ended, &closed))
            }
            end => end,
        }
    }
}

/// Keep `rest`, what a message says beyond its events, on `event`.
fn keep(event: &mut Output, rest: Option<&Map<String, Value>>) {
    let Some(rest) = rest else {
        return;
    };
    let native = match event {
        Output::Opened(s) | Output::Updated(s) => &mut s.native,
        Output::SpeechStarted { native, .. }
        | Output::SpeechStopped { native, .. }
        | Output::InputTranscript { native, .. }
        | Output::ResponseStart { native, .. }
        | Output::Audio { native, .. }
        | Output::Text { native, .. }
        | Output::Transcript { native, .. }
        | Output::ToolCall { native, .. }
        | Output::ResponseDone { native, .. }
        | Output::Error { native, .. } => native,
        _ => return,
    };
    let mut all = Value::Object(native.fields::<Key>().clone());
    merge(&mut all, rest);
    *native = Native::json::<Key>(all);
}

/// A part of the model's turn: its text, or its audio as PCM at the rate
/// its type declares; `None` for any other.
fn part(p: &Value) -> Option<Output> {
    let (field, value) = match p.as_object()? {
        fields if fields.len() == 1 => fields.iter().next()?,
        _ => return None,
    };
    match field.as_str() {
        "text" => Some(Output::Text {
            text: value.as_str()?.to_owned(),
            native: Native::default(),
        }),
        "inlineData" if value.as_object()?.len() == 2 => {
            let rate = value["mimeType"]
                .as_str()?
                .strip_prefix("audio/pcm;rate=")?;
            Some(Output::Audio {
                audio: Audio {
                    data: json::unbase64(&value["data"])?,
                    format: AudioFormat::pcm16(rate.parse().ok()?),
                },
                native: Native::default(),
            })
        }
        _ => None,
    }
}

/// A function call: its arguments as JSON text, its other fields kept.
fn call(c: &Value) -> Option<Output> {
    let mut rest = c.as_object()?.clone();
    let id = rest.shift_remove("id")?.as_str()?.to_owned();
    let name = rest.shift_remove("name")?.as_str()?.to_owned();
    let arguments = match rest.shift_remove("args") {
        Some(args @ Value::Object(_)) => args.to_string(),
        None => "{}".into(),
        Some(_) => return None,
    };
    Some(Output::ToolCall {
        id,
        name,
        arguments,
        native: Native::json::<Key>(Value::Object(rest)),
    })
}

/// Milliseconds of a duration as the Live API writes one, such as
/// `"0.760s"` or `"8s"`.
fn millis(v: &Value) -> Option<u64> {
    let seconds = v.as_str()?.strip_suffix('s')?;
    let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    let fraction = format!("{fraction:0<3}");
    Some(whole.parse::<u64>().ok()? * 1_000 + fraction.get(..3)?.parse::<u64>().ok()?)
}

/// A duration of `ms` as the Live API writes one.
fn offset(ms: &u64) -> Option<Value> {
    Some(
        match ms % 1_000 {
            0 => format!("{}s", ms / 1_000),
            rest => format!("{}.{rest:03}s", ms / 1_000),
        }
        .into(),
    )
}

/// How a turn ended, by the reason the Live API gives.
fn status(reason: String) -> Status {
    match reason.as_str() {
        "MALFORMED_FUNCTION_CALL" => Status::Failed,
        _ => Status::Native {
            native: Native::json::<Key>(reason),
            fallback: Box::new(Status::Filtered),
        },
    }
}

/// The reason the Live API gives for `status`, if any.
fn reason(status: &Status) -> Option<&str> {
    match status {
        Status::Failed => Some("MALFORMED_FUNCTION_CALL"),
        Status::Native { native, fallback } => {
            (native.value::<Key>().and_then(Value::as_str)).or_else(|| self::reason(fallback))
        }
        _ => None,
    }
}

/// The usage `v` reports, its counts above zero taken; the rest of its
/// `usageMetadata` stays, if empty, as the message's.
fn usage(v: &mut Value, search_grounded: bool) -> Option<Usage> {
    let metadata = v.get_mut("usageMetadata")?.as_object_mut()?;
    let mut taken = |key: &str| match metadata.get(key).and_then(count) {
        Some(n) => {
            metadata.shift_remove(key);
            n
        }
        None => 0,
    };
    let (prompt, response) = (taken("promptTokenCount"), taken("responseTokenCount"));
    let thoughts = taken("thoughtsTokenCount");
    let mut used = Usage::default();
    used.tokens.cached_input_tokens = taken("cachedContentTokenCount");
    let tool_use = metadata
        .get("toolUsePromptTokenCount")
        .and_then(Value::as_u64);
    used.tokens.input_tokens = prompt
        + if search_grounded {
            0
        } else {
            tool_use.unwrap_or(0)
        };
    used.tokens.output_tokens = response + thoughts;
    used.tokens.reasoning_tokens = thoughts;
    used.input_audio_tokens = audio(metadata.get_mut("promptTokensDetails"));
    used.output_audio_tokens = audio(metadata.get_mut("responseTokensDetails"));
    Some(used)
}

/// Whether `metadata` describes Google Search or Maps grounding.
fn has_search_grounding(metadata: &Value) -> bool {
    metadata["webSearchQueries"]
        .as_array()
        .is_some_and(|queries| !queries.is_empty())
        || metadata["groundingChunks"]
            .as_array()
            .is_some_and(|chunks| chunks.iter().any(|chunk| chunk["maps"].is_object()))
}

/// Whether Gemini's grounding metadata describes Google Search or Maps.
fn search_grounded(v: &Value) -> bool {
    has_search_grounding(&v["groundingMetadata"])
        || has_search_grounding(&v["serverContent"]["groundingMetadata"])
}

/// The count of the `AUDIO` entry of `details`, taken.
fn audio(details: Option<&mut Value>) -> u64 {
    let entries = details.and_then(Value::as_array_mut).into_iter().flatten();
    for entry in entries.filter(|e| e["modality"] == "AUDIO") {
        if let (Some(n), Some(fields)) = (
            entry.get("tokenCount").and_then(count),
            entry.as_object_mut(),
        ) {
            fields.shift_remove("tokenCount");
            return n;
        }
    }
    0
}

/// Write `used` in `v`'s `usageMetadata`: each count above zero, over what
/// the message kept.
fn put_usage(v: &mut Value, used: &Usage, search_grounded: bool) {
    let at = |key| ["usageMetadata", key];
    let tool_use = v["usageMetadata"]["toolUsePromptTokenCount"]
        .as_u64()
        .unwrap_or(0);
    let tokens = &used.tokens;
    let counts = [
        (
            "promptTokenCount",
            tokens
                .input_tokens
                .saturating_sub(if search_grounded { 0 } else { tool_use }),
        ),
        (
            "responseTokenCount",
            tokens.output_tokens.saturating_sub(tokens.reasoning_tokens),
        ),
        ("thoughtsTokenCount", tokens.reasoning_tokens),
        ("cachedContentTokenCount", tokens.cached_input_tokens),
    ];
    for (key, n) in counts.into_iter().filter(|(_, n)| *n > 0) {
        set(v, &at(key), n.into());
    }
    let details = [
        ("promptTokensDetails", used.input_audio_tokens),
        ("responseTokensDetails", used.output_audio_tokens),
    ];
    for (key, n) in details.into_iter().filter(|(_, n)| *n > 0) {
        let entries = &mut v["usageMetadata"][key];
        if !entries.is_array() {
            *entries = json!([]);
        }
        let Some(entries) = entries.as_array_mut() else {
            continue;
        };
        match entries.iter_mut().find(|e| e["modality"] == "AUDIO") {
            Some(entry) => entry["tokenCount"] = n.into(),
            None => entries.push(json!({"modality": "AUDIO", "tokenCount": n})),
        }
    }
}

/// The events written to the client. Another format's natives are
/// dropped, but its MCP events, which only a session of MCP tools has,
/// refused; a whole transcript of the user's turn is written only if no
/// part of it was.
#[derive(Debug)]
pub(super) struct Client {
    /// Whether its setup's completion was written.
    setup: bool,
    /// Usage held for the next message.
    usage: Option<Usage>,
    /// The response's calls, written together at its end.
    calls: Vec<Value>,
    /// Whether the response's interruption was written.
    interrupted: bool,
    /// Whether the response began in another format, whose end the Live
    /// API's own turn's end does not follow.
    foreign: bool,
    /// Whether part of the user's turn's transcript was written.
    heard: bool,
    /// Whether a response is being written, which its reader reads.
    answering: Answering,
    /// Whether the current response used Google Search or Maps grounding.
    search_grounded: bool,
    /// The model's audio as 24 kHz PCM.
    convert: Convert,
}

impl Client {
    pub(super) fn new(answering: Answering) -> Self {
        Self {
            setup: false,
            usage: None,
            calls: Vec::new(),
            interrupted: false,
            foreign: false,
            heard: false,
            answering,
            search_grounded: false,
            convert: Convert::default(),
        }
    }

    pub(super) fn write(&mut self, event: &Output, out: &mut Vec<Bytes>) -> Result<(), Fault> {
        let Some(event) = foreign::strip::<Key>(event) else {
            return Ok(());
        };
        match &event {
            // A response's audio starts afresh: none the last one's
            // resampler held spills into it.
            Output::ResponseStart { .. } => {
                self.answering.store(true, Ordering::Relaxed);
                self.convert = Convert::default();
            }
            Output::ResponseDone { .. } => self.answering.store(false, Ordering::Relaxed),
            _ => {}
        }
        json::frames(self.encode(&event)?, out)
    }

    fn encode(&mut self, event: &Output) -> Result<Vec<Value>, Fault> {
        let refuse = |what: &str| untranslatable_output(NAME, what);
        let interrupted = json!({"serverContent": {"interrupted": true}});
        let content = |field: &str, value: Value| json!({"serverContent": {field: value}});
        let (v, native) = match event {
            Output::Opened(_) => return Ok(Vec::new()),
            Output::Updated(s) if !std::mem::replace(&mut self.setup, true) => {
                (json!({"setupComplete": {}}), &s.native)
            }
            Output::Updated(_) => return Ok(Vec::new()),
            Output::SpeechStarted { at_ms, native } if says(native, "voiceActivity") => {
                (activity("ACTIVITY_START", at_ms), native)
            }
            // Speech interrupts a response being written; else it is
            // written only as the Live API said it, if it did.
            Output::SpeechStarted { native, .. } if self.answering.load(Ordering::Relaxed) => {
                self.interrupted = true;
                (interrupted, native)
            }
            Output::SpeechStarted { native, .. } if native.fields::<Key>().is_empty() => {
                return Ok(Vec::new());
            }
            Output::SpeechStarted { native, .. } => (json!({}), native),
            Output::SpeechStopped { at_ms, native } => (activity("ACTIVITY_END", at_ms), native),
            Output::InputTranscript { complete: true, .. } if std::mem::take(&mut self.heard) => {
                return Ok(Vec::new());
            }
            Output::InputTranscript {
                text,
                complete,
                native,
            } => {
                self.heard = !complete;
                (content("inputTranscription", json!({"text": text})), native)
            }
            Output::ResponseStart { native, .. } => {
                self.interrupted = false;
                self.foreign = native.value::<Key>().is_none();
                return Ok(Vec::new());
            }
            Output::Audio { audio, native } => {
                // The Live API's audio is always 24 kHz PCM.
                let pcm = AudioFormat::pcm16(24_000);
                let converted = self.convert.to(audio, pcm);
                let converted = converted.ok_or_else(|| refuse("audio of this format"))?;
                let mime = format!("audio/pcm;rate={}", pcm.rate);
                let data = json!({"mimeType": mime, "data": json::base64(&converted)});
                (
                    content("modelTurn", json!({"parts": [{"inlineData": data}]})),
                    native,
                )
            }
            Output::Text { text, native } => (
                content("modelTurn", json!({"parts": [{"text": text}]})),
                native,
            ),
            Output::Transcript { native, .. } if native.get::<InModelTurn>().is_some() => {
                return Ok(Vec::new());
            }
            Output::Transcript { text, native } => (
                content("outputTranscription", json!({"text": text})),
                native,
            ),
            Output::ToolCall {
                id,
                name,
                arguments,
                native,
            } => {
                let args: Value = serde_json::from_str(arguments)
                    .ok()
                    .filter(Value::is_object)
                    .ok_or_else(|| {
                        Fault::upstream("a tool call's arguments are not a JSON object")
                    })?;
                let mut call = json!({"id": id, "name": name, "args": args});
                merge(&mut call, native.fields::<Key>());
                self.calls.push(call);
                return Ok(Vec::new());
            }
            Output::Usage(used) => {
                *self.usage.get_or_insert_default() += used;
                return Ok(Vec::new());
            }
            // The Live API bills by token: a duration has no place in it.
            Output::Duration(_) => return Ok(Vec::new()),
            // The Live API ends a turn of calls, or one interrupted, with
            // its turn's end; a response of its own is followed by it.
            Output::ResponseDone { status, native } => {
                let interrupted_already = std::mem::take(&mut self.interrupted);
                let turn_complete = content("turnComplete", true.into());
                let (v, then) = match (std::mem::take(&mut self.calls), status) {
                    (calls, _) if !calls.is_empty() => {
                        (json!({"toolCall": {"functionCalls": calls}}), true)
                    }
                    (_, Status::Interrupted) if interrupted_already && self.foreign => {
                        (turn_complete, false)
                    }
                    (_, Status::Interrupted) if interrupted_already => {
                        self.search_grounded = false;
                        return Ok(Vec::new());
                    }
                    (_, Status::Interrupted) => (interrupted, true),
                    (_, status) => {
                        let mut v = turn_complete;
                        if let Some(reason) = reason(status) {
                            v["serverContent"]["turnCompleteReason"] = reason.into();
                        }
                        (v, false)
                    }
                };
                let mut v = v;
                merge(&mut v, native.fields::<Key>());
                self.search_grounded |= search_grounded(&v);
                let mut messages = vec![v];
                if then && self.foreign {
                    messages.push(content("turnComplete", true.into()));
                }
                if let (Some(used), Some(last)) = (self.usage.take(), messages.last_mut()) {
                    put_usage(last, &used, self.search_grounded);
                }
                self.search_grounded = false;
                return Ok(messages);
            }
            Output::Error { cause, message, .. } => {
                // A Live API client knows a refusal only as its session's
                // close; a cancel that found nothing changed nothing.
                return match cause {
                    Cause::NothingToCancel => Ok(Vec::new()),
                    Cause::Invalid => {
                        Err(Fault::bad_request(message.clone()).with(CloseCode(1007)))
                    }
                    _ => Err(Fault::upstream(message.clone())),
                };
            }
            Output::Native(native) => match native.value::<Key>() {
                Some(value) => (value.clone(), native),
                None => return Err(refuse("another format's event")),
            },
            _ => return Err(refuse("another format's event")),
        };
        let mut v = v;
        merge(&mut v, native.fields::<Key>());
        self.search_grounded |= search_grounded(&v);
        if let Some(used) = self.usage.take() {
            put_usage(&mut v, &used, self.search_grounded);
        }
        if v["serverContent"]["turnComplete"] == true
            || v["serverContent"]["interrupted"] == true
            || v["serverContent"]["generationComplete"] == true
        {
            self.search_grounded = false;
        }
        Ok(vec![v])
    }
}

/// A `voiceActivity` message of `kind`, at `at_ms` into the user's audio.
fn activity(kind: &str, at_ms: &Option<u64>) -> Value {
    let mut v = json!({"voiceActivity": {"type": kind}});
    if let Some(ms) = at_ms.as_ref().and_then(offset) {
        v["voiceActivity"]["audioOffset"] = ms;
    }
    v
}

/// Whether `native` is this format's and holds `key`.
fn says(native: &Native, key: &str) -> bool {
    native.fields::<Key>().contains_key(key)
}
