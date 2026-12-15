//! Events as Responses, whole or streamed: the encoders.

use super::decode::SEALED;
use super::request::split;
use super::{RESPONSE_FIELDS, USAGE, USAGE_FIELDS, response_body, status_of};
use crate::Schema;
use crate::responses::OpenAiResponses;
use crate::schema::{
    GATEWAY_SERVER, Gate, Own, check_usage, fits, is_gateway_step, merge_fields, merge_into,
    unix_now, unwritable_content,
};
use respan_gateway_conversation::{
    Assembled, AssembledItem, Block, Delta, Finish, Output, Start, Usage,
};
use respan_gateway_core::Fault;
use respan_gateway_http::bytes::{Bytes, BytesMut};
use respan_gateway_http::{Encoder, raw::RawReply};
use respan_gateway_sse::event;
use serde_json::{Map, Value, json};

// ------------------------------------------------------------------- items

/// The id of the item numbered `index` of response `id`: `prefix_` and the
/// response's own.
fn item_id(prefix: &str, id: &str, index: usize) -> String {
    let tail = id.strip_prefix("resp_").unwrap_or(id);
    format!("{prefix}_{tail}_{index}")
}

fn output_text(text: &str, annotations: &[Value]) -> Value {
    json!({ "type": "output_text", "text": text, "annotations": annotations })
}

fn summary(text: &str) -> Value {
    match text.is_empty() {
        true => json!([]),
        false => json!([{ "type": "summary_text", "text": text }]),
    }
}

/// An item of block `kind`, saying `text` (a message's text, a call's
/// arguments or a reasoning's summary) as it is at `status`, with the
/// `fields` its provider gave it.
fn item_of(
    kind: &Block,
    id: &str,
    status: &str,
    text: &str,
    annotations: &[Value],
    fields: &Map<String, Value>,
) -> Result<Value, Fault> {
    let mut item = match kind {
        Block::Text => json!({
            "id": id, "type": "message", "status": status, "role": "assistant",
            "content": match status {
                "in_progress" => json!([]),
                _ => json!([output_text(text, annotations)]),
            },
        }),
        Block::ToolCall { id: call, name } => {
            let arguments = match (text.is_empty(), status) {
                (true, "completed") => "{}",
                _ => text,
            };
            json!({
                "id": id, "type": "function_call", "status": status,
                "arguments": arguments, "call_id": call, "name": name,
            })
        }
        Block::Reasoning => json!({
            "id": id, "type": "reasoning",
            "summary": match status {
                "in_progress" => json!([]),
                _ => summary(text),
            },
        }),
        _ => return Err(unwritable_content()),
    };
    let skip_status = status == "in_progress";
    let fields: Map<String, Value> = fields
        .iter()
        .filter(|(k, _)| !(skip_status && *k == "status"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    merge_fields(&mut item, &fields);
    Ok(item)
}

/// A call the gateway ran, as an `mcp_call` item of its server
/// ([`GATEWAY_SERVER`]) named by the call's id: its `arguments`, and once it
/// came, its `answer`, the result's text and whether the call failed, which
/// is its `error`, as a tool's execution error. `answered` says whether the
/// result is to come: a call left without one is `incomplete`.
fn ran_item(
    (id, name): (&str, &str),
    arguments: &str,
    answer: Option<(&str, bool)>,
    answered: bool,
) -> Value {
    let (status, output, error) = match (answer, answered) {
        (Some((text, false)), _) => ("completed", text.into(), Value::Null),
        (Some((text, true)), _) => ("failed", Value::Null, failure(text)),
        (None, false) => ("in_progress", Value::Null, Value::Null),
        (None, true) => ("incomplete", Value::Null, Value::Null),
    };
    json!({
        "id": id, "type": "mcp_call", "status": status, "server_label": GATEWAY_SERVER,
        "name": name, "arguments": arguments, "output": output, "error": error,
    })
}

/// What a call that failed says, as an `mcp_call`'s `error`: a tool's
/// execution error, its content the text the model read.
fn failure(text: &str) -> Value {
    let content = json!([{ "type": "text", "text": text }]);
    json!({ "type": "mcp_tool_execution_error", "content": content })
}

/// The fields of a native of `kind` that carries only `fields`.
fn fields_only<'a>(raw: &'a Value, kind: &str) -> Option<&'a Map<String, Value>> {
    (raw["type"] == kind).then_some(())?;
    raw["fields"].as_object()
}

