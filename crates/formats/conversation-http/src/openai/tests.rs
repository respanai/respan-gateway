use super::*;
use crate::openai::OpenAiChat;
use crate::schema::tests::assert_same;
use crate::schema::{Own, Schema};
use respan_gateway_core::Fault;
use respan_gateway_core::Native;

use respan_gateway_http::{Decoder, Sse};

use respan_gateway_http::bytes::{Bytes, BytesMut};

use crate::anthropic::AnthropicMessages;
use crate::gemini::{GeminiGenerate, SIGNATURE_PLACEHOLDER};
use crate::responses::OpenAiResponses;
use crate::schema::Held;
use respan_gateway_conversation::{Content, Media, MediaSource, Message, Tool, ToolChoice};
use respan_gateway_core::{Details, ErrorCode};

use respan_gateway_http::http::StatusCode;
use respan_gateway_http_faults::Status;

/// The events of `chunks`, and how the stream ended.
fn decode_all(chunks: &[&str]) -> (Vec<Output>, Result<(), Fault>) {
    let mut d = Sse::new(OpenAiChat.decoder());
    let mut out = Vec::new();
    for c in chunks {
        if let Err(f) = d.decode(Bytes::from(c.to_string()), &mut out) {
            return (out, Err(f));
        }
    }
    let end = d.end(Ok(()), &mut out);
    (out, end)
}

/// The events of one whole body.
fn decode_body(v: &Value) -> Vec<Output> {
    let mut out = Vec::new();
    OpenAiChat
        .decoder()
        .body(v, &mut out)
        .expect("a whole response");
    out
}

/// `replies` as a stream a client that asked for usage as `usage` gets,
/// whole, and how it ended.
fn stream_of(replies: &[Output], usage: bool) -> Result<String, Fault> {
    let mut enc = Chunks::new(usage);
    let mut out = BytesMut::new();
    for reply in replies {
        enc.encode_into(reply, &mut out)?;
    }
    enc.end_into(&Ok(()), &mut out)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// `replies` as a whole body.
fn body_of(replies: &[Output]) -> Result<Value, Fault> {
    let mut whole = Assembled::default();
    replies.iter().try_for_each(|r| whole.push(r))?;
    OpenAiChat.encode_whole(&whole)
}

/// The JSON of each data line, but `[DONE]`.
fn chunks_of(stream: &str) -> Vec<Value> {
    let data = stream
        .split("\n\n")
        .filter_map(|e| e.strip_prefix("data: "));
    data.filter_map(|d| serde_json::from_str(d).ok()).collect()
}

fn text_events(block: u32, text: &str) -> Vec<Output> {
    vec![
        Output::block_start(block, Block::Text),
        Output::text(block, text),
        Output::block_end(block),
    ]
}

fn call(id: &str, name: &str) -> Block {
    Block::ToolCall {
        id: id.into(),
        name: name.into(),
    }
}

#[test]
fn a_start_is_pushed_only_with_the_first_content_and_dropped_at_a_failure() {
    let role = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}],\"usage\":{\"prompt_tokens\":2}}\n\n";
    let text =
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"}}]}\n\n";
    let error = "data: {\"error\":{\"message\":\"Overloaded\"}}\n\n";
    let batches = |events: &[&str]| {
        let mut d = Sse::new(Held::new(OpenAiChat.decoder()));
        let batches: Vec<(Vec<Output>, bool)> = events
            .iter()
            .map(|e| {
                let mut out = Vec::new();
                let failed = d.decode(Bytes::from(e.to_string()), &mut out).is_err();
                (out, failed)
            })
            .collect();
        batches
    };
    let content = batches(&[role, ": ping\n\n", text]);
    assert!(content[0].0.is_empty() && content[1].0.is_empty());
    // The start, the usage held behind it, and the text, in order.
    let kinds: Vec<bool> = content[2].0.iter().map(Output::is_content).collect();
    assert_eq!(kinds, [true, false, true, true]);
    assert!(matches!(&content[2].0[0], Output::Start(s) if s.id == "c1"));
    // A failure first leaves only the usage held, saying nothing.
    let failed = batches(&[role, error]);
    assert!(failed[1].1);
    assert_eq!(failed[1].0.len(), 1);
    let held = &failed[1].0[0];
    assert!(
        matches!(held, Output::Usage(u) if u.input_tokens == 2),
        "{held:?}"
    );
    // A successful end releases what is held even without text or EOF.
    let done = batches(&[role, "data: [DONE]\n\n"]);
    assert!(
        matches!(done[1].0.as_slice(), [Output::Start(_), Output::Usage(u)] if u.input_tokens == 2)
    );
}

#[test]
fn a_finish_still_leaves_room_for_usage_before_done() {
    let mut reader = Sse::new(Held::new(OpenAiChat.decoder()));
    let mut out = Vec::new();
    let finish = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n";
    reader
        .decode(Bytes::from(finish), &mut out)
        .expect("finish");
    assert!(!reader.done());
    let usage = "data: {\"choices\":[],\"usage\":{\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
    reader.decode(Bytes::from(usage), &mut out).expect("usage");
    assert!(reader.done());
    assert!(
        out.iter()
            .any(|e| matches!(e, Output::Usage(u) if u.output_tokens == 3))
    );
}

#[test]
fn a_stream_decodes_into_events() {
    let (out, end) = decode_all(&[
        "data: {\"id\":\"x\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"He",
        "llo\"}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n",
    ]);
    assert!(end.is_ok());
    let mut first = Output::usage(Usage {
        input_tokens: 3,
        ..Usage::default()
    });
    if let Output::Usage(u) = &mut first {
        u.output_tokens += 1;
    }
    assert_eq!(
        out,
        [
            Output::start("x", "m"),
            Output::block_start(0, Block::Text),
            Output::text(0, "Hello"),
            // Totals repeated in a later chunk add only what changed.
            first,
            Output::block_end(0),
            Output::finished(Finish::Stop),
            Output::usage(Usage {
                output_tokens: 1,
                ..Usage::default()
            }),
        ]
    );
}

/// Chunks as OpenAI sends them, with the fields it sets to null.
#[test]
fn real_openai_chunks_decode_to_text_and_tool_calls() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt\",\"system_fingerprint\":\"fp\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\",\"refusal\":null},\"logprobs\":null,\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"logprobs\":null,\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"f\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"logprobs\":null,\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ]);
    let mut start = Output::start("c1", "gpt");
    if let Output::Start(s) = &mut start {
        let fields = json!({ "created": 1, "system_fingerprint": "fp" });
        let fields = fields.as_object().cloned().unwrap_or_default();
        s.native = OpenAiChat::native(fields);
    }
    assert_same::<OpenAiChat>(
        &out,
        &[
            start,
            // An empty text opens no block.
            Output::block_start(0, Block::Text),
            Output::text(0, "Hi"),
            // A tool call ends the text before it, and starts its own.
            Output::block_end(0),
            Output::block_start(1, call("call_1", "f")),
            Output::block_end(1),
            Output::finished(Finish::ToolUse),
        ],
    );
}

#[test]
fn a_native_finish_is_written_as_its_fallback() {
    let full = Finish::native(Native::new("context_full"), Some(Finish::Length));
    let body = body_of(&[Output::start("x", "m"), Output::finished(full)]).expect("a body");
    assert_eq!(body["choices"][0]["finish_reason"], "length");
    let paused = Finish::native(Native::new("pause_turn"), None);
    let body = body_of(&[Output::start("x", "m"), Output::finished(paused)]).expect("a body");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
}

#[test]
fn calls_without_an_index_are_told_apart_by_their_id() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"id\":\"a\",\"function\":{\"name\":\"f\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\n",
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"id\":\"b\",\"function\":{\"name\":\"g\",\"arguments\":\"{\\\"y\\\":2}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ]);
    assert_eq!(
        out[1..],
        [
            Output::block_start(0, call("a", "f")),
            Output::arguments(0, "{\"x\":"),
            Output::arguments(0, "1}"),
            Output::block_start(1, call("b", "g")),
            Output::arguments(1, "{\"y\":2}"),
            Output::block_end(0),
            Output::block_end(1),
            Output::finished(Finish::ToolUse),
        ]
    );
}

fn call_chunk(calls: Value) -> String {
    let chunk = json!({ "id": "c", "choices": [{ "index": 0, "delta": { "tool_calls": calls } }] });
    format!("data: {chunk}\n\n")
}

#[test]
fn interleaved_calls_without_an_index_keep_their_own_arguments() {
    let first = call_chunk(json!([
        { "id": "a", "function": { "name": "f", "arguments": "{\"x\":" } },
        { "id": "b", "function": { "name": "g", "arguments": "{\"y\":" } },
    ]));
    // A later entry can repeat the id alone, the id and name, or give the call's position.
    for continued in [
        json!({ "id": "a", "function": { "arguments": "1}" } }),
        json!({ "id": "a", "function": { "name": "f", "arguments": "1}" } }),
        json!({ "index": 0, "function": { "arguments": "1}" } }),
    ] {
        let (out, end) = decode_all(&[
            &first,
            &call_chunk(json!([continued])),
            &call_chunk(json!([{ "id": "b", "function": { "arguments": "2}" } }])),
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        ]);
        end.expect("complete stream");
        let body = body_of(&out).expect("a Chat response");
        assert_eq!(
            body["choices"][0]["message"]["tool_calls"],
            json!([
                { "id": "a", "type": "function", "function": { "name": "f", "arguments": "{\"x\":1}" } },
                { "id": "b", "type": "function", "function": { "name": "g", "arguments": "{\"y\":2}" } },
            ])
        );
    }
}

#[test]
fn a_call_without_an_index_does_not_close_a_numbered_call() {
    let (out, end) = decode_all(&[
        &call_chunk(
            json!([{ "index": 1, "id": "a", "function": { "name": "f", "arguments": "{" } }]),
        ),
        &call_chunk(json!([{ "id": "b", "function": { "name": "g", "arguments": "{}" } }])),
        &call_chunk(json!([{ "index": 1, "function": { "arguments": "}" } }])),
        "data: [DONE]\n\n",
    ]);
    end.expect("complete stream");
    assert_eq!(
        out[1..],
        [
            Output::block_start(0, call("a", "f")),
            Output::arguments(0, "{"),
            Output::block_start(1, call("b", "g")),
            Output::arguments(1, "{}"),
            Output::arguments(0, "}"),
            Output::block_end(0),
            Output::block_end(1),
        ]
    );
}

#[test]
fn calls_of_one_index_are_told_apart_by_their_id() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"f\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}]}\n\n",
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"b\",\"function\":{\"name\":\"g\",\"arguments\":\"{\\\"y\\\":\"}}]}}]}\n\n",
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"2}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ]);
    assert_eq!(
        out[1..],
        [
            Output::block_start(0, call("a", "f")),
            Output::arguments(0, "{\"x\":1}"),
            Output::block_end(0),
            Output::block_start(1, call("b", "g")),
            Output::arguments(1, "{\"y\":"),
            Output::arguments(1, "2}"),
            Output::block_end(1),
            Output::finished(Finish::ToolUse),
        ]
    );
}

#[test]
fn a_call_that_names_its_id_again_stays_one_call() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"f\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\n",
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"f\",\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ]);
    assert_eq!(
        out[1..],
        [
            Output::block_start(0, call("a", "f")),
            Output::arguments(0, "{\"x\":"),
            Output::arguments(0, "1}"),
            Output::block_end(0),
            Output::finished(Finish::ToolUse),
        ]
    );
}

#[test]
fn blocks_are_numbered_in_the_order_they_open() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"}}]}\n\n",
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":3,\"id\":\"a\",\"function\":{\"name\":\"f\",\"arguments\":\"{\"}},{\"index\":1,\"id\":\"b\",\"function\":{\"name\":\"g\",\"arguments\":\"\"}}]}}]}\n\n",
        "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":3,\"function\":{\"arguments\":\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ]);
    assert_eq!(
        out[1..],
        [
            Output::block_start(0, Block::Text),
            Output::text(0, "Hi"),
            Output::block_end(0),
            // Each call, by its `index`, is a block, as it opens.
            Output::block_start(1, call("a", "f")),
            Output::arguments(1, "{"),
            Output::block_start(2, call("b", "g")),
            Output::arguments(1, "}"),
            Output::block_end(1),
            Output::block_end(2),
            Output::finished(Finish::ToolUse),
        ]
    );
}

#[test]
fn a_choice_with_logprobs_is_other_content() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hi\"},\"logprobs\":{\"content\":[]}}]}\n\n",
    ]);
    // Its text is text, as in a whole response, so a filter sees it; the
    // rest is other content, which comes first.
    let rest = json!({ "choices": [{ "index": 0, "logprobs": { "content": [] } }] });
    assert_same::<OpenAiChat>(
        &out[1..],
        &[
            Output::Native(OpenAiChat::native(rest)),
            Output::block_start(0, Block::Text),
            Output::text(0, "Hi"),
        ],
    );
}

#[test]
fn a_choices_unknown_field_stays_native_and_goes_back_as_it_came() {
    let chunk = "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\",\"x_vendor\":\"stop\",\"x_null\":null}]}\n\n";
    let (out, _) = decode_all(&[chunk]);
    let rest = json!({ "choices": [{ "index": 0, "x_vendor": "stop" }] });
    assert_same::<OpenAiChat>(
        &out[1..],
        &[
            Output::Native(OpenAiChat::native(rest)),
            Output::finished(Finish::Stop),
        ],
    );
    let stream = stream_of(&out, false).expect("a stream");
    assert!(stream.contains("\"x_vendor\":\"stop\""), "{stream}");
    // Another format drops it: only a client of this one could read it.
    let mut whole = Assembled::default();
    out.iter()
        .try_for_each(|r| whole.push(r))
        .expect("assembled");
    let body = AnthropicMessages.encode_whole(&whole).expect("a body");
    assert!(!body.to_string().contains("x_vendor"), "{body}");
}

#[test]
fn openai_chat_reads_reasoning_content_and_relays_a_vendors_field() {
    let chunks = [
        "data: {\"id\":\"x\",\"x_vendor\":{\"usage\":{\"prompt_tokens\":3}},\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"hm\"}}]}\n\n",
        "data: [DONE]\n\n",
    ];
    let (out, end) = decode_all(&chunks);
    assert!(end.is_ok());
    // The vendor's object is no usage, and stays in the start's fields;
    // `reasoning_content` is reasoning, where every vendor that reasons
    // over Chat Completions says it.
    let Some(Output::Start(start)) = out.first() else {
        panic!("{out:?}");
    };
    assert_eq!(
        OpenAiChat::fields(&start.native)["x_vendor"],
        json!({ "usage": { "prompt_tokens": 3 } })
    );
    assert_eq!(
        out[1..],
        [
            Output::block_start(0, Block::Reasoning),
            Output::reasoning(0, "hm"),
            Output::block_end(0),
        ]
    );
    // Both go back to a client of the format as they came.
    let stream = stream_of(&out, false).expect("a stream");
    assert!(stream.contains("\"x_vendor\":{\"usage\""), "{stream}");
    assert!(stream.contains("\"reasoning_content\":\"hm\""), "{stream}");
    // A request's reasoning is the message's own field.
    let body = json!({ "model": "m", "messages": [
        { "role": "assistant", "content": "ok", "reasoning_content": "hm" },
    ]});
    let chat = OpenAiChat.decode_json(&body).expect("read");
    assert_eq!(chat.messages[0].content, [Content::from("ok")]);
    assert_eq!(
        OpenAiChat::fields(&chat.messages[0].native).get("reasoning_content"),
        Some(&json!("hm"))
    );
    assert_eq!(
        written(body, |_| {})
            .ok()
            .map(|v| v["messages"][0]["reasoning_content"].clone()),
        Some(json!("hm"))
    );
}

#[test]
fn reasoning_content_opens_a_reasoning_block_before_the_text() {
    let chunks = [
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"hm\"}}]}\n\n",
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
    ];
    let (out, _) = decode_all(&chunks);
    assert_eq!(
        out[1..],
        [
            Output::block_start(0, Block::Reasoning),
            Output::reasoning(0, "hm"),
            Output::block_end(0),
            Output::block_start(1, Block::Text),
            Output::text(1, "ok"),
            Output::block_end(1),
            Output::finished(Finish::Stop),
        ]
    );
    // A whole body's message says it the same way.
    let body = json!({ "id": "x", "choices": [{ "index": 0, "finish_reason": "stop",
        "message": { "role": "assistant", "content": "ok", "reasoning_content": "hm" } }] });
    assert_eq!(decode_body(&body)[1..], out[1..]);
    // `reasoning` is its alias, in a chunk and in a whole body.
    let alias = chunks.map(|c| c.replace("reasoning_content", "reasoning"));
    assert_eq!(
        decode_all(&alias.each_ref().map(String::as_str)).0[1..],
        out[1..]
    );
    let alias = body.to_string().replace("reasoning_content", "reasoning");
    let alias = serde_json::from_str(&alias).expect("a body");
    assert_eq!(decode_body(&alias)[1..], out[1..]);
}

#[test]
fn content_parts_are_read_as_reasoning_then_text() {
    // As Mistral's reasoning models answer: `content` an array of parts.
    let chunks = [
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n",
        "data: {\"id\":\"x\",\"p\":\"ab\",\"choices\":[{\"index\":0,\"delta\":{\"content\":[{\"type\":\"thinking\",\"thinking\":[{\"type\":\"text\",\"text\":\"hm\"}],\"closed\":true}]}}]}\n\n",
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"content\":[{\"type\":\"thinking\",\"thinking\":[]},{\"type\":\"text\",\"text\":\"READY\"}]}}]}\n\n",
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ];
    let (out, end) = decode_all(&chunks);
    assert!(end.is_ok());
    let events: Vec<_> = out
        .iter()
        .filter(|r| !matches!(r, Output::Start(_) | Output::Native(_)))
        .cloned()
        .collect();
    assert_eq!(
        events,
        [
            Output::block_start(0, Block::Reasoning),
            Output::reasoning(0, "hm"),
            Output::block_end(0),
            Output::block_start(1, Block::Text),
            Output::text(1, "READY"),
            Output::block_end(1),
            Output::finished(Finish::Stop),
        ]
    );
    // A client of the format gets strings, never the parts.
    let stream = stream_of(&out, false).expect("a stream");
    assert!(!stream.contains("\"thinking\""), "{stream}");
    let deltas: Vec<_> = chunks_of(&stream)
        .iter()
        .map(|c| c["choices"][0]["delta"].clone())
        .collect();
    assert!(
        deltas.iter().any(|d| d["reasoning_content"] == "hm"),
        "{stream}"
    );
    assert!(deltas.iter().any(|d| d["content"] == "READY"), "{stream}");
    // A whole body's message is read the same way, and written as strings.
    let body = json!({ "id": "x", "choices": [{ "index": 0, "finish_reason": "stop",
        "message": { "role": "assistant", "content": [
            { "type": "thinking", "thinking": "hm" },
            { "type": "text", "text": "READY" },
        ] } }] });
    let whole = decode_body(&body);
    assert_eq!(whole[1..], events);
    let written = body_of(&whole).expect("a body");
    assert_eq!(written["choices"][0]["message"]["content"], "READY");
    assert_eq!(written["choices"][0]["message"]["reasoning_content"], "hm");
}

#[test]
fn text_parts_alone_or_none_are_read_as_text() {
    let body = |content: Value| {
        json!({ "id": "x", "choices": [{ "index": 0, "finish_reason": "stop",
            "message": { "role": "assistant", "content": content } }] })
    };
    let text = decode_body(&body(json!([
        { "type": "text", "text": "RE" },
        { "type": "text", "text": "ADY" },
    ])));
    let mut expected = vec![Output::block_start(0, Block::Text)];
    expected.extend([Output::text(0, "RE"), Output::text(0, "ADY")]);
    expected.extend([Output::block_end(0), Output::finished(Finish::Stop)]);
    assert_eq!(text[1..], expected);
    // No parts say nothing, and are not relayed as the vendor's own.
    let empty = decode_body(&body(json!([])));
    assert_eq!(empty[1..], [Output::finished(Finish::Stop)]);
}

#[test]
fn content_with_a_parts_own_field_stays_as_it_came() {
    // A signature, or any field the kind has no place for, is not dropped.
    for parts in [
        json!([{ "type": "thinking", "thinking": "hm", "signature": "sig" }]),
        json!([{ "type": "text", "text": "ok", "annotations": [] }]),
        json!([{ "type": "thinking", "thinking": [{ "type": "text", "text": "hm", "x": 1 }] }]),
    ] {
        let body = json!({ "id": "x", "choices": [{ "index": 0, "finish_reason": "stop",
            "message": { "role": "assistant", "content": parts.clone() } }] });
        let out = decode_body(&body);
        assert!(
            !out.iter().any(|r| matches!(r, Output::Delta { .. })),
            "{out:?}"
        );
        let written = body_of(&out).expect("a body");
        assert_eq!(written["choices"][0]["message"]["content"], parts);
    }
}

#[test]
fn content_with_a_part_the_kind_cannot_read_stays_as_it_came() {
    let parts = json!([
        { "type": "text", "text": "see" },
        { "type": "image_url", "image_url": { "url": "https://x/y.png" } },
    ]);
    let body = json!({ "id": "x", "choices": [{ "index": 0, "finish_reason": "stop",
        "message": { "role": "assistant", "content": parts.clone() } }] });
    let out = decode_body(&body);
    assert!(
        !out.iter().any(|r| matches!(r, Output::Delta { .. })),
        "{out:?}"
    );
    let written = body_of(&out).expect("a body");
    assert_eq!(written["choices"][0]["message"]["content"], parts);
}

#[test]
fn only_the_first_choice_finishes_the_response() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"x\",\"choices\":[{\"index\":1,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
    ]);
    assert!(!out.iter().any(|r| matches!(r, Output::Finish(_))));
    // The other choice is kept, in this format's words.
    assert!(matches!(&out[1..], [Output::Native(n)] if OpenAiChat::value(n).is_some()));
}

#[test]
fn content_the_kind_cannot_hold_is_other() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"refusal\":\"no\"}}]}\n\n",
    ]);
    let refusal = json!({ "choices": [{ "index": 0, "delta": { "refusal": "no" } }] });
    assert_same::<OpenAiChat>(&out[1..], &[Output::Native(OpenAiChat::native(refusal))]);
}

#[test]
fn a_chunk_is_all_it_says_as_events_in_order() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"completion_tokens\":1}}\n\n",
    ]);
    assert_eq!(
        out,
        [
            Output::start("x", ""),
            Output::usage(Usage {
                output_tokens: 1,
                ..Usage::default()
            }),
            Output::block_start(0, Block::Text),
            Output::text(0, "hi"),
            Output::block_end(0),
            Output::finished(Finish::Stop),
        ]
    );
}

// A decoder ends only at the end of its body, so what follows the
// terminator is read and ignored; a body that ends before it is cut
// short.
#[test]
fn the_terminator_completes_the_response_and_nothing_after_it_is_read() {
    let (out, end) = decode_all(&["data: [DONE]\n\ndata: {\"choices\":[]}\n\n"]);
    assert!(out.is_empty() && end.is_ok());
    let (_, end) = decode_all(&["data: {\"choices\":[]}\n\n"]);
    assert_eq!(
        end.err().map(|f| f.code().to_owned()).as_deref(),
        Some("truncated")
    );
}

// Some OpenAI-compatible servers end a finished stream without `[DONE]`:
// it is whole once its finish and usage came, but not before its usage,
// which the call asked for.
#[test]
fn a_stream_that_ends_well_after_its_finish_and_usage_is_whole_without_done() {
    let text = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n";
    let finish = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let usage = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n";
    let truncated = |end: Result<(), Fault>| end.err().is_some_and(|f| f.code() == "truncated");
    let (_, end) = decode_all(&[text, finish, usage]);
    assert!(end.is_ok(), "{end:?}");
    assert!(truncated(decode_all(&[text, finish]).1));
    assert!(truncated(decode_all(&[text, usage]).1));
}