// --------------------------------------------------------------- namespaces

/// Writes the events as `inner` does, but a call of a function tool of a
/// namespace in the client's `tools`, which the kind names by the two
/// joined, by its own name and with its namespace.
pub(super) struct Namespaced {
    inner: Box<dyn Encoder<Output>>,
    tools: Value,
    /// Blocks that already received a `namespace` from the provider's format.
    named: Vec<u32>,
}

impl Namespaced {
    /// `inner`, as one of these if the client's request `body` has a
    /// namespace among its tools.
    pub(super) fn wrap(inner: Box<dyn Encoder<Output>>, body: &[u8]) -> Box<dyn Encoder<Output>> {
        #[derive(serde::Deserialize)]
        struct Tools {
            #[serde(default)]
            tools: Value,
        }
        let tools = serde_json::from_slice::<Tools>(body).map_or(Value::Null, |b| b.tools);
        let namespace = |t: &Value| t["type"] == "namespace";
        match tools.as_array().is_some_and(|t| t.iter().any(namespace)) {
            true => Box::new(Self {
                inner,
                tools,
                named: Vec::new(),
            }),
            false => inner,
        }
    }
}

impl Encoder<Output> for Namespaced {
    fn start(&mut self, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        self.inner.start(frames)
    }

    fn encode(&mut self, reply: &Output, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        if let Output::BlockFields { block, native } = reply {
            if OpenAiResponses::fields(native).contains_key("namespace")
                && !self.named.contains(block)
            {
                self.named.push(*block);
            }
            return self.inner.encode(reply, frames);
        }
        let Output::BlockStart {
            block,
            kind: Block::ToolCall { id, name },
        } = reply
        else {
            return self.inner.encode(reply, frames);
        };
        if self.named.contains(block) {
            return self.inner.encode(reply, frames);
        }
        let Some((namespace, own)) = split(&self.tools, name) else {
            return self.inner.encode(reply, frames);
        };
        let fields = Map::from_iter([("namespace".into(), namespace.into())]);
        let kind = Block::ToolCall {
            id: id.clone(),
            name: own.into(),
        };
        self.inner.encode(
            &Output::block_fields(*block, OpenAiResponses::native(fields)),
            frames,
        )?;
        self.inner
            .encode(&Output::block_start(*block, kind), frames)
    }

    fn end(&mut self, end: Result<(), Fault>, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        self.inner.end(end, frames)
    }
}

// ------------------------------------------------------------------- whole