#[test]
fn a_provider_error_event_ends_the_stream_with_its_code() {
    let (_, end) = decode_all(&[
        "data: {\"error\":{\"type\":\"server_error\",\"message\":\"overloaded\"}}\n\n",
    ]);
    assert!(matches!(
        end,
        Err(f) if f.code() == "server_error" && f.message() == "overloaded"
    ));
}

#[test]
fn a_provider_error_event_goes_out_as_it_came_in_the_same_format() {
    let error = "data: {\"error\":{\"message\":\"boom\",\"type\":\"server_error\",\"param\":null,\"code\":null}}\n\n";
    let (_, end) = decode_all(&[error]);
    let mut bytes = BytesMut::new();
    let mut enc = Chunks::new(false);
    assert!(enc.end_into(&end, &mut bytes).is_ok());
    // Its fields are the format's, so it is written as it came.
    assert_eq!(&bytes[..], error.as_bytes());
}

#[test]
fn an_edited_start_is_written_in_every_chunk() {
    let mut replies = vec![Output::start("y", "alias")];
    replies.extend(text_events(0, "HI"));
    let stream = stream_of(&replies, false).expect("a stream");
    let chunks = chunks_of(&stream);
    assert!(
        chunks
            .iter()
            .all(|c| c["id"] == "y" && c["model"] == "alias")
    );
    let text: String = chunks
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(text, "HI");
    // Text a filter replaced with a finish is the finish.
    let length = [Output::start("y", "m"), Output::finished(Finish::Length)];
    let stream = stream_of(&length, false).expect("a stream");
    assert!(stream.contains("\"finish_reason\":\"length\""), "{stream}");
}

#[test]
fn a_finish_edited_beside_a_tool_call_is_written() {
    let replies = [
        Output::block_start(0, call("t", "f")),
        Output::block_end(0),
        Output::finished(Finish::Stop),
    ];
    let stream = stream_of(&replies, false).expect("a stream");
    assert!(stream.contains("\"finish_reason\":\"stop\""), "{stream}");
    // A call that had no arguments has none, as JSON.
    assert!(stream.contains("\"arguments\":\"{}\""), "{stream}");
}

#[test]
fn a_tool_call_emptied_in_a_stream_fails_rather_than_leave_a_shell() {
    // Arguments for a call that never started.
    let replies = [Output::arguments(0, "{}")];
    assert!(stream_of(&replies, false).is_err());
    assert!(body_of(&replies).is_err());
    // A call that is a shell, with no id or name, cannot be decoded.
    let (_, end) = decode_all(&[
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0}]}}]}\n\n",
    ]);
    assert!(end.is_err());
}

#[test]
fn the_text_of_the_opening_chunk_can_be_cleared() {
    let (out, _) = decode_all(&[
        "data: {\"id\":\"c1\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"SECRET\"}}]}\n\n",
    ]);
    let kept: Vec<Output> = out
        .into_iter()
        .filter(|r| !matches!(r, Output::Delta { .. }))
        .collect();
    let stream = stream_of(&kept, false).expect("a stream");
    assert!(!stream.contains("SECRET"), "{stream}");
}

#[test]
fn a_tool_call_a_filter_replaces_with_text_is_gone() {
    let mut replies = vec![Output::start("x", "m")];
    replies.extend(text_events(0, "[removed]"));
    let stream = stream_of(&replies, false).expect("a stream");
    assert!(stream.contains("\"content\":\"[removed]\""), "{stream}");
    assert!(!stream.contains("tool_calls"), "{stream}");
    // Another format's event is dropped.
    let foreign = [Output::Native(AnthropicMessages::native(
        json!({ "type": "x" }),
    ))];
    let body = body_of(&foreign).expect("a body");
    assert!(!body.to_string().contains("\"x\""), "{body}");
}