/// The events collected, as one response body.
pub(super) fn whole(whole: &Assembled) -> Result<Value, Fault> {
    check_usage(&whole.usage, USAGE)?;
    let mut fields: Vec<(u32, Map<String, Value>)> = Vec::new();
    let mut annotations: Vec<(u32, Value)> = Vec::new();
    let (mut usage_more, mut changed) = (Map::new(), Map::new());
    for item in whole.items() {
        match item {
            AssembledItem::BlockFields { block, native }
                if OpenAiResponses::value(native).is_some() =>
            {
                fields.push((*block, OpenAiResponses::fields(native).clone()));
            }
            AssembledItem::BlockNative { block, native } => {
                annotations.extend(OpenAiResponses::value(native).map(|v| (*block, v.clone())));
            }
            AssembledItem::Native(n) => {
                let raw = OpenAiResponses::value(n).unwrap_or_default();
                if let Some(more) = fields_only(raw, USAGE_FIELDS) {
                    merge_into(&mut usage_more, more);
                } else if let Some(more) = fields_only(raw, RESPONSE_FIELDS) {
                    merge_into(&mut changed, more);
                }
            }
            _ => {}
        }
    }
    let id = whole
        .start
        .as_ref()
        .map(|s| s.id.as_str())
        .unwrap_or_default();
    let mut output: Vec<Value> = Vec::new();
    for item in whole.items() {
        match item {
            // A call the gateway ran is one item with its result.
            AssembledItem::Block(part) if is_gateway_step(&part.kind) => {
                if let Block::GatewayCall { id, name } = &part.kind {
                    let answer = whole.blocks().find_map(|b| match &b.kind {
                        Block::ToolResult { id: of, is_error } if of == id => {
                            Some((b.text.as_str(), *is_error))
                        }
                        _ => None,
                    });
                    let arguments = if part.text.is_empty() {
                        "{}"
                    } else {
                        &part.text
                    };
                    output.push(ran_item((id, name), arguments, answer, true));
                }
            }
            AssembledItem::Block(part) => {
                let prefix = match part.kind {
                    Block::Text => "msg",
                    Block::ToolCall { .. } => "fc",
                    _ => "rs",
                };
                let mine = |(b, _): &&(u32, Map<String, Value>)| *b == part.block;
                let mut more = Map::new();
                fields
                    .iter()
                    .filter(mine)
                    .for_each(|(_, f)| merge_into(&mut more, f));
                if let (Block::Reasoning, Some(s)) = (&part.kind, whole.signature(part.block)) {
                    more.insert(SEALED.into(), s.into());
                }
                let cites: Vec<Value> = annotations
                    .iter()
                    .filter(|(b, _)| *b == part.block)
                    .map(|(_, a)| a.clone())
                    .collect();
                let fallback = item_id(prefix, id, output.len());
                let item_id = more.get("id").and_then(Value::as_str).unwrap_or(&fallback);
                let item_id = item_id.to_owned();
                output.push(item_of(
                    &part.kind,
                    &item_id,
                    "completed",
                    &part.text,
                    &cites,
                    &more,
                )?);
            }
            // WARN: Responses signs only reasoning, and has no form for reasoning withheld; another signature is dropped here, silently.
            AssembledItem::Signature { .. } => {}
            AssembledItem::Native(n) if OpenAiResponses::value(n).is_some() => {
                let raw = OpenAiResponses::value(n).unwrap_or_default();
                match raw["type"].as_str() {
                    Some("response.output_item.done") => output.push(raw["item"].clone()),
                    // The rest of an item is in its done event, or in a block.
                    Some(t) if t.starts_with("response.") => {}
                    Some(USAGE_FIELDS | RESPONSE_FIELDS) => {}
                    _ => return Err(unwritable_content()),
                }
            }
            // Another format's: only a client of that format could read it.
            _ => {}
        }
    }
    let finish = whole.finish.as_ref().unwrap_or(&Finish::Stop);
    let (status, reason) = status_of(finish)?;
    let body = response_body(
        whole.start.as_ref(),
        unix_now(),
        status,
        reason.as_deref(),
        output,
        Some((&whole.usage, &usage_more)),
        &changed,
    );
    Ok(body.into())
}

// ------------------------------------------------------------------ stream

/// Writes events as Responses' stream: the response's `created` and
/// `in_progress` at the first need, each item's events, and at the end the
/// terminal event with the response whole.
///
/// Items are written one at a time, as Responses does: a block that opens
/// while another is open waits, with its deltas, until that one ends. A call
/// the gateway ran and its result are one `mcp_call` item, which ends with
/// its result.
#[derive(Debug, Default)]
pub(super) struct Events {
    start: Option<Start>,
    began: bool,
    created: u64,
    seq: u64,
    usage: Usage,
    usage_more: Map<String, Value>,
    changed: Map<String, Value>,
    finish: Option<Finish>,
    blocks: Vec<Slot>,
    /// The block open on the wire.
    current: Option<u32>,
    /// The blocks waiting to open, in order.
    waiting: Vec<u32>,
    /// The `output_index` the next item takes.
    next: u32,
    /// The fields of blocks that have not opened, by block.
    fields: Vec<(u32, Map<String, Value>)>,
    /// The items that are done, by `output_index`.
    done: Vec<(u32, Value)>,
    /// The `output_index` a provider's item took here.
    foreign: Vec<(u64, u32)>,
    gate: Gate,
}

/// A block, by number, as the stream has it so far.
#[derive(Debug)]
struct Slot {
    block: u32,
    kind: Block,
    /// Its `output_index` once it is open on the wire.
    index: Option<u32>,
    item_id: String,
    fields: Map<String, Value>,
    /// What came for it while it waited.
    held: Option<Delta>,
    /// Its text, arguments or reasoning so far.
    text: String,
    annotations: Vec<Value>,
    /// Whether its reasoning summary part has begun.
    summary: bool,
    ended: bool,
    /// A call the gateway ran: its result, once it opened.
    answer: Option<Answer>,
}

impl Slot {
    /// Whether its item is whole: it ended, and a call the gateway ran has
    /// its result.
    fn is_whole(&self) -> bool {
        let ran = matches!(self.kind, Block::GatewayCall { .. });
        self.ended && (!ran || self.answer.as_ref().is_some_and(|a| a.ended))
    }
}

/// The result of a call the gateway ran, as it comes.
#[derive(Debug)]
struct Answer {
    /// Its block; `None` for one the stream ended without.
    block: Option<u32>,
    is_error: bool,
    text: String,
    ended: bool,
}

impl Events {
    fn emit(&mut self, out: &mut BytesMut, mut v: Value) {
        v["sequence_number"] = self.seq.into();
        self.seq += 1;
        out.extend_from_slice(event(v["type"].as_str(), &v).as_bytes());
    }

    fn response(&self, status: &str, reason: Option<&str>, done: bool) -> Value {
        let output = match done {
            true => {
                let mut items = self.done.clone();
                items.sort_by_key(|(i, _)| *i);
                items.into_iter().map(|(_, item)| item).collect()
            }
            false => Vec::new(),
        };
        let usage = done.then_some((&self.usage, &self.usage_more));
        let now = if done { unix_now() } else { self.created };
        let mut body = response_body(
            self.start.as_ref(),
            self.created,
            status,
            reason,
            output,
            usage,
            &self.changed,
        );
        if done {
            body.insert("completed_at".into(), now.into());
        }
        body.into()
    }

    /// Writes `response.created` and `response.in_progress` once.
    fn begin(&mut self, out: &mut BytesMut) {
        if std::mem::replace(&mut self.began, true) {
            return;
        }
        self.created = unix_now();
        let response = self.response("in_progress", None, false);
        self.emit(
            out,
            json!({ "type": "response.created", "response": response }),
        );
        self.emit(
            out,
            json!({ "type": "response.in_progress", "response": response }),
        );
    }

    fn response_id(&self) -> &str {
        self.start
            .as_ref()
            .map(|s| s.id.as_str())
            .unwrap_or_default()
    }

    fn find(&mut self, block: u32) -> Result<&mut Slot, Fault> {
        let found = self.blocks.iter_mut().find(|b| b.block == block);
        found.ok_or_else(unwritable_content)
    }

    /// Opens a block on the wire, with what it held while it waited.
    fn open_wire(&mut self, block: u32, out: &mut BytesMut) -> Result<(), Fault> {
        let index = self.next;
        self.next += 1;
        let prefix = match self.find(block)?.kind {
            Block::Text => "msg",
            Block::ToolCall { .. } => "fc",
            _ => "rs",
        };
        let fallback = item_id(prefix, self.response_id(), index as usize);
        let slot = self.find(block)?;
        slot.index = Some(index);
        slot.item_id = match (&slot.kind, slot.fields.get("id").and_then(Value::as_str)) {
            // A call the gateway ran is named by its id, which its result names.
            (Block::GatewayCall { id, .. }, _) => id.clone(),
            (_, Some(id)) => id.to_owned(),
            (_, None) => fallback,
        };
        let item = match &slot.kind {
            Block::GatewayCall { id, name } => ran_item((id, name), "", None, false),
            kind => item_of(kind, &slot.item_id, "in_progress", "", &[], &slot.fields)?,
        };
        let (id, held, is_text) = (
            slot.item_id.clone(),
            slot.held.take(),
            slot.kind == Block::Text,
        );
        self.emit(
            out,
            json!({ "type": "response.output_item.added", "output_index": index, "item": item }),
        );
        if is_text {
            let part = output_text("", &[]);
            self.emit(
                out,
                json!({
                    "type": "response.content_part.added", "item_id": id,
                    "output_index": index, "content_index": 0, "part": part,
                }),
            );
        }
        if let Some(held) = held {
            self.write_delta(block, &held, out)?;
        }
        Ok(())
    }