#[test]
fn a_whole_response_decodes_into_events() {
    let v = json!({
        "id": "c1", "model": "gpt", "created": 7,
        "choices": [{ "index": 0, "finish_reason": "tool_calls", "message": {
            "role": "assistant", "content": "ok", "refusal": null,
            "tool_calls": [{ "id": "t", "type": "function", "function": { "name": "f", "arguments": "{}" } }],
        }}],
        "usage": { "prompt_tokens": 2, "completion_tokens": 1 },
    });
    let mut start = Output::start("c1", "gpt");
    if let Output::Start(s) = &mut start {
        let fields = json!({ "created": 7 });
        s.native = OpenAiChat::native(fields.as_object().cloned().unwrap_or_default());
    }
    let mut totals = Output::usage(Usage {
        input_tokens: 2,
        ..Usage::default()
    });
    if let Output::Usage(u) = &mut totals {
        u.output_tokens += 1;
    }
    assert_same::<OpenAiChat>(
        &decode_body(&v),
        &[
            start,
            totals,
            Output::block_start(0, Block::Text),
            Output::text(0, "ok"),
            Output::block_end(0),
            Output::block_start(1, call("t", "f")),
            Output::arguments(1, "{}"),
            Output::block_end(1),
            Output::finished(Finish::ToolUse),
        ],
    );
    // Logprobs and content that is not text are other content too.
    let logprobs = json!({ "choices": [{ "index": 0, "logprobs": { "content": [] },
        "message": { "role": "assistant", "content": "ok" } }] });
    assert!(matches!(
        decode_body(&logprobs).first(),
        Some(Output::Native(_))
    ));
    let parts = json!({ "choices": [{ "index": 0,
        "message": { "role": "assistant", "content": [{ "type": "image_url", "image_url": { "url": "u" } }] } }] });
    assert!(matches!(
        decode_body(&parts).first(),
        Some(Output::Native(_))
    ));
    // A whole body collects what the events say, and keeps its other fields.
    let again = body_of(&decode_body(&v)).expect("a body");
    assert_eq!(again["created"], 7);
    let (said, sent) = (&again["choices"][0]["message"], &v["choices"][0]["message"]);
    assert_eq!(said["content"], "ok");
    assert_eq!(said["tool_calls"], sent["tool_calls"]);
    assert_eq!(again["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(again["usage"]["prompt_tokens"], 2);
}

#[test]
fn cache_writes_are_written_beside_cached_tokens_and_bad_usage_fails() {
    // Another provider's cache writes, as Responses names them.
    let mut written = vec![Output::start("x", "m")];
    written.extend(text_events(0, "ok"));
    written.push(Output::usage(Usage {
        input_tokens: 10,
        cached_input_tokens: 2,
        cache_write_input_tokens: 3,
        ..Usage::default()
    }));
    let body = body_of(&written).expect("written");
    assert_eq!(
        body["usage"]["prompt_tokens_details"],
        json!({ "cached_tokens": 2, "cache_write_tokens": 3 })
    );
    assert!(stream_of(&written, true).is_ok());
    // Read back as it was written.
    let read = decode_body(&json!({ "id": "x", "model": "m", "choices": [],
        "usage": { "prompt_tokens": 10, "completion_tokens": 0,
                   "prompt_tokens_details": { "cache_write_tokens": 3 } } }));
    assert!(
        read.iter()
            .any(|o| matches!(o, Output::Usage(u) if u.cache_write_input_tokens == 3)),
        "{read:?}"
    );
    // Cached tokens are part of the input: more than it is no usage.
    let more = [Output::usage(Usage {
        cached_input_tokens: 3,
        ..Usage::default()
    })];
    assert!(body_of(&more).is_err());
}

#[test]
fn what_a_later_chunk_changes_of_the_response_is_native_after_its_usage() {
    let events = [
        "data: {\"id\":\"g\",\"system_fingerprint\":\"fp\",\"x_vendor\":{\"id\":\"r\"},\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: {\"id\":\"g\",\"system_fingerprint\":\"fp\",\"x_vendor\":{\"id\":\"r\"},\"choices\":[{\"index\":0,\"delta\":{\"content\":\"!\"}}]}\n\n",
        "data: {\"id\":\"g\",\"system_fingerprint\":\"fp\",\"x_vendor\":{\"id\":\"r\",\"usage\":{\"prompt_tokens\":1}},\"choices\":[],\"usage\":{\"prompt_tokens\":1}}\n\n",
        "data: [DONE]\n\n",
    ];
    let (out, end) = decode_all(&events);
    assert!(end.is_ok());
    let Some(Output::Start(start)) = out.first() else {
        panic!("{out:?}");
    };
    assert_eq!(
        OpenAiChat::fields(&start.native)["x_vendor"],
        json!({ "id": "r" })
    );
    // Fields said again as they were are no news.
    let changed =
        json!({ "response": { "x_vendor": { "id": "r", "usage": { "prompt_tokens": 1 } } } });
    let at = out
        .iter()
        .position(|r| matches!(r, Output::Native(n) if OpenAiChat::value(n) == Some(&changed)));
    let usage = out.iter().position(|r| matches!(r, Output::Usage(_)));
    assert!(usage < at && at.is_some(), "{out:?}");
    assert_eq!(
        out.iter()
            .filter(|r| matches!(r, Output::Native(_)))
            .count(),
        1
    );
    // A client of this format gets them on the next chunk; another
    // drops them, as it drops the start's.
    let stream = stream_of(&out, false).expect("a stream");
    let chunks = chunks_of(&stream);
    let last = chunks.last().expect("the finish");
    assert_eq!(
        last["x_vendor"], changed["response"]["x_vendor"],
        "{stream}"
    );
    assert_eq!(chunks[0]["x_vendor"], json!({ "id": "r" }));
    assert_eq!(body_of(&out).expect("a body")["x_vendor"], last["x_vendor"]);
    let mut whole = Assembled::default();
    out.iter()
        .try_for_each(|r| whole.push(r))
        .expect("assembled");
    assert!(AnthropicMessages.encode_whole(&whole).is_ok());
}

#[test]
fn whole_usage_keeps_its_details() {
    {
        let u = json!({
            "prompt_tokens": 4, "completion_tokens": 7, "total_tokens": 11,
            "prompt_tokens_details": {"cached_tokens": 2, "audio_tokens": 1},
            "completion_tokens_details": {"reasoning_tokens": 3},
        });
        let mut v = json!({"id": "c", "model": "m", "choices": [{"index": 0,
            "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}]});
        v["usage"] = u;
        let events = decode_body(&v);
        let total = events.iter().fold(Usage::default(), |mut all, r| {
            if let Output::Usage(u) = r {
                all += u;
            }
            all
        });
        let expected = Usage {
            input_tokens: 4,
            output_tokens: 7,
            cached_input_tokens: 2,
            reasoning_tokens: 3,
            ..Usage::default()
        };
        assert_eq!(total, expected);
        let again = body_of(&events).expect("a body");
        let usage = &again["usage"];
        assert_eq!(usage["total_tokens"], 11);
        // What has no unit travels with the response.
        assert_eq!(
            usage["prompt_tokens_details"],
            json!({"cached_tokens": 2, "audio_tokens": 1})
        );
        assert_eq!(
            usage["completion_tokens_details"],
            json!({"reasoning_tokens": 3})
        );
    }
}

#[test]
fn a_usage_chunk_the_client_did_not_ask_for_is_not_written() {
    let first = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3}}\n\n";
    // OpenAI repeats the totals in a usage chunk the client did not ask
    // for; its own fields, such as `obfuscation`, do not keep it.
    let again =
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3},\"obfuscation\":\"xyz\"}\n\n";
    let (replies, end) = decode_all(&[first, again, "data: [DONE]\n\n"]);
    assert!(end.is_ok());
    let counted: Vec<_> = replies
        .iter()
        .filter_map(|r| match r {
            Output::Usage(u) => Some(u.input_tokens).filter(|&n| n > 0),
            _ => None,
        })
        .collect();
    assert_eq!(counted, [3]);
    // It counts, but neither it nor the usage on a chunk with choices is
    // written.
    let out = stream_of(&replies, false).expect("a stream");
    assert!(!out.contains("usage") && out.contains("\"stop\""), "{out}");
    assert!(!out.contains("obfuscation"), "{out}");
    assert!(out.ends_with("data: [DONE]\n\n"));
}

#[test]
fn an_sse_envelope_is_no_part_of_a_response() {
    let plain = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"secret\"}}]}\n\n";
    let wrapped = "id: 7\nevent: completion.chunk\nretry: 1500\n: kept\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"secret\"}}]}\n\n";
    assert_eq!(decode_all(&[plain]).0, decode_all(&[wrapped]).0);
}

#[test]
fn stream_usage_is_cumulative_on_the_wire_and_written_as_one_total() {
    let events = [
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2,\"vendor\":9}}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":7,\"total_tokens\":8,\"vendor\":10}}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":7,\"total_tokens\":8,\"vendor\":11}}\n\n",
        "data: [DONE]\n\n",
    ];
    let (mut replies, _) = decode_all(&events);
    let outputs: Vec<_> = replies
        .iter()
        .filter_map(|r| match r {
            Output::Usage(u) => Some(u.output_tokens).filter(|&n| n > 0),
            _ => None,
        })
        .collect();
    assert_eq!(outputs, [1, 6]);
    replies.retain(|r| matches!(r, Output::Usage(_)));
    // A plugin lowers the second increment: the total follows it.
    replies[1] = Output::usage(Usage {
        output_tokens: 2,
        ..Usage::default()
    });
    let stream = stream_of(&replies, true).expect("a stream");
    let last = chunks_of(&stream).pop().unwrap_or_default();
    assert_eq!(last["usage"]["completion_tokens"], 3, "{stream}");
}

#[test]
fn dropped_usage_does_not_reappear_in_later_totals() {
    {
        let events: Vec<_> = [1, 7, 7]
            .map(|n| {
                let usage = json!({"completion_tokens": n, "vendor": 9});
                let event = json!({"choices": [], "usage": usage});
                format!("data: {event}\n\n")
            })
            .into();
        let (mut replies, _) =
            decode_all(&[&events[0], &events[1], &events[2], "data: [DONE]\n\n"]);
        // The second report, which adds 6, is dropped.
        replies.retain(|r| !matches!(r, Output::Usage(u) if u.output_tokens == 6));
        let stream = stream_of(&replies, true).expect("a stream");
        let again = decode_all(&[&stream]).0;
        let total: u64 = again
            .iter()
            .filter_map(|r| match r {
                Output::Usage(u) => Some(u.output_tokens).filter(|&n| n > 0),
                _ => None,
            })
            .sum();
        assert_eq!(total, 1, "{stream}");
    }
}

#[test]
fn usage_never_decreases_and_edits_upward_are_summed() {
    for (totals, edited, expected) in [([7, 1, 0], None, 7), ([1, 7, 7], Some(3), 9)] {
        let events = totals.map(|n| {
            format!("data: {{\"choices\":[],\"usage\":{{\"completion_tokens\":{n}}}}}\n\n")
        });
        let (mut replies, _) =
            decode_all(&[&events[0], &events[1], &events[2], "data: [DONE]\n\n"]);
        if let Some(amount) = edited {
            replies[0] = Output::usage(Usage {
                output_tokens: amount,
                ..Usage::default()
            });
        }
        let stream = stream_of(&replies, true).expect("a stream");
        let last = chunks_of(&stream).pop().unwrap_or_default();
        assert_eq!(last["usage"]["completion_tokens"], expected, "{stream}");
    }
}

/// The request `body` with what the format adds ([`Schema::finish`]).
fn with_usage(body: &str) -> Value {
    let mut v: Map<String, Value> = serde_json::from_str(body).unwrap_or_default();
    OpenAiChat::prepare_call(&mut v);
    v.into()
}

#[test]
fn a_request_that_needs_nothing_goes_as_it_came() {
    let body = r#"{"model":"a","stream":false}"#;
    assert_eq!(
        with_usage(body),
        serde_json::from_str::<Value>(body).unwrap_or_default()
    );
}

#[test]
fn streaming_requests_ask_for_usage() {
    assert_eq!(
        with_usage(r#"{"model":"a","stream":true}"#),
        json!({"model":"a","stream":true,"stream_options":{"include_usage":true}})
    );
}

#[test]
fn null_stream_options_still_ask_for_usage() {
    let body = r#"{"model":"a","stream":true,"stream_options":null}"#;
    assert_eq!(
        with_usage(body),
        json!({"model":"a","stream":true,"stream_options":{"include_usage":true}})
    );
}

#[test]
fn asking_for_usage_keeps_the_clients_other_stream_options() {
    let body = r#"{"model":"a","stream":true,"stream_options":{"include_obfuscation":false}}"#;
    assert_eq!(
        with_usage(body),
        json!({"model":"a","stream":true,"stream_options":{"include_obfuscation":false,"include_usage":true}})
    );
}

/// The client's `body` as the conversation it says, with `edit` made,
/// written as a request.
fn written(body: Value, edit: impl FnOnce(&mut Input)) -> Result<Value, Fault> {
    let mut chat = OpenAiChat.decode_request(Bytes::from(body.to_string()))?;
    edit(&mut chat);
    Ok(OpenAiChat.encode_request(&chat)?.into())
}

#[test]
fn a_request_round_trips_through_a_conversation() {
    let body = json!({
        "model": "m",
        "messages": [
            { "role": "system", "content": "be brief" },
            { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
            { "role": "developer", "content": "and kind" },
        ],
        "max_tokens": 5,
        "stop": "x",
        "n": 1,
    });
    assert_eq!(
        written(body, |_| {}).ok(),
        Some(json!({
            "model": "m",
            "messages": [
                { "role": "system", "content": "be brief" },
                { "role": "user", "content": "hi" },
                { "role": "developer", "content": "and kind" },
            ],
            "max_completion_tokens": 5,
            "stop": ["x"],
        }))
    );
}

/// Hides an email in tool calls and results, as a PII plugin does.
fn hide_email(chat: &mut Input) {
    for part in chat.messages.iter_mut().flat_map(|m| &mut m.content) {
        match part {
            Content::ToolCall { arguments, .. } => {
                *arguments = arguments.replace("bob@x.io", "<EMAIL_1>");
            }
            Content::ToolResult { content, .. } => {
                *content = vec!["<EMAIL_1> is Bob".into()];
            }
            _ => {}
        }
    }
}

#[test]
fn an_edited_tool_call_and_result_are_written_into_the_request() {
    let call = json!({ "id": "c1", "type": "function",
        "function": { "name": "lookup", "arguments": "{\"email\":\"bob@x.io\"}" } });
    let tool = json!({ "type": "function", "function": { "name": "lookup", "strict": true,
        "parameters": { "type": "object" } } });
    let body = json!({ "model": "m", "tools": [tool], "tool_choice": "required",
    "messages": [
        { "role": "user", "content": "find bob" },
        { "role": "assistant", "content": null, "tool_calls": [call] },
        { "role": "tool", "tool_call_id": "c1", "content": "bob@x.io is Bob" },
    ]});
    let chat = OpenAiChat.decode_json(&body).expect("read");
    assert_eq!(
        chat.messages[1].content,
        [Content::tool_call(
            "c1",
            "lookup",
            "{\"email\":\"bob@x.io\"}"
        )]
    );
    assert_eq!(chat.options.tool_choice, Some(ToolChoice::Required));
    assert_eq!(chat.tools[0].strict, Some(true));
    assert!(chat.tools[0].native.is_empty());
    assert!(chat.native.is_empty());
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body.clone()));
    let mut expected = body.clone();
    expected["messages"][1]["tool_calls"][0]["function"]["arguments"] =
        "{\"email\":\"<EMAIL_1>\"}".into();
    expected["messages"][2]["content"] = "<EMAIL_1> is Bob".into();
    assert_eq!(written(body, hide_email).ok(), Some(expected));
}

#[test]
fn tool_results_and_calls_are_written_as_openai_messages() {
    let mut both = Message::new(Role::User, "and then?");
    both.content
        .insert(0, Content::tool_result("c1", vec!["42".into()], false));
    let mut asked = Message::new(Role::Assistant, "");
    asked.content = vec![Content::tool_call("c1", "f", "{}")];
    let chat = Input::new([asked, both]);
    let v = OpenAiChat.encode_request(&chat).map(Value::Object);
    assert_eq!(
        v.ok().map(|v| v["messages"].clone()),
        Some(json!([
            { "role": "assistant", "content": null, "tool_calls": [
                { "id": "c1", "type": "function", "function": { "name": "f", "arguments": "{}" } },
            ] },
            { "role": "tool", "tool_call_id": "c1", "content": "42" },
            { "role": "user", "content": "and then?" },
        ]))
    );
    // A message whose every part is dropped is left out.
    let mut heard = Message::new(Role::User, "");
    heard.content = vec![Content::Audio(Media::new(
        "audio/ogg",
        MediaSource::Url("u".into()),
    ))];
    let sent = OpenAiChat.encode_request(&Input::new([heard, Message::new(Role::User, "hi")]));
    let hi = json!([{ "role": "user", "content": "hi" }]);
    assert_eq!(sent.ok().map(|v| v["messages"].clone()), Some(hi));
    // OpenAI's tool messages hold text alone: the results' media follows
    // them, in call order, and a result of media alone points to it.
    let image = Content::Image(Media::new(
        "image/png",
        MediaSource::Url("https://x.test/a.png".into()),
    ));
    let mut shown = Message::new(Role::User, "");
    shown.content = vec![
        Content::tool_result("c1", vec!["read".into(), image.clone()], false),
        Content::tool_result("c2", vec![image], false),
    ];
    let sent = OpenAiChat
        .encode_request(&Input::new([shown]))
        .map(Value::from);
    let image = json!({ "type": "image_url", "image_url": { "url": "https://x.test/a.png" } });
    assert_eq!(
        sent.expect("written")["messages"],
        json!([
            { "role": "tool", "tool_call_id": "c1", "content": "read" },
            { "role": "tool", "tool_call_id": "c2", "content": "The result is in the next message." },
            { "role": "user", "content": [
                { "type": "text", "text": "Media returned by tool call c1:" },
                image,
                { "type": "text", "text": "Media returned by tool call c2:" },
                image,
            ] },
        ])
    );
    // OpenAI cannot flag a call that failed: its text says so.
    let mut failed = Message::new(Role::User, "");
    failed.content = vec![Content::tool_result("c1", vec!["no".into()], true)];
    let sent = OpenAiChat
        .encode_request(&Input::new([failed]))
        .map(Value::from);
    let sent = sent.expect("written");
    let parts = json!([{ "type": "text", "text": "Error: " }, { "type": "text", "text": "no" }]);
    assert_eq!(
        sent["messages"][0],
        json!({ "role": "tool", "tool_call_id": "c1", "content": parts })
    );
}

#[test]
fn what_a_conversation_cannot_hold_is_kept_or_dropped() {
    let body = json!({ "model": "m", "messages": [
        { "role": "user", "name": "alice", "content": "hi" },
    ], "tools": [{ "type": "function", "function": { "name": "f" } }], "logit_bias": { "50256": -100 } });
    let chat = OpenAiChat.decode_json(&body).expect("read");
    assert_eq!(
        OpenAiChat::fields(&chat.native).get("logit_bias"),
        Some(&json!({ "50256": -100 }))
    );
    // A function tool is the kind's.
    assert_eq!(chat.tools, [Tool::new("f", Value::Null)]);
    assert_eq!(chat.messages[0].text(), "hi");
    assert_eq!(
        OpenAiChat::fields(&chat.messages[0].native).get("name"),
        Some(&json!("alice"))
    );
    // Another format drops its `logit_bias`; OpenAI keeps it.
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert!(sent.expect("written").get("logit_bias").is_none());
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body));
}

#[test]
fn token_probabilities_are_dropped_by_another_format_and_kept_by_this_one() {
    let body = json!({ "model": "m", "messages": [{ "role": "user", "content": "hi" }],
        "logprobs": true, "top_logprobs": 3 });
    let chat = OpenAiChat.decode_json(&body).expect("read");
    // To Anthropic it is sent without them, not refused.
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    let sent = sent.unwrap_or_default();
    assert!(sent.get("logprobs").is_none() && sent.get("top_logprobs").is_none());
    assert_eq!(sent["messages"][0]["content"], json!("hi"));
    // To OpenAI they go as they came.
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body));
}