    /// Writes a delta of a block that is open on the wire.
    fn write_delta(&mut self, block: u32, part: &Delta, out: &mut BytesMut) -> Result<(), Fault> {
        let text = part.as_str();
        if text.is_empty() {
            return Ok(());
        }
        let slot = self.find(block)?;
        let (id, index) = (slot.item_id.clone(), slot.index);
        let ran = matches!(slot.kind, Block::GatewayCall { .. });
        slot.text.push_str(text);
        let begin_summary = matches!(part, Delta::Reasoning(_)) && !slot.summary;
        slot.summary |= begin_summary;
        let mut events = Vec::new();
        match part {
            Delta::Text(_) => events.push(json!({
                "type": "response.output_text.delta", "item_id": id, "output_index": index,
                "content_index": 0, "delta": text, "logprobs": [],
            })),
            Delta::Arguments(_) if ran => events.push(json!({
                "type": "response.mcp_call_arguments.delta", "item_id": id,
                "output_index": index, "delta": text,
            })),
            Delta::Arguments(_) => events.push(json!({
                "type": "response.function_call_arguments.delta", "item_id": id,
                "output_index": index, "delta": text,
            })),
            Delta::Reasoning(_) => {
                if begin_summary {
                    events.push(json!({
                        "type": "response.reasoning_summary_part.added", "item_id": id,
                        "output_index": index, "summary_index": 0,
                        "part": { "type": "summary_text", "text": "" },
                    }));
                }
                events.push(json!({
                    "type": "response.reasoning_summary_text.delta", "item_id": id,
                    "output_index": index, "summary_index": 0, "delta": text,
                }));
            }
            _ => return Err(unwritable_content()),
        }
        events.into_iter().for_each(|e| self.emit(out, e));
        Ok(())
    }

    /// Ends a block that is open on the wire.
    fn close_wire(&mut self, block: u32, out: &mut BytesMut) -> Result<(), Fault> {
        let slot = self.find(block)?;
        let (id, index, text) = (slot.item_id.clone(), slot.index, slot.text.clone());
        if let Block::GatewayCall { id: call, name } = &slot.kind {
            let answer = (slot.answer.as_ref())
                .filter(|a| a.block.is_some())
                .map(|a| (a.text.as_str(), a.is_error));
            let arguments = if text.is_empty() { "{}" } else { text.as_str() };
            let item = ran_item((call, name), arguments, answer, true);
            let kind = match answer {
                Some((_, false)) => "response.mcp_call.completed",
                _ => "response.mcp_call.failed",
            };
            let ended = json!({ "type": kind, "item_id": id, "output_index": index });
            self.emit(out, ended);
            let done =
                json!({ "type": "response.output_item.done", "output_index": index, "item": item });
            self.emit(out, done);
            if let Some(index) = index {
                self.done.push((index, item));
            }
            return Ok(());
        }
        let item = item_of(
            &slot.kind,
            &id,
            "completed",
            &text,
            &slot.annotations,
            &slot.fields,
        )?;
        let mut events = Vec::new();
        match &slot.kind {
            Block::Text => {
                let part = output_text(&text, &slot.annotations);
                events.push(json!({
                    "type": "response.output_text.done", "item_id": id, "output_index": index,
                    "content_index": 0, "text": text, "logprobs": [],
                }));
                events.push(json!({
                    "type": "response.content_part.done", "item_id": id,
                    "output_index": index, "content_index": 0, "part": part,
                }));
            }
            Block::ToolCall { name, .. } => {
                let arguments = if text.is_empty() { "{}" } else { text.as_str() };
                events.push(json!({
                    "type": "response.function_call_arguments.done", "item_id": id,
                    "name": name, "output_index": index, "arguments": arguments,
                }));
            }
            _ if slot.summary => {
                let part = json!({ "type": "summary_text", "text": text });
                events.push(json!({
                    "type": "response.reasoning_summary_text.done", "item_id": id,
                    "output_index": index, "summary_index": 0, "text": text,
                }));
                events.push(json!({
                    "type": "response.reasoning_summary_part.done", "item_id": id,
                    "output_index": index, "summary_index": 0, "part": part,
                }));
            }
            _ => {}
        }
        events.push(json!({
            "type": "response.output_item.done", "output_index": index, "item": item,
        }));
        events.into_iter().for_each(|e| self.emit(out, e));
        if let Some(index) = index {
            self.done.push((index, item));
        }
        Ok(())
    }

    /// Opens the waiting blocks, one after another, as far as each is whole.
    fn pump(&mut self, out: &mut BytesMut) -> Result<(), Fault> {
        while self.current.is_none() && !self.waiting.is_empty() {
            let block = self.waiting.remove(0);
            self.open_wire(block, out)?;
            let slot = self.find(block)?;
            if slot.ended && matches!(slot.kind, Block::GatewayCall { .. }) {
                self.called(block, out)?;
            }
            match self.find(block)?.is_whole() {
                true => self.close_wire(block, out)?,
                false => self.current = Some(block),
            }
        }
        Ok(())
    }