#[test]
fn several_choices_are_sent_to_openai_chat() {
    let body = json!({ "model": "m", "messages": [], "n": 2 });
    let chat = OpenAiChat.decode_json(&body).expect("read");
    assert_eq!(OpenAiChat::fields(&chat.native).get("n"), Some(&json!(2)));
    assert_eq!(written(body, |_| {}).expect("written")["n"], 2);
    // One choice is the default, and says nothing.
    let one = OpenAiChat
        .decode_json(&json!({ "model": "m", "messages": [], "n": 1 }))
        .expect("read");
    assert!(one.native.is_empty());
}

#[test]
fn the_user_field_is_read_redacted_and_translated() {
    let body = json!({ "model": "m", "user": "bob@x.io",
        "messages": [{ "role": "user", "content": "hi" }] });
    let chat = OpenAiChat.decode_json(&body).expect("read");
    assert_eq!(chat.user.as_deref(), Some("bob@x.io"));
    assert!(chat.native.is_empty());
    // Kept as it came, or changed or removed by a plugin.
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body.clone()));
    let redacted = written(body.clone(), |c| c.user = Some("[x]".into()));
    assert_eq!(redacted.ok().map(|v| v["user"].clone()), Some(json!("[x]")));
    let removed = written(body.clone(), |c| c.user = None);
    assert_eq!(
        removed.ok(),
        Some(json!({ "model": "m", "messages": [{ "role": "user", "content": "hi" }] }))
    );
    // To Anthropic it is the metadata's user id, and back.
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    let sent = sent.unwrap_or_default();
    assert_eq!(sent["metadata"], json!({ "user_id": "bob@x.io" }));
    let back = OpenAiChat.encode_request(&AnthropicMessages.decode_json(&sent).expect("read"));
    assert_eq!(
        back.ok().map(|v| v["user"].clone()),
        Some(json!("bob@x.io"))
    );
    // A user that is not a string is not the kind's: it stays in `native`.
    let odd = OpenAiChat
        .decode_json(&json!({ "user": 7, "messages": [] }))
        .expect("read");
    assert_eq!(
        (odd.user, OpenAiChat::fields(&odd.native).get("user")),
        (None, Some(&json!(7)))
    );
}

#[test]
fn a_plugin_that_removes_tools_sends_the_request_without_them() {
    let body = json!({ "model": "m", "messages": [], "tools": [{ "type": "function" }] });
    let edited = written(body, |c| {
        c.native = OpenAiChat::with_fields(&c.native, |f| {
            f.shift_remove("tools");
            f.insert("seed".into(), 7.into());
        });
    });
    assert_eq!(
        edited.ok(),
        Some(json!({ "model": "m", "messages": [], "seed": 7 }))
    );
}

#[test]
fn the_limit_is_read_as_the_larger_spelling_and_written_canonically() {
    let v = json!({ "max_tokens": 100_000, "max_completion_tokens": 10, "messages": [] });
    assert_eq!(
        OpenAiChat
            .decode_json(&v)
            .expect("read")
            .options
            .max_output_tokens,
        Some(100_000)
    );
    for (limits, want) in [
        (
            json!({ "max_tokens": 4000 }),
            json!({ "max_completion_tokens": 10 }),
        ),
        (
            json!({ "max_completion_tokens": 4000 }),
            json!({ "max_completion_tokens": 10 }),
        ),
        (
            json!({ "max_tokens": 4000, "max_completion_tokens": 4000 }),
            json!({ "max_completion_tokens": 10 }),
        ),
        (json!({}), json!({ "max_completion_tokens": 10 })),
    ] {
        let mut body = json!({ "model": "m", "messages": [] });
        if let Some(fields) = body.as_object_mut() {
            fields.extend(limits.as_object().cloned().unwrap_or_default());
        }
        let edited =
            written(body.clone(), |c| c.options.max_output_tokens = Some(10)).unwrap_or_default();
        for key in ["max_tokens", "max_completion_tokens"] {
            assert_eq!(edited.get(key), want.get(key), "{body}: {edited}");
        }
        // Removed, it is gone under every spelling.
        let none = written(body, |c| c.options.max_output_tokens = None).unwrap_or_default();
        assert!(none.get("max_tokens").is_none() && none.get("max_completion_tokens").is_none());
    }
    // Another format writes its own spelling.
    let chat = OpenAiChat
        .decode_json(&json!({ "max_tokens": 7, "messages": [{"role":"user","content":"hi"}] }))
        .expect("read");
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(sent.map(|v| v["max_tokens"].clone()).ok(), Some(json!(7)));
}

#[test]
fn whether_it_streams_is_written_with_its_options() {
    let body = json!({ "model": "m", "stream": true, "stream_options": { "include_usage": true },
        "messages": [{ "role": "user", "content": "hi" }] });
    let out = written(body, |_| {}).unwrap_or_default();
    assert!(out.get("stream").is_none());
    assert!(out.get("stream_options").is_none());
}

#[test]
fn a_removed_field_is_not_written_and_the_others_are() {
    let body = json!({ "model": "m", "temperature": 0.5, "messages": [], "top_p": 0.9, "seed": 1 });
    let out = written(body, |c| c.options.temperature = None).unwrap_or_default();
    assert_eq!(
        out,
        json!({ "model": "m", "messages": [], "top_p": 0.9, "seed": 1 })
    );
}

#[test]
fn keys_set_to_null_say_nothing() {
    let body = json!({ "model": "m", "tools": null, "n": null, "messages": [
        { "role": "user", "name": null, "content": "hi" },
        { "role": "assistant", "content": "yo", "refusal": null },
    ]});
    let chat = OpenAiChat.decode_json(&body).expect("read");
    assert!(chat.native.is_empty(), "{:?}", chat.native);
    assert_eq!(chat.messages.len(), 2);
    assert!(chat.messages.iter().all(Message::is_plain));
}

#[test]
fn an_edited_message_is_written_with_its_role_and_its_other_fields() {
    let body = json!({ "model": "m", "messages": [
        { "role": "developer", "content": "key sk-1", "name": "ops" },
    ]});
    let edited = written(body, |c| c.messages[0].content = vec!["key [x]".into()]);
    // The message keeps its spelling of the role, and its name.
    assert_eq!(
        edited.map(|v| v["messages"].clone()).ok(),
        Some(json!([{ "role": "developer", "content": "key [x]", "name": "ops" }]))
    );
}

#[test]
fn a_system_prompt_can_be_added_to_a_conversation_with_tool_calls() {
    let call = json!({ "role": "assistant", "content": null, "tool_calls": [{ "id": "t", "type": "function", "function": { "name": "f", "arguments": "{}" } }] });
    let result = json!({ "role": "tool", "tool_call_id": "t", "content": "42" });
    let body = json!({ "model": "m", "messages": [
        { "role": "user", "content": "hi" }, call.clone(), result.clone(),
        { "role": "user", "content": "thanks" },
    ]});
    let edited = written(body, |c| {
        c.messages.insert(0, Message::new(Role::System, "be kind"))
    });
    assert_eq!(
        edited.map(|v| v["messages"].clone()).ok(),
        Some(json!([
            { "role": "system", "content": "be kind" },
            { "role": "user", "content": "hi" }, call, result,
            { "role": "user", "content": "thanks" },
        ]))
    );
}

#[test]
fn what_a_message_cannot_hold_is_kept_where_it_is() {
    let image = json!({ "type": "image_url", "image_url": { "url": "u" } });
    let tool = json!({ "role": "tool", "tool_call_id": "t", "content": "42" });
    let body = json!({ "model": "m", "messages": [
        { "role": "user", "content": [{ "type": "text", "text": "what is this?" }, image] },
        tool,
    ]});
    let chat = OpenAiChat.decode_json(&body).expect("read");
    assert_eq!(chat.messages[0].text(), "what is this?");
    // A tool message is a user message of one result.
    assert_eq!(chat.messages[1].role, Role::User);
    assert_eq!(
        chat.messages[1].content,
        [Content::tool_result("t", vec!["42".into()], false)]
    );
    assert!(chat.messages[1].native.is_empty());
    // The text is edited in its part, beside the image and tool result.
    let edited = written(body, |c| {
        c.messages[0].content[0] = "WHAT IS THIS?".into();
    });
    assert_eq!(
        edited.map(|v| v["messages"].clone()).ok(),
        Some(json!([
            { "role": "user", "content": [{ "type": "text", "text": "WHAT IS THIS?" }, image] },
            tool,
        ]))
    );
}

#[test]
fn a_long_conversation_changed_throughout_is_written_message_by_message() {
    let messages: Vec<Value> = (0..5000)
        .map(|i| json!({ "role": "user", "content": format!("m{i}") }))
        .collect();
    let body = json!({ "model": "m", "messages": messages });
    let edited = written(body, |c| {
        c.messages.insert(0, Message::new(Role::System, "be kind"));
        for m in &mut c.messages[1..] {
            m.content = vec![m.text().to_uppercase().into()];
        }
    });
    let messages = edited.map(|v| v["messages"].clone()).unwrap_or_default();
    assert_eq!(
        messages[0],
        json!({ "role": "system", "content": "be kind" })
    );
    assert_eq!(
        messages[5000],
        json!({ "role": "user", "content": "M4999" })
    );
}

#[test]
fn an_insert_and_an_edit_elsewhere_keep_the_messages_between() {
    // Claude Code marks cache breakpoints on earlier messages: a part
    // with a marker is the format's own, and is written as it is.
    let cached = json!({ "role": "user", "content": [
        { "type": "text", "text": "the repo", "cache_control": { "type": "ephemeral" } },
    ]});
    let body = json!({ "model": "m", "messages": [
        cached,
        { "role": "assistant", "content": "ok" },
        { "role": "user", "content": "my SSN is 123" },
    ]});
    let edited = written(body, |c| {
        c.messages.insert(0, Message::new(Role::System, "be kind"));
        c.messages[3].content = vec!["my SSN is [redacted]".into()];
    });
    assert_eq!(
        edited.map(|v| v["messages"].clone()).ok(),
        Some(json!([
            { "role": "system", "content": "be kind" },
            cached,
            { "role": "assistant", "content": "ok" },
            { "role": "user", "content": "my SSN is [redacted]" },
        ]))
    );
}

#[test]
fn messages_are_added_where_the_plugin_puts_them_among_images() {
    let image = json!({ "role": "user", "content": [{ "type": "image_url", "image_url": { "url": "u" } }] });
    let body = json!({ "model": "m", "messages": [image] });
    let added = written(body, |c| {
        c.messages.insert(0, Message::new(Role::System, "be kind"));
        c.messages.push(Message::new(Role::User, "and"));
    });
    assert_eq!(
        added.map(|v| v["messages"].clone()).ok(),
        Some(json!([
            { "role": "system", "content": "be kind" },
            image,
            { "role": "user", "content": "and" },
        ]))
    );
}

#[test]
fn a_message_added_to_a_request_with_none_does_not_panic() {
    let edited = written(json!({ "model": "m" }), |c| {
        c.messages.insert(0, Message::new(Role::System, "be kind"));
    });
    assert_eq!(
        edited.map(|v| v["messages"].clone()).ok(),
        Some(json!([{ "role": "system", "content": "be kind" }]))
    );
}

#[test]
fn an_edit_changes_only_what_the_edit_changed() {
    let body = json!({
        "model": "m", "temperature": 0.5, "top_p": 0.25, "stop": ["x"],
        "messages": [{ "role": "user", "content": "hi" }],
    });
    let edited = written(body.clone(), |c| {
        c.messages[0] = Message::new(Role::User, "HI")
    });
    let mut expected = body;
    expected["messages"][0]["content"] = "HI".into();
    assert_eq!(edited.ok(), Some(expected));
}

#[test]
fn an_edit_keeps_messages_a_conversation_cannot_hold() {
    let image = json!({ "role": "user", "content": [{ "type": "image_url", "image_url": { "url": "u", "detail": "high" } }] });
    let body = json!({ "model": "m", "messages": [
        { "role": "user", "content": "hi" }, image.clone(),
    ]});
    let edited = written(body.clone(), |c| {
        c.messages[0] = Message::new(Role::User, "HI")
    });
    assert_eq!(
        edited.map(|v| v["messages"].clone()).ok(),
        Some(json!([{ "role": "user", "content": "HI" }, image]))
    );
    // Removing it removes it; another format drops its `detail`.
    let removed = written(body.clone(), |c| drop(c.messages.pop()));
    assert_eq!(
        removed.map(|v| v["messages"].clone()).ok(),
        Some(json!([{ "role": "user", "content": "hi" }]))
    );
    let chat = OpenAiChat.decode_json(&body).expect("read");
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    let image = json!({ "type": "image", "source": { "type": "url", "url": "u" } });
    assert_eq!(
        sent.map(|v| v["messages"][1]["content"].clone()).ok(),
        Some(json!([image]))
    );
    assert!(OpenAiChat.encode_request(&chat).is_ok());
}