    /// Ends the item of `block` if it is the one open on the wire and whole,
    /// and opens those waiting.
    fn settle(&mut self, block: u32, out: &mut BytesMut) -> Result<(), Fault> {
        if self.current != Some(block) || !self.find(block)?.is_whole() {
            return Ok(());
        }
        self.close_wire(block, out)?;
        self.current = None;
        self.pump(out)
    }

    /// A call the gateway ran ended on the wire: its arguments are whole,
    /// and it runs until its result comes.
    fn called(&mut self, block: u32, out: &mut BytesMut) -> Result<(), Fault> {
        let slot = self.find(block)?;
        let (id, index) = (slot.item_id.clone(), slot.index);
        let arguments = match slot.text.is_empty() {
            true => "{}".to_owned(),
            false => slot.text.clone(),
        };
        self.emit(
            out,
            json!({
                "type": "response.mcp_call_arguments.done", "item_id": id,
                "output_index": index, "arguments": arguments,
            }),
        );
        self.emit(
            out,
            json!({
                "type": "response.mcp_call.in_progress", "item_id": id, "output_index": index,
            }),
        );
        Ok(())
    }

    /// The call the gateway ran whose result is block `block`.
    fn call_of(&self, block: u32) -> Option<u32> {
        let answers = |s: &&Slot| s.answer.as_ref().is_some_and(|a| a.block == Some(block));
        self.blocks.iter().find(answers).map(|s| s.block)
    }

    /// The result `block` of the call the gateway ran `id`, which joins that
    /// call's item.
    fn answer(&mut self, block: u32, id: &str, is_error: bool) -> Result<(), Fault> {
        if let Some(call) = self.call_of(block) {
            // A start repeated for a result that is open opens nothing more.
            let had = self.find(call)?.answer.as_ref();
            return match had.is_some_and(|a| a.is_error == is_error && !a.ended) {
                true => Ok(()),
                false => Err(unwritable_content()),
            };
        }
        let call = (self.blocks.iter_mut())
            .find(|s| matches!(&s.kind, Block::GatewayCall { id: of, .. } if of == id))
            .filter(|s| s.answer.is_none())
            .ok_or_else(unwritable_content)?;
        call.answer = Some(Answer {
            block: Some(block),
            is_error,
            text: String::new(),
            ended: false,
        });
        Ok(())
    }

    fn open(&mut self, block: u32, kind: &Block, out: &mut BytesMut) -> Result<(), Fault> {
        if let Block::ToolResult { id, is_error } = kind {
            return self.answer(block, id, *is_error);
        }
        if let Some(had) = self.blocks.iter().find(|b| b.block == block) {
            // A start repeated for a block that is open opens nothing more.
            return match had.kind == *kind && !had.ended {
                true => Ok(()),
                false => Err(unwritable_content()),
            };
        }
        self.begin(out);
        let fields = match self.fields.iter().position(|(b, _)| *b == block) {
            Some(at) => self.fields.remove(at).1,
            None => Map::new(),
        };
        self.blocks.push(Slot {
            block,
            kind: kind.clone(),
            index: None,
            item_id: String::new(),
            fields,
            held: None,
            text: String::new(),
            annotations: Vec::new(),
            summary: false,
            ended: false,
            answer: None,
        });
        self.waiting.push(block);
        self.pump(out)
    }

    fn say(&mut self, block: u32, part: &Delta, out: &mut BytesMut) -> Result<(), Fault> {
        if let Some(call) = self.call_of(block) {
            let answer = self.find(call)?.answer.as_mut().filter(|a| !a.ended);
            let (Some(answer), Delta::Result(text)) = (answer, part) else {
                return Err(unwritable_content());
            };
            answer.text.push_str(text);
            return Ok(());
        }
        let slot = self.find(block)?;
        if slot.ended || !fits(part, &slot.kind) {
            return Err(unwritable_content());
        }
        match (slot.index, part.as_str().is_empty()) {
            (_, true) => Ok(()),
            (Some(_), false) => self.write_delta(block, part, out),
            // The block is not open on the wire yet: keep what it says.
            (None, false) => {
                match &mut slot.held {
                    Some(held) => held.as_mut_string().push_str(part.as_str()),
                    None => slot.held = Some(part.clone()),
                }
                Ok(())
            }
        }
    }