#[test]
fn what_is_already_in_the_targets_format_crosses_and_the_rest_is_dropped() {
    let pdf = json!({ "type": "document", "source": { "type": "base64",
        "media_type": "application/pdf", "data": "JVBERi0=" } });
    let mut chat = OpenAiChat
        .decode_json(&json!({ "model": "m", "messages": [
        { "role": "user", "content": [{ "type": "text", "text": "read" },
            { "type": "file", "file": { "file_id": "file-x" } }] }] }))
        .expect("read");
    // A part in OpenAI's shape does not reach Anthropic.
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        sent.map(|v| v["messages"][0]["content"].clone()).ok(),
        Some(json!("read"))
    );
    // One rewritten into Anthropic's does, as it is.
    chat.messages[0].content[1] = Content::Native(AnthropicMessages::native(pdf.clone()));
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        sent.map(|v| v["messages"][0]["content"][1].clone()).ok(),
        Some(pdf)
    );
    // The same holds for the fields of a request.
    let thinking = json!({ "thinking": { "type": "enabled" } });
    let fields = thinking.as_object().cloned().unwrap_or_default();
    chat.native = OpenAiChat::native(fields.clone());
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert!(sent.expect("written").get("thinking").is_none());
    chat.native = AnthropicMessages::native(fields);
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        sent.map(|v| v["thinking"].clone()).ok(),
        Some(json!({ "type": "enabled" }))
    );
}

/// Fields tagged as another format's are refused in a request, as a
/// message's and a tool's are.
#[test]
fn fields_in_another_format_are_not_written_into_a_request() {
    let body = json!({ "model": "m", "messages": [{ "role": "user", "content": "hi" }],
        "tools": [{ "type": "function", "function": { "name": "f" } }] });
    let chat = OpenAiChat.decode_json(&body).expect("read");
    let thinking = json!({ "thinking": { "type": "enabled" } });
    let fields = thinking.as_object().cloned().unwrap_or_default();
    let mut foreign = chat.clone();
    foreign.native = AnthropicMessages::native(fields.clone());
    let mut message = chat.clone();
    message.messages[0].native = AnthropicMessages::native(fields.clone());
    let mut tool = chat.clone();
    tool.tools[0].native = AnthropicMessages::native(fields.clone());
    let mut role = chat.clone();
    role.messages[0].role = Role::Native(AnthropicMessages::native("critic"));
    for chat in [foreign, message, tool, role] {
        let sent = OpenAiChat.encode_request(&chat).map(Value::from);
        let sent = sent.expect("written").to_string();
        assert!(
            !sent.contains("thinking") && !sent.contains("critic"),
            "{sent}"
        );
    }
    // Tagged for this format, the same is written.
    let mut own = chat;
    own.native = OpenAiChat::native(fields);
    let sent = OpenAiChat.encode_request(&own).map(Value::from);
    assert_eq!(
        sent.map(|v| v["thinking"].clone()).ok(),
        Some(json!({ "type": "enabled" }))
    );
}

#[test]
fn a_stream_made_from_events_always_finishes() {
    let mut replies = vec![Output::start("x", "m")];
    replies.extend(text_events(0, "hi"));
    let out = stream_of(&replies, false).expect("a stream");
    assert!(out.contains("\"finish_reason\":\"stop\""), "{out}");
    assert!(out.ends_with("data: [DONE]\n\n"), "{out}");
}

#[test]
fn another_formats_events_are_dropped() {
    // What only a client of that format could read, a block's start or a
    // keep-alive alike.
    for kind in ["content_block_start", "ping"] {
        let other = Output::Native(AnthropicMessages::native(json!({ "type": kind })));
        let stream = stream_of(&[other], false).expect("a stream");
        assert!(!stream.contains(kind), "{stream}");
    }
}

// What a chunk has no place for is written beside the text.
#[test]
fn text_a_chunk_has_no_place_for_is_written_beside_it() {
    let (replies, _) = decode_all(&[
        "data: {\"id\":\"x\",\"choices\":[{\"index\":1,\"delta\":{\"content\":\"B\"}}]}\n\n",
    ]);
    let mut edited = replies;
    edited.extend(text_events(0, "note "));
    let out = stream_of(&edited, true).expect("a stream");
    assert!(
        out.contains("\"content\":\"note \"") && out.contains("\"index\":1"),
        "{out}"
    );
}

#[test]
fn a_whole_body_joins_every_text_and_keeps_calls() {
    let mut replies = vec![
        Output::start("x", "m"),
        Output::block_start(1, Block::Text),
        Output::text(1, "one "),
        Output::block_end(1),
        Output::block_start(2, Block::Text),
        Output::text(2, "two"),
        Output::block_end(2),
        Output::block_start(3, call("t", "f")),
        Output::block_end(3),
    ];
    let body = body_of(&replies).expect("a body");
    let message = &body["choices"][0]["message"];
    assert_eq!(message["content"], "one two");
    // A call with no arguments has none, as JSON.
    assert_eq!(message["tool_calls"][0]["function"]["arguments"], "{}");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
    // Reasoning is its `reasoning_content`.
    replies.extend([
        Output::block_start(0, Block::Reasoning),
        Output::reasoning(0, "hm"),
        Output::block_end(0),
    ]);
    let body = body_of(&replies).expect("a body");
    assert_eq!(body["choices"][0]["message"]["reasoning_content"], "hm");
    let stream = stream_of(&replies, false).expect("a stream");
    assert!(stream.contains("\"reasoning_content\":\"hm\""), "{stream}");
}

#[test]
fn streamed_refusals_and_logprobs_join_in_a_whole_body() {
    let (out, end) = decode_all(&[
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":null,\"refusal\":\"I'm sorry, \"},\"logprobs\":{\"content\":null,\"refusal\":[{\"token\":\"a\"}]}}]}\n\n",
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"refusal\":\"I can't help.\"},\"logprobs\":{\"content\":null,\"refusal\":[{\"token\":\"b\"}]}}]}\n\n",
        "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ]);
    assert!(end.is_ok());
    let body = body_of(&out).expect("a body");
    let choice = &body["choices"][0];
    assert_eq!(choice["message"]["refusal"], "I'm sorry, I can't help.");
    assert_eq!(choice["message"]["content"], Value::Null);
    let tokens = json!([{ "token": "a" }, { "token": "b" }]);
    assert_eq!(choice["logprobs"]["refusal"], tokens);
}

#[test]
fn reasoning_in_a_request_is_dropped_but_anthropics_thinking() {
    let mut chat = OpenAiChat
        .decode_json(&json!({ "model": "m", "messages": [
            { "role": "user", "content": "hi" },
            { "role": "assistant", "content": "ok" },
        ]}))
        .expect("read");
    chat.messages[1].content.insert(
        0,
        Content::Reasoning {
            text: "hm".into(),
            native: Native::default(),
        },
    );
    // OpenAI Chat has no field for it; Anthropic, which refuses thinking it
    // did not sign, leaves it out of an earlier turn.
    let sent = OpenAiChat.encode_request(&chat).map(Value::from);
    assert_eq!(
        sent.ok().map(|v| v["messages"][1].clone()),
        Some(json!({ "role": "assistant", "content": "ok" }))
    );
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        sent.ok().map(|v| v["messages"][1]["content"].clone()),
        Some(json!("ok"))
    );
    // Signed, it is Anthropic's thinking.
    chat.messages[1]
        .content
        .insert(1, Content::Signature("sig".into()));
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    let thinking = json!({ "type": "thinking", "thinking": "hm", "signature": "sig" });
    assert_eq!(
        sent.ok().map(|v| v["messages"][1]["content"][0].clone()),
        Some(thinking.clone())
    );
    // Anthropic's reply keeps its signature for a Responses client, which
    // has no form for thinking withheld, and both for Anthropic; Chat has
    // no place for either.
    let withheld = json!({ "type": "redacted_thinking", "data": "hidden" });
    let reply = json!({ "id": "m", "type": "message", "role": "assistant", "model": "c",
        "content": [thinking.clone(), withheld.clone(), { "type": "text", "text": "ok" }],
        "stop_reason": "end_turn", "usage": { "input_tokens": 1, "output_tokens": 1 } });
    let mut events = Vec::new();
    AnthropicMessages
        .decode_body(&reply, &mut events)
        .expect("events");
    let mut whole = Assembled::default();
    events
        .iter()
        .try_for_each(|e| whole.push(e))
        .expect("a reply");
    let message = OpenAiChat.encode_whole(&whole).expect("a body")["choices"][0]["message"].take();
    assert!(message.get("extra_content").is_none(), "{message}");
    let output = OpenAiResponses.encode_whole(&whole).expect("a body")["output"].take();
    assert_eq!(output[0]["encrypted_content"], "sig");
    assert_eq!(output.as_array().map(Vec::len), Some(2));
    chat.messages[1].content = whole.replay();
    let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        sent.ok().map(|v| v["messages"][1]["content"].clone()),
        Some(json!([thinking, withheld, { "type": "text", "text": "ok" }]))
    );
}

/// A block is any number unique in the response, such as a plugin's
/// own: chunks number calls in the order they open, and a whole body
/// joins blocks in the order they open.
#[test]
fn blocks_of_any_numbers_are_written_in_the_order_they_open() {
    let far = u32::MAX - 1;
    let replies = [
        Output::start("x", "m"),
        Output::block_start(far, Block::Text),
        Output::text(far, "one "),
        Output::block_end(far),
        Output::block_start(7, call("t", "f")),
        Output::block_start(2, Block::Text),
        Output::text(2, "two"),
        Output::arguments(7, "{}"),
        Output::block_end(2),
        Output::block_start(u32::MAX, call("u", "g")),
        Output::block_end(7),
        Output::block_end(u32::MAX),
    ];
    let stream = stream_of(&replies, false).expect("a stream");
    let deltas: Vec<Value> = chunks_of(&stream)
        .iter()
        .map(|c| c["choices"][0]["delta"].clone())
        .collect();
    assert_eq!(deltas[1], json!({ "content": "one " }));
    assert_eq!(deltas[2]["tool_calls"][0]["index"], 0);
    assert_eq!(deltas[4]["tool_calls"][0]["index"], 0);
    assert_eq!(deltas[5]["tool_calls"][0]["index"], 1);
    let body = body_of(&replies).expect("a body");
    let message = &body["choices"][0]["message"];
    assert_eq!(message["content"], "one two");
    assert_eq!(message["tool_calls"][1]["id"], "u");
}

#[test]
fn the_fault_says_message_and_type_the_provider_the_rest() {
    let details = json!({"message": "", "type": "https://x/p", "code": null, "native": 1});
    let fault =
        Fault::bad_request("m").with(Details(details.as_object().expect("error fields").clone()));
    let body = OpenAiChat::error_body(&fault);
    // The fault's words are the format's; the provider's `code` stays.
    let kept =
        json!({"message": "m", "type": "bad_request", "param": null, "code": null, "native": 1});
    assert_eq!(body["error"], kept);
}

#[test]
fn an_error_type_is_written_as_the_type_beside_the_code() {
    let fault = Fault::new("over the cap")
        .with(ErrorCode("key_usage_limit_exceeded".into()))
        .with(ErrorType("rate_limit_exceeded".into()));
    let error = &OpenAiChat::error_body(&fault)["error"];
    assert_eq!(
        (&error["type"], &error["code"]),
        (
            &json!("rate_limit_exceeded"),
            &json!("key_usage_limit_exceeded")
        )
    );
    let error = &OpenAiResponses::error_body(&fault)["error"];
    assert_eq!(
        (&error["type"], &error["code"]),
        (
            &json!("rate_limit_exceeded"),
            &json!("key_usage_limit_exceeded")
        )
    );
    // Its details cannot say the type: a provider's own `type` stays out.
    let details = json!({"type": "invalid_request_error"});
    let fault = fault.with(Details(details.as_object().expect("error fields").clone()));
    assert_eq!(
        OpenAiChat::error_body(&fault)["error"]["type"],
        "rate_limit_exceeded"
    );
}