    fn close(&mut self, block: u32, out: &mut BytesMut) -> Result<(), Fault> {
        if let Some(call) = self.call_of(block) {
            if let Some(answer) = self.find(call)?.answer.as_mut() {
                answer.ended = true;
            }
            return self.settle(call, out);
        }
        let slot = self.find(block)?;
        let ended = std::mem::replace(&mut slot.ended, true);
        if !ended && slot.index.is_some() && matches!(slot.kind, Block::GatewayCall { .. }) {
            self.called(block, out)?;
        }
        self.settle(block, out)
    }

    /// An annotation of a text block.
    fn annotate(
        &mut self,
        block: u32,
        annotation: &Value,
        out: &mut BytesMut,
    ) -> Result<(), Fault> {
        // WARN: an annotation of a block missing, ended or not text is dropped.
        let Some(slot) = self
            .find(block)
            .ok()
            .filter(|s| s.kind == Block::Text && !s.ended)
        else {
            return Ok(());
        };
        let n = slot.annotations.len();
        slot.annotations.push(annotation.clone());
        if let Some(index) = slot.index {
            let id = slot.item_id.clone();
            self.emit(
                out,
                json!({
                    "type": "response.output_text.annotation.added", "item_id": id,
                    "output_index": index, "content_index": 0, "annotation_index": n,
                    "annotation": annotation,
                }),
            );
        }
        Ok(())
    }

    /// An event of an item the kind has no form for, as it came, under the
    /// `output_index` the item has here.
    fn foreign(&mut self, raw: &Value, out: &mut BytesMut) {
        self.begin(out);
        let mut v = raw.clone();
        let Some(theirs) = raw["output_index"].as_u64() else {
            return self.emit(out, v);
        };
        let known = self
            .foreign
            .iter()
            .find(|(t, _)| *t == theirs)
            .map(|(_, o)| *o);
        let kind = raw["type"].as_str().unwrap_or_default();
        let ours = match known {
            Some(ours) => ours,
            None => {
                let ours = self.next;
                self.next += 1;
                self.foreign.push((theirs, ours));
                // A done event of an item never added, as a body's: add it.
                if kind == "response.output_item.done" {
                    let added = json!({
                        "type": "response.output_item.added", "output_index": ours,
                        "item": raw["item"],
                    });
                    self.emit(out, added);
                }
                ours
            }
        };
        v["output_index"] = ours.into();
        if kind == "response.output_item.done" {
            self.done.push((ours, raw["item"].clone()));
        }
        self.emit(out, v);
    }

    /// Ends every block, then writes the terminal event. A call the gateway
    /// ran ends with what its result said, if any came.
    fn terminate(&mut self, out: &mut BytesMut) -> Result<(), Fault> {
        self.begin(out);
        for slot in (self.blocks.iter_mut()).filter(|s| matches!(s.kind, Block::GatewayCall { .. }))
        {
            let answer = slot.answer.get_or_insert(Answer {
                block: None,
                is_error: false,
                text: String::new(),
                ended: true,
            });
            answer.ended = true;
        }
        let open: Vec<u32> = self.blocks.iter().map(|b| b.block).collect();
        for block in open {
            self.close(block, out)?;
        }
        let finish = self.finish.as_ref().unwrap_or(&Finish::Stop);
        let (status, reason) = status_of(finish)?;
        let response = self.response(status, reason.as_deref(), true);
        let kind = match status {
            "completed" => "response.completed",
            _ => "response.incomplete",
        };
        self.emit(out, json!({ "type": kind, "response": response }));
        Ok(())
    }

    fn write(&mut self, reply: &Output, out: &mut BytesMut) -> Result<(), Fault> {
        match reply {
            Output::Start(start) => _ = self.start.get_or_insert_with(|| start.clone()),
            Output::BlockStart { block, kind } => self.open(*block, kind, out)?,
            Output::Delta { block, delta } => self.say(*block, delta, out)?,
            Output::BlockEnd { block } => self.close(*block, out)?,
            Output::Usage(usage) => {
                self.usage += usage;
                check_usage(&self.usage, USAGE)?;
            }
            Output::Finish(finish) => {
                status_of(finish)?;
                self.finish = Some(finish.clone());
                self.begin(out);
            }
            // WARN: Responses signs only reasoning, and has no form for reasoning withheld; another signature is dropped here, silently.
            Output::Signature { block, data } => {
                let slot = self.blocks.iter_mut().find(|b| Some(b.block) == *block);
                if let Some(slot) = slot.filter(|s| s.kind == Block::Reasoning) {
                    slot.fields.insert(SEALED.into(), data.as_str().into());
                }
            }
            Output::BlockFields { block, native } if OpenAiResponses::value(native).is_some() => {
                // Fields of a block that is open join its item: they are the
                // done item's.
                let native = OpenAiResponses::fields(native);
                match self.blocks.iter_mut().find(|b| b.block == *block) {
                    Some(slot) => merge_into(&mut slot.fields, native),
                    None => self.fields.push((*block, native.clone())),
                }
            }
            Output::BlockNative { block, native } if OpenAiResponses::value(native).is_some() => {
                let raw = OpenAiResponses::value(native).unwrap_or_default();
                self.annotate(*block, raw, out)?;
            }
            Output::Native(n) if OpenAiResponses::value(n).is_some() => {
                let raw = OpenAiResponses::value(n).unwrap_or_default();
                if let Some(fields) = fields_only(raw, USAGE_FIELDS) {
                    merge_into(&mut self.usage_more, fields);
                } else if let Some(fields) = fields_only(raw, RESPONSE_FIELDS) {
                    merge_into(&mut self.changed, fields);
                } else if let Value::String(data) = raw {
                    // An event that could not be read, as it came.
                    out.extend_from_slice(event(None, data).as_bytes());
                } else {
                    self.foreign(raw, out);
                }
            }
            // Another format's: only a client of that format could read it.
            Output::BlockFields { .. } | Output::BlockNative { .. } | Output::Native(_) => {}
            _ => return Err(unwritable_content()),
        }
        Ok(())
    }

    fn write_end(&mut self, end: &Result<(), Fault>, out: &mut BytesMut) -> Result<(), Fault> {
        let Err(f) = end else {
            return self.terminate(out);
        };
        // What the provider finished before it broke off is kept.
        let is_finished = self.finish.is_some();
        if is_finished {
            self.terminate(out)?;
        }
        let raw = f
            .get::<RawReply>()
            .map(|r| String::from_utf8_lossy(r.0.body()).into_owned());
        let said = raw.and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let said = said.filter(|v| v["type"].is_string());
        let is_failed = said
            .as_ref()
            .is_some_and(|v| v["type"] == "response.failed");
        match said {
            Some(v) => {
                let name = v["type"].as_str().map(str::to_owned);
                out.extend_from_slice(event(name.as_deref(), &v).as_bytes());
            }
            None => {
                let v = json!({
                    "type": "error",
                    "code": f.code(),
                    "message": f.message(),
                    "param": null,
                });
                self.emit(out, v);
            }
        }
        // SDKs raise on `error` and stop reading; a client that reads only the
        // terminal event learns of the failure from this one. A stream has one.
        if !is_finished && !is_failed {
            self.fail(f, out);
        }
        Ok(())
    }

    /// Writes the terminal event of a response that failed.
    fn fail(&mut self, f: &Fault, out: &mut BytesMut) {
        if !self.began {
            self.created = unix_now();
        }
        let mut response = self.response("failed", None, false);
        response["error"] = json!({ "code": f.code(), "message": f.message() });
        self.emit(
            out,
            json!({ "type": "response.failed", "response": response }),
        );
    }
}

impl Events {
    pub(crate) fn encode_into(&mut self, reply: &Output, out: &mut BytesMut) -> Result<(), Fault> {
        let mut made = BytesMut::new();
        self.write(reply, &mut made)?;
        self.gate.pass(reply, &made, out);
        Ok(())
    }

    pub(crate) fn end_into(
        &mut self,
        end: &Result<(), Fault>,
        out: &mut BytesMut,
    ) -> Result<(), Fault> {
        if end.is_ok() {
            self.gate.release(out);
        }
        self.write_end(end, out)
    }
}

impl Encoder<Output> for Events {
    fn encode(&mut self, reply: &Output, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        crate::schema::frame(frames, |out| self.encode_into(reply, out))
    }

    fn end(&mut self, end: Result<(), Fault>, frames: &mut Vec<Bytes>) -> Result<(), Fault> {
        crate::schema::frame(frames, |out| self.end_into(&end, out))
    }
}