#[test]
fn a_plugins_fault_takes_one_shape_on_every_path() {
    let details = json!({"message": "x", "type": 5, "code": 7, "param": 3, "category": "pii"});
    let fault = Fault::new("pii")
        .with(ErrorCode("blocked".into()))
        .with(Status(StatusCode::FORBIDDEN))
        .with(Details(details.as_object().expect("error fields").clone()));
    let body = OpenAiChat::error_body(&fault);
    // OpenAI's `code` and `param` are strings: a number is not kept.
    let kept = json!({"message": "pii", "type": "blocked", "param": null, "code": "blocked", "category": "pii"});
    assert_eq!(body["error"], kept);
    // A string, as OpenAI's own errors give, is kept.
    let details = json!({"param": "messages", "code": "context_length_exceeded"});
    let fault = Fault::bad_request("too long")
        .with(Details(details.as_object().expect("error fields").clone()));
    let error = &OpenAiChat::error_body(&fault)["error"];
    assert_eq!(
        (&error["param"], &error["code"]),
        (&json!("messages"), &json!("context_length_exceeded"))
    );
}

#[test]
fn stop_after_a_tool_call_finishes_as_tool_use() {
    // A call forced by `tool_choice` finishes as "stop" at OpenAI.
    let body = json!({
        "id": "c1", "object": "chat.completion", "model": "m",
        "choices": [{ "index": 0, "finish_reason": "stop", "message": {
            "role": "assistant", "content": null,
            "tool_calls": [{ "id": "call_1", "type": "function",
                "function": { "name": "echo", "arguments": "{}" } }] } }],
    });
    let finish = |out: Vec<Output>| {
        out.into_iter().find_map(|o| match o {
            Output::Finish(f) => Some(f),
            _ => None,
        })
    };
    assert_eq!(finish(decode_body(&body)), Some(Finish::ToolUse));

    let chunk = |delta: Value, reason: Value| {
        let c = json!({ "id": "c1", "model": "m", "choices": [
            { "index": 0, "delta": delta, "finish_reason": reason }] });
        format!("data: {c}\n\n")
    };
    let call = json!({ "tool_calls": [{ "index": 0, "id": "call_1", "type": "function",
        "function": { "name": "echo", "arguments": "{}" } }] });
    let (out, end) = decode_all(&[
        &chunk(call, Value::Null),
        &chunk(json!({}), "stop".into()),
        "data: [DONE]\n\n",
    ]);
    assert!(end.is_ok());
    assert_eq!(finish(out), Some(Finish::ToolUse));

    // Without a call, "stop" stays a stop.
    let (out, _) = decode_all(&[
        &chunk(json!({ "content": "hi" }), "stop".into()),
        "data: [DONE]\n\n",
    ]);
    assert_eq!(finish(out), Some(Finish::Stop));
}

/// Regression: a tool call's own fields were lost when the call was
/// replayed, as a tool loop's next step does. Its signature is the kind's,
/// written back where it was read from.
#[test]
fn a_tool_calls_own_fields_are_kept_when_it_is_replayed() {
    let extra = json!({ "google": { "thought_signature": "s" }, "other": 1 });
    let v = json!({ "id": "c", "model": "m", "choices": [{ "index": 0, "finish_reason": "tool_calls",
        "message": { "role": "assistant", "content": null, "tool_calls": [{
            "id": "call_1", "type": "function", "extra_content": extra,
            "function": { "name": "f", "arguments": "{}" } }] } }] });
    let mut whole = Assembled::default();
    for event in decode_body(&v) {
        whole.push(&event).expect("folds");
    }
    let replayed = whole.replay();
    assert_eq!(replayed[1], Content::Signature("s".into()));
    let native = replayed.iter().find_map(|part| match part {
        Content::ToolCall { native, .. } => OpenAiChat::value(native),
        _ => None,
    });
    let native = native.expect("the call's fields");
    assert_eq!(native["extra_content"], json!({ "other": 1 }));
    // Written again for this format, the call carries them and its signature.
    let mut message = Message::new(respan_gateway_conversation::Role::Assistant, "");
    message.content = replayed;
    let request = Input::new([
        Message::new(respan_gateway_conversation::Role::User, "hi"),
        message,
    ]);
    let body = OpenAiChat.encode_request(&request).expect("a request");
    let call = &body["messages"][1]["tool_calls"][0];
    assert_eq!(call["extra_content"], extra, "{body:?}");
}

#[test]
fn efforts_above_high_are_written_verbatim_or_as_the_nearest() {
    use crate::gemini::GeminiGenerate;
    use crate::responses::OpenAiResponses;
    use respan_gateway_conversation::{Effort, Reasoning};
    let (name, effort) = ("xhigh", Effort::XHigh);
    let body = json!({ "model": "m", "max_tokens": 64, "reasoning_effort": name,
        "messages": [{ "role": "user", "content": "hi" }] });
    let mut chat = OpenAiChat.decode_json(&body).expect("read");
    assert_eq!(
        chat.options.reasoning.as_ref().and_then(|r| r.effort),
        Some(effort)
    );
    assert!(chat.native.is_empty(), "{name}");
    // An ask for a summary too, which only Responses has a field for.
    chat.options.reasoning.as_mut().expect("an effort").summary = Some(true);
    let chat_sent = OpenAiChat.encode_request(&chat).map(Value::from);
    assert_eq!(
        chat_sent.ok().map(|v| v["reasoning_effort"].clone()),
        Some(json!(name))
    );
    let responses = OpenAiResponses.encode_request(&chat).map(Value::from);
    assert_eq!(
        responses.ok().map(|v| v["reasoning"].clone()),
        Some(json!({ "effort": name, "summary": "auto" }))
    );
    let anthropic = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        anthropic.ok().map(|v| v["output_config"].clone()),
        Some(json!({ "effort": name }))
    );
    // Gemini's highest thinking level is `XHIGH`.
    let gemini = GeminiGenerate.encode_request(&chat).map(Value::from);
    let level = gemini
        .ok()
        .map(|v| v["generationConfig"]["thinkingConfig"].clone());
    assert_eq!(
        level.map(|t| t["thinkingLevel"].clone()),
        Some(json!(name.to_ascii_uppercase()))
    );
    // A budget is the effort nearest it, and an effort beside it wins.
    chat.options.reasoning = Some(Reasoning::budget(1024));
    let sent = |chat: &Input| {
        OpenAiChat
            .encode_request(chat)
            .map(|v| v["reasoning_effort"].clone())
    };
    assert_eq!(sent(&chat).ok(), Some(json!("low")));
    chat.options.reasoning.as_mut().expect("a budget").effort = Some(Effort::High);
    assert_eq!(sent(&chat).ok(), Some(json!("high")));
}

/// What vendors of Chat Completions add to a message: dropped by another
/// format, written back as it came by this one.
#[test]
fn a_messages_vendor_fields_are_dropped_by_another_format_and_kept_by_this_one() {
    let fields = [
        ("name", json!("bot")),
        ("reasoning_content", json!("hm")),
        ("reasoning", json!("hm")),
        (
            "reasoning_details",
            json!([{ "type": "reasoning.text", "text": "hm", "format": "anthropic-claude-v1" }]),
        ),
        (
            "thinking_blocks",
            json!([{ "type": "thinking", "thinking": "hm", "signature": "sig" }]),
        ),
        ("cache_control", json!({ "type": "ephemeral" })),
    ];
    for (key, value) in fields {
        let mut assistant = json!({ "role": "assistant", "content": "ok" });
        assistant[key] = value.clone();
        let body = json!({ "model": "m", "messages": [
            { "role": "user", "content": "hi" },
            assistant,
            { "role": "user", "content": "more" },
        ]});
        let chat = OpenAiChat.decode_json(&body).expect("read");
        let sent = OpenAiResponses.encode_request(&chat).map(Value::from);
        let input = sent.map(|v| v["input"][1].clone()).ok();
        assert_eq!(
            input,
            Some(json!({ "role": "assistant", "content": "ok" })),
            "{key}"
        );
        let sent = AnthropicMessages.encode_request(&chat).map(Value::from);
        let message = sent.map(|v| v["messages"][1].clone()).ok();
        assert_eq!(
            message,
            Some(json!({ "role": "assistant", "content": "ok" })),
            "{key}"
        );
        let back = written(body.clone(), |_| {}).ok();
        assert_eq!(
            back.map(|v| v["messages"][1][key].clone()),
            Some(value),
            "{key}"
        );
    }
    // A message's cache marker stays its own field, which a plugin can move
    // onto a part, and Gemini drops it too.
    let body = json!({ "model": "m", "messages": [
        { "role": "user", "content": "hi", "cache_control": { "type": "ephemeral" } },
    ]});
    let chat = OpenAiChat.decode_json(&body).expect("read");
    let fields = OpenAiChat::fields(&chat.messages[0].native);
    assert_eq!(
        fields.get("cache_control"),
        Some(&json!({ "type": "ephemeral" }))
    );
    let sent = GeminiGenerate.encode_request(&chat).map(Value::from);
    let content = sent.map(|v| v["contents"][0].clone()).ok();
    assert_eq!(
        content,
        Some(json!({ "role": "user", "parts": [{ "text": "hi" }] }))
    );
    let sent = OpenAiResponses.encode_request(&chat).map(Value::from);
    let input = sent.map(|v| v["input"][0].clone()).ok();
    assert_eq!(input, Some(json!({ "role": "user", "content": "hi" })));
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body));
    // On a user's message too, and on a tool result's.
    let body = json!({ "model": "m", "messages": [
        { "role": "user", "name": "alice", "content": "hi" },
        { "role": "assistant", "content": null, "tool_calls": [
            { "id": "t", "type": "function", "function": { "name": "f", "arguments": "{}" } }] },
        { "role": "tool", "tool_call_id": "t", "name": "f", "content": "42" },
    ]});
    let chat = OpenAiChat.decode_json(&body).expect("read");
    assert!(OpenAiResponses.encode_request(&chat).is_ok());
    assert!(AnthropicMessages.encode_request(&chat).is_ok());
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body));
    // Gemini answers both calls of a turn in one content, beside a named
    // system message; signatures in `extra_content` are the parts', and a
    // first call without one takes the placeholder.
    let google = |s: &str| json!({ "google": { "thought_signature": s } });
    let body = json!({ "model": "gemini-3-flash-preview", "messages": [
        { "role": "system", "name": "ops", "content": "be brief" },
        { "role": "user", "content": "hi" },
        { "role": "assistant", "content": "ok", "extra_content": google("m"), "tool_calls": [
            { "id": "t", "type": "function", "function": { "name": "f", "arguments": "{}" },
              "extra_content": google("s") },
            { "id": "u", "type": "function", "function": { "name": "g", "arguments": "{}" } }] },
        { "role": "tool", "tool_call_id": "t", "name": "f", "content": "1" },
        { "role": "tool", "tool_call_id": "u", "name": "g", "content": "2" },
        { "role": "assistant", "content": null, "tool_calls": [
            { "id": "v", "type": "function", "function": { "name": "f", "arguments": "{}" } }] },
    ]});
    let chat = OpenAiChat.decode_json(&body).expect("read");
    // Chat to Chat, each signature is written back where it was read.
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body));
    let sent = GeminiGenerate.encode_request(&chat).map(Value::from);
    let contents = sent.map(|v| v["contents"].clone()).unwrap_or_default();
    assert_eq!(contents.as_array().map(Vec::len), Some(4), "{contents}");
    assert_eq!(contents[2]["parts"].as_array().map(Vec::len), Some(2));
    let signatures = |c: &Value| {
        c["parts"].as_array().map(|p| {
            p.iter()
                .map(|p| p["thoughtSignature"].clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        signatures(&contents[1]),
        Some(vec![json!("m"), json!("s"), Value::Null])
    );
    assert_eq!(
        signatures(&contents[3]),
        Some(vec![json!(SIGNATURE_PLACEHOLDER)])
    );
}

/// Regression: an OpenAI-shaped reseller of Anthropic models finishes a
/// refusal as "refusal"; read as a native reason, no other format could write
/// it and the response failed as a 502.
#[test]
fn a_refusal_finish_is_a_filtered_response() {
    let finish = |out: Vec<Output>| {
        out.into_iter().find_map(|o| match o {
            Output::Finish(f) => Some(f),
            _ => None,
        })
    };
    let body = json!({ "id": "c1", "object": "chat.completion", "model": "m",
        "choices": [{ "index": 0, "finish_reason": "refusal",
            "message": { "role": "assistant", "content": "I can't help with that." } }] });
    let out = decode_body(&body);
    assert_eq!(finish(out.clone()), Some(Finish::Filtered));
    let written = body_of(&out).expect("writes");
    assert_eq!(written["choices"][0]["finish_reason"], "content_filter");

    let chunk = json!({ "id": "c1", "model": "m", "choices": [{ "index": 0,
        "delta": { "content": "no" }, "finish_reason": "refusal" }] });
    let (out, end) = decode_all(&[&format!("data: {chunk}\n\n"), "data: [DONE]\n\n"]);
    assert!(end.is_ok());
    assert_eq!(finish(out), Some(Finish::Filtered));
}

/// A reply sent back as history, with its empty response fields and LiteLLM's
/// `provider_specific_fields`, crosses to another format.
#[test]
fn a_reply_sent_back_as_history_crosses_to_another_format() {
    let call =
        json!([{ "id": "t", "type": "function", "function": { "name": "f", "arguments": "{}" } }]);
    let body = json!({ "model": "m", "messages": [
        { "role": "user", "content": "hi" },
        { "role": "assistant", "content": null, "tool_calls": call, "refusal": null,
          "annotations": [], "audio": null, "function_call": null,
          "provider_specific_fields": { "x": 1 } },
        { "role": "tool", "tool_call_id": "t", "content": "42" },
    ]});
    let chat = OpenAiChat.decode_json(&body).expect("read");
    let sent = OpenAiResponses.encode_request(&chat).map(Value::from);
    assert_eq!(
        sent.map(|v| v["input"][1]["type"].clone()).ok(),
        Some(json!("function_call"))
    );
    assert!(AnthropicMessages.encode_request(&chat).is_ok());
    let back = written(body, |_| {}).ok().map(|v| v["messages"][1].clone());
    assert_eq!(
        back.as_ref().map(|m| m["provider_specific_fields"].clone()),
        Some(json!({ "x": 1 }))
    );
    assert_eq!(back.map(|m| m.get("refusal").is_none()), Some(true));
}

#[test]
fn a_providers_reasoning_beyond_its_output_stays_within_it() {
    let read = usage_of(&json!({
        "prompt_tokens": 15, "completion_tokens": 76,
        "completion_tokens_details": { "reasoning_tokens": 87 },
    }))
    .expect("read");
    let usage = respan_gateway_conversation::Totals::default().increment(&read);
    assert_eq!((usage.reasoning_tokens, usage.output_tokens), (76, 76));
    assert!(check_usage(&usage, USAGE).is_ok());
}

#[test]
fn reasoning_a_total_proves_separate_is_added_to_the_output() {
    // Separate with total_tokens == prompt + completion + reasoning (completion = 0).
    let raw_zero = json!({
        "prompt_tokens": 10, "completion_tokens": 0, "total_tokens": 510,
        "completion_tokens_details": { "reasoning_tokens": 500 },
    });
    let unary = usage_of(&raw_zero).expect("read");
    assert_eq!((unary.output_tokens, unary.reasoning_tokens), (500, 500));
    let streamed = respan_gateway_conversation::Totals::default().increment(&unary);
    assert_eq!(
        (streamed.output_tokens, streamed.reasoning_tokens),
        (500, 500)
    );
    assert!(check_usage(&streamed, USAGE).is_ok());

    // Separate with total_tokens == prompt + completion + reasoning (completion > 0).
    let raw_split = json!({
        "prompt_tokens": 10, "completion_tokens": 50, "total_tokens": 260,
        "completion_tokens_details": { "reasoning_tokens": 200 },
    });
    let split = usage_of(&raw_split).expect("read");
    assert_eq!((split.output_tokens, split.reasoning_tokens), (250, 200));
    let split_streamed = respan_gateway_conversation::Totals::default().increment(&split);
    assert_eq!(
        (
            split_streamed.output_tokens,
            split_streamed.reasoning_tokens
        ),
        (250, 200)
    );

    // Inclusive: total_tokens == prompt + completion (reasoning is already inside completion).
    let raw_inclusive = json!({
        "prompt_tokens": 10, "completion_tokens": 250, "total_tokens": 260,
        "completion_tokens_details": { "reasoning_tokens": 200 },
    });
    let inclusive = usage_of(&raw_inclusive).expect("read");
    assert_eq!(
        (inclusive.output_tokens, inclusive.reasoning_tokens),
        (250, 200)
    );
}

#[test]
fn media_that_does_not_decode_is_refused_and_unusual_base64_is_read() {
    let read = |part: Value| {
        let body = json!({"model": "m", "messages": [{"role": "user", "content": [part]}]});
        OpenAiChat.decode_request(Bytes::from(body.to_string()))
    };
    let image = |url: &str| json!({"type": "image_url", "image_url": {"url": url}});
    let audio_as = |data: &str, format: &str| json!({"type": "input_audio", "input_audio": {"data": data, "format": format}});
    let audio = |data: &str| audio_as(data, "wav");
    let file = |data: &str| json!({"type": "file", "file": {"file_data": data}});
    let hello = |mime: &'static str| Ok((mime, b"hello".to_vec()));
    let cases = [
        (image("data:image/png;base64,aGVsbG8"), hello("image/png")),
        (
            image("data:image/png;BASE64,aGVs%0AbG8="),
            hello("image/png"),
        ),
        (
            image("data:image/png;base64;x=y,aGVsbG9="),
            hello("image/png"),
        ),
        (
            image("data:image/svg+xml,%3Csvg%2F%3E"),
            Ok(("image/svg+xml", b"<svg/>".to_vec())),
        ),
        (audio("aGVsbG8"), hello("audio/wav")),
        (
            file("data:application/pdf;base64,aGVsbG8="),
            hello("application/pdf"),
        ),
        (
            image("data:image/png;base64,not*base64!"),
            Err("`image_url.url` is not valid base64"),
        ),
        (
            audio("not*base64!"),
            Err("`input_audio.data` is not valid base64"),
        ),
        (
            file("data:application/pdf;base64,%%%"),
            Err("`file.file_data` is not valid base64"),
        ),
        (
            file("aGVsbG8="),
            Err("`file.file_data` must be a `data:` URL"),
        ),
        (
            image("data:image/png;base64"),
            Err("`image_url.url` is a `data:` URL with no data"),
        ),
        (audio_as("aGVsbG8=", "flac"), hello("audio/flac")),
        (
            json!({"type": "input_audio", "input_audio": {"data": "aGVsbG8="}}),
            Err("`input_audio.format` is required"),
        ),
    ];
    let media = |chat: &Input| match chat.messages[0].content.first() {
        Some(Content::Image(m) | Content::Audio(m) | Content::Document(m)) => match &m.source {
            MediaSource::Bytes(bytes) => (m.mime_type.clone(), bytes.to_vec()),
            other => panic!("{other:?}"),
        },
        Some(Content::ToolResult { content, .. }) => match content.first() {
            Some(Content::Image(m)) => match &m.source {
                MediaSource::Bytes(bytes) => (m.mime_type.clone(), bytes.to_vec()),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    for (part, read_as) in cases {
        let said = part.to_string();
        match (read(part), read_as) {
            (Ok(chat), Ok((mime, expected))) => {
                assert_eq!(media(&chat), (mime.to_owned(), expected), "{said}")
            }
            (Err(fault), Err(refusal)) => assert_eq!(fault.message(), refusal, "{said}"),
            (read, _) => panic!("{said}: {read:?}"),
        }
    }
}

/// A reply, with or without a call the gateway ran and its result between
/// its texts.
fn reply_with_steps(ran: bool) -> Vec<Output> {
    let mut events = vec![Output::start("c1", "gpt")];
    events.extend(text_events(0, "Looking."));
    if ran {
        let call = Block::GatewayCall {
            id: "call_1".into(),
            name: "gh__search".into(),
        };
        let result = Block::ToolResult {
            id: "call_1".into(),
            is_error: false,
        };
        events.extend([
            Output::block_start(1, call),
            Output::arguments(1, "{}"),
            Output::block_end(1),
            Output::block_start(2, result),
            Output::result(2, "found"),
            Output::block_end(2),
        ]);
    }
    events.extend(text_events(3, "Done."));
    events.push(Output::usage(Usage::new(3, 2)));
    events.push(Output::finished(Finish::Stop));
    events
}

/// Chat has no place for a result in a response: a client of it gets what it
/// got before the gateway's calls were shown.
#[test]
fn a_call_the_gateway_ran_and_its_result_are_left_out() {
    let timeless = |mut v: Value| {
        if let Some(fields) = v.as_object_mut() {
            fields.remove("created");
        }
        v
    };
    let chunks = |ran| {
        let stream = stream_of(&reply_with_steps(ran), true).expect("a stream");
        chunks_of(&stream)
            .into_iter()
            .map(timeless)
            .collect::<Vec<_>>()
    };
    assert_eq!(chunks(true), chunks(false));
    let body = |ran| timeless(body_of(&reply_with_steps(ran)).expect("a body"));
    assert_eq!(body(true), body(false));
}

#[test]
fn compatible_filter_finish_reasons_fall_back_to_filtered() {
    for reason in ["sensitive", "content_filtered", "guardrail_intervened"] {
        let finish = finish_of(reason);
        assert!(finish.is_filtered(), "{reason}: {finish:?}");
        assert_eq!(finish.canonical(), Some(&Finish::Filtered));
    }
    assert_eq!(finish_of("stop"), Finish::Stop);
}

#[test]
fn choice_level_error_body_is_returned_as_an_error() {
    let mut decoder = OpenAiDecoder::new();
    let mut out = Vec::new();
    let body = json!({
        "id": "gen-1",
        "choices": [{
            "index": 0,
            "finish_reason": "error",
            "message": { "role": "assistant", "content": "" },
            "error": { "code": 502, "message": "upstream failed" }
        }]
    });
    let err = decoder
        .body(&body, &mut out)
        .expect_err("choice error must fail");
    assert!(err.message().contains("upstream failed"), "{err}");
    let came = err
        .get::<respan_gateway_http_faults::ProviderError>()
        .expect("the answer as it came");
    assert!(String::from_utf8_lossy(came.0.body()).contains("upstream failed"));
}

#[test]
fn non_include_usage_stream_options_survive_round_trip_only_when_streaming() {
    let body = json!({
        "model": "m",
        "stream": true,
        "stream_options": { "include_obfuscation": false, "include_usage": true },
        "messages": [{ "role": "user", "content": "hi" }]
    });
    let chat = OpenAiChat
        .decode_request(Bytes::from(body.to_string()))
        .expect("decode");
    let mut streaming: Map<String, Value> = OpenAiChat.encode_request(&chat).expect("encode");
    streaming.insert("stream".into(), true.into());
    OpenAiChat::prepare_call(&mut streaming);
    assert_eq!(
        streaming.get("stream_options"),
        Some(&json!({ "include_obfuscation": false, "include_usage": true }))
    );

    let mut non_streaming: Map<String, Value> = OpenAiChat.encode_request(&chat).expect("encode");
    OpenAiChat::prepare_call(&mut non_streaming);
    assert!(non_streaming.get("stream_options").is_none());

    non_streaming.insert("stream".into(), false.into());
    non_streaming.insert(
        "stream_options".into(),
        json!({ "include_obfuscation": false }),
    );
    OpenAiChat::prepare_call(&mut non_streaming);
    assert!(non_streaming.get("stream_options").is_none());
}
