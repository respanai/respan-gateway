use super::*;
use crate::anthropic::AnthropicMessages;
use crate::schema::tests::assert_same;
use crate::schema::{Own, Schema};

use respan_gateway_http::bytes::{Bytes, BytesMut};

use crate::openai::OpenAiChat;
use respan_gateway_conversation::{MediaSource, ToolChoice};
use respan_gateway_http::http::{HeaderValue, header::CONTENT_TYPE};

/// The events of `events`, each decoded in turn.
fn decode(events: &[&str]) -> Vec<Output> {
    let mut reader = AnthropicDecoder::default();
    let mut out = Vec::new();
    for e in events {
        let _ = reader.event(Bytes::from(e.to_string()), &mut out);
    }
    out
}

/// The events of a whole body.
fn decode_body(v: &Value) -> Vec<Output> {
    let mut out = Vec::new();
    AnthropicDecoder::default()
        .body(v, &mut out)
        .expect("a whole response");
    out
}

/// `replies` as a stream, whole.
fn stream_of(replies: &[Output]) -> Result<String, Fault> {
    let mut enc = EventStream::default();
    let mut out = BytesMut::new();
    for reply in replies {
        enc.encode_into(reply, &mut out)?;
    }
    enc.end_into(&Ok(()), &mut out)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The JSON of each event of a stream.
fn stream_events(stream: &str) -> Vec<Value> {
    let data = stream
        .split("\n\n")
        .filter_map(|e| e.lines().find_map(|l| l.strip_prefix("data: ")));
    data.filter_map(|d| serde_json::from_str(d).ok()).collect()
}

/// `replies` as a whole body.
fn body_of(replies: &[Output]) -> Result<Value, Fault> {
    let mut whole = Assembled::default();
    replies.iter().try_for_each(|r| whole.push(r))?;
    AnthropicMessages.encode_whole(&whole)
}

fn call(id: &str, name: &str) -> Block {
    Block::ToolCall {
        id: id.into(),
        name: name.into(),
    }
}

/// A block is any number unique in the response, such as a plugin's
/// own: each takes the next index as it opens on the wire.
#[test]
fn blocks_of_any_numbers_take_indexes_in_the_order_they_open() {
    let far = u32::MAX - 1;
    let replies = [
        Output::start("x", "m"),
        Output::block_start(far, Block::Reasoning),
        Output::reasoning(far, "hm"),
        Output::block_end(far),
        Output::block_start(7, Block::Text),
        Output::text(7, "hi"),
        Output::block_end(7),
        Output::block_start(u32::MAX, call("t", "f")),
        Output::block_end(u32::MAX),
    ];
    let stream = stream_of(&replies).expect("a stream");
    let starts: Vec<Value> = stream_events(&stream)
        .into_iter()
        .filter(|e| e["type"] == "content_block_start")
        .map(|e| json!([e["index"], e["content_block"]["type"]]))
        .collect();
    let expected = json!([[0, "thinking"], [1, "text"], [2, "tool_use"]]);
    assert_eq!(Value::from(starts), expected);
    let body = body_of(&replies).expect("a body");
    let kinds: Vec<&Value> = body["content"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| &b["type"])
        .collect();
    assert_eq!(kinds, ["thinking", "text", "tool_use"]);
}

fn text_events(block: u32, text: &str) -> Vec<Output> {
    vec![
        Output::block_start(block, Block::Text),
        Output::text(block, text),
        Output::block_end(block),
    ]
}

/// The client's `body` as the conversation it says, with `edit` made,
/// written as a request.
fn written(body: Value, edit: impl FnOnce(&mut Input)) -> Result<Value, Fault> {
    let mut chat = AnthropicMessages.decode_request(Bytes::from(body.to_string()))?;
    edit(&mut chat);
    Ok(AnthropicMessages.encode_request(&chat)?.into())
}

#[test]
fn an_edited_tool_call_and_result_keep_their_blocks() {
    let marker = json!({ "type": "ephemeral" });
    let body = json!({ "model": "c", "max_tokens": 5,
    "tools": [{ "name": "lookup", "input_schema": { "type": "object" }, "cache_control": marker }],
    "tool_choice": { "type": "tool", "name": "lookup", "disable_parallel_tool_use": true },
    "messages": [
        { "role": "user", "content": "find bob" },
        { "role": "assistant", "content": [
            { "type": "tool_use", "id": "t1", "name": "lookup", "input": { "email": "bob@x.io" } },
        ] },
        { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "t1", "content": "bob@x.io is Bob" },
        ] },
    ]});
    let chat = AnthropicMessages.decode_json(&body).expect("read");
    assert_eq!(
        AnthropicMessages::fields(&chat.tools[0].native).get("cache_control"),
        Some(&marker)
    );
    assert_eq!(
        chat.options.tool_choice,
        Some(ToolChoice::Tool("lookup".into()))
    );
    assert_eq!(chat.options.parallel_tool_calls, Some(false));
    assert_eq!(
        chat.messages[2].content,
        [Content::tool_result(
            "t1",
            vec!["bob@x.io is Bob".into()],
            false
        )]
    );
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body.clone()));
    let edited = written(body.clone(), |c| {
        for part in c.messages.iter_mut().flat_map(|m| &mut m.content) {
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
    });
    let mut expected = body;
    expected["messages"][1]["content"][0]["input"] = json!({ "email": "<EMAIL_1>" });
    expected["messages"][2]["content"][0]["content"] = "<EMAIL_1> is Bob".into();
    assert_eq!(edited.ok(), Some(expected));
}

#[test]
fn a_request_round_trips_through_a_conversation() {
    let body = json!({
        "model": "claude",
        "max_tokens": 10,
        "system": [{ "type": "text", "text": "be brief" }],
        "messages": [{ "role": "user", "content": "hi" }],
        "stop_sequences": ["x"],
    });
    assert_eq!(
        written(body, |_| {}).ok(),
        Some(json!({
            "model": "claude",
            "max_tokens": 10,
            "system": "be brief",
            "messages": [{ "role": "user", "content": "hi" }],
            "stop_sequences": ["x"],
        }))
    );
}

#[test]
fn the_metadata_user_id_is_the_user() {
    let body = json!({ "model": "c", "max_tokens": 5,
        "metadata": { "user_id": "bob@x.io" },
        "messages": [{ "role": "user", "content": "hi" }] });
    let chat = AnthropicMessages.decode_json(&body).expect("read");
    assert_eq!(chat.user.as_deref(), Some("bob@x.io"));
    assert_eq!(written(body.clone(), |_| {}).ok(), Some(body.clone()));
    let redacted = written(body.clone(), |c| c.user = Some("[x]".into()));
    let metadata = redacted.ok().map(|v| v["metadata"].clone());
    assert_eq!(metadata, Some(json!({ "user_id": "[x]" })));
    let removed = written(body, |c| c.user = None);
    assert_eq!(removed.ok().map(|v| v.get("metadata").cloned()), Some(None));
}

#[test]
fn a_count_written_as_a_whole_float_counts_and_any_other_is_refused() {
    let floats = usage_of(&json!({ "input_tokens": 12.0, "output_tokens": 3 }));
    let floats = floats.expect("a whole float is a count");
    assert_eq!(floats.input_tokens, 12);
    assert_eq!(floats.output_tokens, 3);
    for bad in [json!(1.5), json!(-1), json!("7")] {
        let refused = usage_of(&json!({ "input_tokens": 1, "output_tokens": bad }));
        assert!(
            refused.is_err_and(|f| f.is(respan_gateway_core::FaultKind::Provider)),
            "{bad}"
        );
    }
    let none = usage_of(&json!({ "input_tokens": null })).expect("null says none");
    assert!(none.is_empty());
}

#[test]
fn input_usage_counts_cache_reads_and_writes() {
    let u = usage_of(&json!({
        "input_tokens": 3,
        "cache_read_input_tokens": 10,
        "cache_creation_input_tokens": 2,
        "output_tokens": 1,
    }))
    .expect("whole counts");
    assert_eq!(u.input_tokens, 15);
    assert_eq!(u.cached_input_tokens, 10);
    assert_eq!(u.output_tokens, 1);
}

#[test]
fn stream_usage_is_counted_once_and_thinking_is_reasoning() {
    let out = decode(&[
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"c\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"x\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hm\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"si\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"g\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":5,\"output_tokens\":7}}\n\n",
    ]);
    let mut total = Usage::default();
    for r in &out {
        if let Output::Usage(u) = r {
            total += u;
        }
    }
    assert_eq!(total.input_tokens, 5);
    assert_eq!(total.output_tokens, 7);
    assert!(out.contains(&Output::reasoning(1, "hm")));
    // A signature in pieces is one.
    assert!(out.contains(&Output::signature(Some(1), "sig")));
}

#[test]
fn a_thinking_delta_of_progress_alone_is_written_as_it_was_read() {
    let start = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"c\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n";
    let open = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n";
    let progress = json!({ "type": "thinking_delta", "thinking": "", "estimated_tokens": 50 });
    let event = json!({ "type": "content_block_delta", "index": 0, "delta": progress });
    let said = format!("event: content_block_delta\ndata: {event}\n\n");
    let out = decode(&[start, open, &said]);
    assert!(!out.contains(&Output::reasoning(0, "")));
    let stream = stream_of(&out).expect("writable");
    assert!(stream_events(&stream).contains(&event));
}

#[test]
fn an_event_it_cannot_read_is_content_filters_see() {
    let out = decode(&[
        "event: future\ndata: {\"type\":\"future\",\"text\":\"secret\"}\n\n",
        "data: not json\n\n",
        "event: ping\ndata: {\"type\":\"ping\"}\n\n",
        ": a comment\n\n",
    ]);
    // A comment says nothing; the others are events of this format.
    assert_same::<AnthropicMessages>(
        &out,
        &[
            Output::Native(AnthropicMessages::native(
                json!({ "type": "future", "text": "secret" }),
            )),
            Output::Native(AnthropicMessages::native("not json")),
            Output::Native(AnthropicMessages::native(json!({ "type": "ping" }))),
        ],
    );
    assert!(out.iter().all(|r| !r.is_content()));
}

#[test]
fn text_a_block_opens_with_is_text() {
    let out = decode(&[
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"text\",\"text\":\"Well, \"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    ]);
    assert_eq!(
        out,
        [
            Output::block_start(2, Block::Text),
            Output::text(2, "Well, "),
            // An empty text opens a block that says nothing yet.
            Output::block_start(3, Block::Text),
        ]
    );
}

#[test]
fn a_system_message_goes_in_the_system_prompt_only_before_the_conversation() {
    let mut chat = Input::new([
        Message::new(Role::System, "be brief"),
        Message::new(Role::User, "hi"),
    ]);
    let v = AnthropicMessages.encode_request(&chat).map(Value::from);
    let v = v.unwrap_or_default();
    assert_eq!(v["system"], "be brief");
    assert_eq!(v["messages"], json!([{ "role": "user", "content": "hi" }]));
    // A later one is a user's, which Anthropic joins to the turn before it.
    chat.messages.push(Message::new(Role::System, "later"));
    let v = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        v.unwrap_or_default()["messages"][1],
        json!({ "role": "user", "content": "later" })
    );
}

#[test]
fn an_inline_system_message_keeps_its_place_in_openai_chat() {
    let body = json!({
        "model": "claude", "max_tokens": 10, "system": "be brief",
        "messages": [
            { "role": "user", "content": "hi" },
            { "role": "system", "content": [{ "type": "text", "text": "use the repo" }] },
            { "role": "assistant", "content": "hello" },
        ],
    });
    let chat = AnthropicMessages
        .decode_json(&body)
        .expect("an inline system message can be read");
    let translated = crate::openai::OpenAiChat
        .encode_request(&chat)
        .expect("an inline system message can be written as OpenAI Chat");
    assert_eq!(
        translated["messages"],
        json!([
            { "role": "system", "content": "be brief" },
            { "role": "user", "content": "hi" },
            { "role": "system", "content": "use the repo" },
            { "role": "assistant", "content": "hello" },
        ])
    );
}

#[test]
fn an_inline_system_message_keeps_its_role_and_fields_in_anthropic() {
    let body = json!({
        "model": "claude", "max_tokens": 10, "system": "be brief",
        "messages": [
            { "role": "user", "content": "hi" },
            {
                "role": "system",
                "content": [{ "type": "text", "text": "use the repo" }],
                "output_config": { "effort": "high" }
            },
            { "role": "assistant", "content": "hello" },
        ],
    });
    let translated = written(body.clone(), |_| {}).expect("inline system stays in messages");
    assert_eq!(translated["system"], json!("be brief"));
    assert_eq!(
        translated["messages"],
        json!([
            { "role": "user", "content": "hi" },
            {
                "role": "system",
                "content": "use the repo",
                "output_config": { "effort": "high" }
            },
            { "role": "assistant", "content": "hello" },
        ])
    );

    let chat = AnthropicMessages
        .decode_json(&body)
        .expect("inline system message can be read");
    let openai = OpenAiChat
        .encode_request(&chat)
        .expect("inline system message translates to OpenAI Chat");
    assert_eq!(
        openai["messages"],
        json!([
            { "role": "system", "content": "be brief" },
            { "role": "user", "content": "hi" },
            { "role": "system", "content": "use the repo" },
            { "role": "assistant", "content": "hello" },
        ])
    );

    let leading = json!({
        "model": "claude", "max_tokens": 10, "system": "be brief",
        "messages": [
            {
                "role": "system",
                "content": "use the repo",
                "output_config": { "effort": "medium" }
            },
            { "role": "user", "content": "hi" },
        ],
    });
    let written_leading =
        written(leading, |_| {}).expect("leading inline system stays in messages");
    assert_eq!(written_leading["system"], json!("be brief"));
    assert_eq!(
        written_leading["messages"],
        json!([
            {
                "role": "system",
                "content": "use the repo",
                "output_config": { "effort": "medium" }
            },
            { "role": "user", "content": "hi" },
        ])
    );
}

#[test]
fn a_directive_only_inline_system_message_keeps_empty_content_and_fields() {
    let body = json!({
        "model": "claude", "max_tokens": 10,
        "messages": [
            { "role": "user", "content": "hi" },
            {
                "role": "system",
                "content": [],
                "output_config": { "effort": "low" }
            },
            { "role": "assistant", "content": "hello" },
        ],
    });
    let translated = written(body, |_| {}).expect("directive-only inline system stays intact");
    assert_eq!(
        translated["messages"],
        json!([
            { "role": "user", "content": "hi" },
            {
                "role": "system",
                "content": [],
                "output_config": { "effort": "low" }
            },
            { "role": "assistant", "content": "hello" },
        ])
    );
}

#[test]
fn a_temperature_above_1_is_1_and_beside_thinking_dropped() {
    use respan_gateway_conversation::Reasoning;
    let mut chat = Input::new([Message::new(Role::User, "hi")]);
    chat.options.temperature = Some(1.5);
    let sent = |chat: &Input| AnthropicMessages.encode_request(chat).map(Value::from);
    assert_eq!(
        sent(&chat).ok().map(|v| v["temperature"].clone()),
        Some(json!(1.0))
    );
    chat.options.temperature = Some(0.5);
    chat.options.top_p = Some(0.9);
    chat.options.max_output_tokens = Some(800);
    chat.options.reasoning = Some(Reasoning::budget(500));
    let v = sent(&chat).unwrap_or_default();
    assert_eq!((v.get("temperature"), v.get("top_p")), (None, None));
    assert_eq!(v["max_tokens"], 1824);
    assert_eq!(
        v["thinking"],
        json!({ "type": "enabled", "budget_tokens": 1024 })
    );
}

#[test]
fn an_empty_turn_but_the_last_is_dropped() {
    use respan_gateway_conversation::{Media, MediaSource};
    // A turn of audio alone says nothing in Anthropic, too.
    let mut audio = Message::new(Role::Assistant, "");
    let wav = Media::new("audio/wav", MediaSource::Bytes(Bytes::from_static(b"RIFF")));
    audio.content = vec![Content::Audio(wav)];
    let chat = Input::new([
        Message::new(Role::User, "hi"),
        audio,
        Message::new(Role::User, "again"),
        Message::new(Role::Assistant, ""),
    ]);
    let v = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        v.map(|v| v["messages"].clone()).ok(),
        Some(json!([
            { "role": "user", "content": "hi" },
            { "role": "user", "content": "again" },
            { "role": "assistant", "content": "" },
        ]))
    );
}

#[test]
fn a_request_of_only_system_messages_is_refused() {
    let chat = Input::new([Message::new(Role::System, "be brief")]);
    assert!(AnthropicMessages.encode_request(&chat).is_err());
}

#[test]
fn a_system_prompt_with_cache_markers_is_written_as_it_is() {
    let system = json!([
        { "type": "text", "text": "the repo", "cache_control": { "type": "ephemeral" } },
        { "type": "text", "text": "be brief" },
    ]);
    let body = json!({ "model": "m", "max_tokens": 5, "system": system,
        "messages": [{ "role": "user", "content": "hi" }] });
    // Edited elsewhere, it is as it was.
    let edited = written(body.clone(), |c| c.messages[1].content = vec!["HI".into()]);
    assert_eq!(edited.map(|v| v["system"].clone()).ok(), Some(system));
    // A part with a marker is text, with the kind's cache mark.
    let chat = AnthropicMessages.decode_json(&body).expect("read");
    assert!(chat.messages[0].is_plain());
    let Content::Text { text, cache, .. } = &chat.messages[0].content[0] else {
        panic!("{:?}", chat.messages[0].content);
    };
    assert_eq!(text, "the repo");
    assert_eq!(
        *cache,
        Some(respan_gateway_conversation::CacheMark::Default)
    );
    // Which OpenAI's formats say as a breakpoint, and Gemini not at all.
    let chat_sent = OpenAiChat.encode_request(&chat).expect("chat");
    assert_eq!(
        chat_sent["messages"][0]["content"][0]["prompt_cache_breakpoint"],
        json!({ "mode": "explicit" })
    );
    assert_eq!(chat.messages[0].content[1], Content::from("be brief"));
}

#[test]
fn a_cache_mark_reaches_only_a_gpt_that_takes_breakpoints() {
    let mark = json!({ "mode": "explicit" });
    let cases = [
        ("gpt-5.6", true),
        ("gpt-6.2-mini", true),
        ("gpt-5.5", false),
        ("gpt-5-mini", false),
        ("gpt-4.1", false),
        ("gpt-4o", false),
        ("gpt-4o-mini", false),
        ("m", true),
    ];
    for (model, kept) in cases {
        let part = json!({ "type": "text", "text": "the repo",
            "cache_control": { "type": "ephemeral" } });
        let body = json!({ "max_tokens": 5,
            "messages": [{ "role": "user", "content": [part] }] });
        let mut chat = AnthropicMessages.decode_json(&body).expect("read");
        chat.model = Some(model.into());
        let mut sent = OpenAiChat.encode_request(&chat).expect("chat");
        OpenAiChat::translated(&chat, &mut sent);
        let said = &sent["messages"][0]["content"][0]["prompt_cache_breakpoint"];
        assert_eq!(*said == mark, kept, "{model}: {said}");
        let responses = crate::responses::OpenAiResponses;
        let mut sent = responses.encode_request(&chat).expect("responses");
        crate::responses::OpenAiResponses::translated(&chat, &mut sent);
        let said = &sent["input"][0]["content"][0]["prompt_cache_breakpoint"];
        assert_eq!(*said == mark, kept, "{model}: {said}");
    }
}

#[test]
fn a_system_prompt_redacted_beside_an_inserted_one_keeps_its_cache_marker() {
    let marked =
        json!({ "type": "text", "text": "key sk-1", "cache_control": { "type": "ephemeral" } });
    let body = json!({ "model": "m", "max_tokens": 5, "system": [marked],
        "messages": [{ "role": "user", "content": "hi" }] });
    let edited = written(body, |c| {
        c.messages.insert(0, Message::new(Role::System, "first"));
    });
    assert_eq!(
        edited.map(|v| v["system"].clone()).ok(),
        Some(json!([{ "type": "text", "text": "first" }, marked]))
    );
}

#[test]
fn an_unchanged_part_keeps_its_marker_beside_an_edit_and_an_append() {
    let marked = json!({ "type": "text", "text": "A", "cache_control": { "type": "ephemeral" } });
    let body = json!({ "model": "m", "max_tokens": 5, "messages": [
        { "role": "user", "content": [marked, { "type": "text", "text": "B" }] }] });
    let edited = written(body, |c| {
        c.messages[0].content[1] = "B2".into();
        c.messages[0].content.push("C".into());
    });
    assert_eq!(
        edited.map(|v| v["messages"][0]["content"].clone()).ok(),
        Some(json!([
            marked,
            { "type": "text", "text": "B2" },
            { "type": "text", "text": "C" },
        ]))
    );
}

#[test]
fn a_whole_response_decodes_into_events_per_block() {
    let v = json!({
        "id": "m", "type": "message", "role": "assistant", "model": "c",
        "content": [
            { "type": "thinking", "thinking": "hm", "signature": "sig" },
            { "type": "redacted_thinking", "data": "hidden" },
            { "type": "text", "text": "ok" },
            { "type": "tool_use", "id": "t", "name": "f", "input": { "a": 1 } },
            { "type": "text", "text": "cited", "citations": [{ "type": "char_location" }] },
        ],
        "stop_reason": "tool_use", "stop_sequence": null,
        "usage": { "input_tokens": 2, "output_tokens": 1 },
    });
    let events = decode_body(&v);
    let fields = |v: Value| v.as_object().cloned().unwrap_or_default();
    let cited = fields(json!({ "citations": [{ "type": "char_location" }] }));
    let mut totals = Output::usage(Usage {
        input_tokens: 2,
        ..Usage::default()
    });
    if let Output::Usage(u) = &mut totals {
        u.output_tokens += 1;
    }
    assert_same::<AnthropicMessages>(
        &events,
        &[
            Output::start("m", "c"),
            totals,
            Output::block_start(0, Block::Reasoning),
            Output::reasoning(0, "hm"),
            Output::signature(Some(0), "sig"),
            Output::block_end(0),
            // Thinking withheld is a signature alone.
            Output::signature(None, "hidden"),
            Output::block_start(2, Block::Text),
            Output::text(2, "ok"),
            Output::block_end(2),
            Output::block_start(3, call("t", "f")),
            Output::arguments(3, "{\"a\":1}"),
            Output::block_end(3),
            // What the kind has no place for comes before the block opens.
            Output::block_fields(4, AnthropicMessages::native(cited)),
            Output::block_start(4, Block::Text),
            Output::text(4, "cited"),
            Output::block_end(4),
            Output::finished(Finish::ToolUse),
        ],
    );
    // Written again, the whole body is what it was.
    let again = body_of(&events).expect("a body");
    assert_eq!(again["content"], v["content"]);
    assert_eq!(again["stop_reason"], "tool_use");
    assert_eq!(
        again["usage"],
        json!({ "input_tokens": 2, "output_tokens": 1 })
    );
}

#[test]
fn a_cache_marked_part_is_kept_as_the_format_has_it_beside_edited_text() {
    let marked =
        json!({ "type": "text", "text": "the repo", "cache_control": { "type": "ephemeral" } });
    let body = json!({ "model": "m", "max_tokens": 5, "messages": [
        { "role": "user", "content": [marked, { "type": "text", "text": "mine" }] }] });
    let edited = written(body, |c| c.messages[0].content[1] = "MINE".into());
    assert_eq!(
        edited.map(|v| v["messages"][0]["content"].clone()).ok(),
        Some(json!([marked, { "type": "text", "text": "MINE" }]))
    );
}

#[test]
fn an_sse_envelope_is_no_part_of_a_response() {
    let plain = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"secret\"}}\n\n";
    let wrapped = "id: 7\nevent: content_block_delta\nretry: 1500\n: kept\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"secret\"}}\n\n";
    assert_eq!(decode(&[plain]), decode(&[wrapped]));
}

#[test]
fn usage_so_far_is_in_message_start_and_the_totals_in_message_delta() {
    let mut replies = vec![
        Output::start("m", "c"),
        Output::usage(Usage {
            input_tokens: 4,
            ..Usage::default()
        }),
    ];
    replies.extend(text_events(0, "hi"));
    replies.push(Output::usage(Usage {
        output_tokens: 2,
        ..Usage::default()
    }));
    replies.push(Output::finished(Finish::Stop));
    let stream = stream_of(&replies).expect("a stream");
    let events = stream_events(&stream);
    assert_eq!(
        events[0]["message"]["usage"],
        json!({ "input_tokens": 4, "output_tokens": 0 })
    );
    let delta = events.iter().find(|e| e["type"] == "message_delta");
    assert_eq!(
        delta.map(|d| d["usage"].clone()),
        Some(json!({ "input_tokens": 4, "output_tokens": 2 }))
    );
}

#[test]
fn a_finish_released_after_usage_keeps_the_final_totals() {
    let mut replies = vec![Output::start("m", "c")];
    replies.extend(text_events(0, "hi"));
    replies.push(Output::usage(Usage {
        output_tokens: 2,
        ..Usage::default()
    }));
    replies.push(Output::usage(Usage {
        output_tokens: 3,
        ..Usage::default()
    }));
    replies.push(Output::finished(Finish::Length));
    let stream = stream_of(&replies).expect("a stream");
    let events = stream_events(&stream);
    let delta = events.iter().find(|e| e["type"] == "message_delta");
    let delta = delta.cloned().unwrap_or_default();
    assert_eq!(delta["usage"]["output_tokens"], 5);
    assert_eq!(delta["delta"]["stop_reason"], "max_tokens");
}

#[test]
fn dropped_usage_does_not_reappear_in_later_totals() {
    let events = [
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":1}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":7}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":7}}\n\n",
    ];
    let mut replies = decode(&events);
    // The second report, which adds 6, is dropped.
    replies.retain(|r| !matches!(r, Output::Usage(u) if u.output_tokens == 6));
    let stream = stream_of(&replies).expect("a stream");
    let events = stream_events(&stream);
    let delta = events.iter().find(|e| e["type"] == "message_delta");
    assert_eq!(
        delta.map(|d| d["usage"]["output_tokens"].clone()),
        Some(json!(1))
    );
}

#[test]
fn usage_never_decreases_and_edits_upward_are_summed() {
    for (totals, edited, expected) in [([7, 1, 0], None, 7), ([1, 7, 7], Some(3), 9)] {
        let events = totals.map(|n| {
            format!("event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{}},\"usage\":{{\"output_tokens\":{n}}}}}\n\n")
        });
        let mut replies = decode(&[&events[0], &events[1], &events[2]]);
        if let Some(amount) = edited {
            replies[0] = Output::usage(Usage {
                output_tokens: amount,
                ..Usage::default()
            });
        }
        let stream = stream_of(&replies).expect("a stream");
        let events = stream_events(&stream);
        let delta = events.iter().find(|e| e["type"] == "message_delta");
        assert_eq!(
            delta.map(|d| d["usage"]["output_tokens"].clone()),
            Some(json!(expected)),
            "{stream}"
        );
    }
}

#[test]
fn unwritable_usage_edits_fail_instead_of_disappearing() {
    // Cache reads are part of the input: more than it is no usage.
    let more = Output::usage(Usage {
        input_tokens: 1,
        cached_input_tokens: 3,
        ..Usage::default()
    });
    assert!(body_of(&[more]).is_err());
}

#[test]
fn cache_usage_is_written_as_the_units_say() {
    let u = Usage {
        input_tokens: 15,
        output_tokens: 1,
        cached_input_tokens: 10,
        cache_write_input_tokens: 2,
        ..Usage::default()
    };
    assert_eq!(
        usage_body(&u, &Map::new()),
        json!({ "input_tokens": 3, "output_tokens": 1,
            "cache_read_input_tokens": 10, "cache_creation_input_tokens": 2 })
    );
    // A cache that was emptied is no field at all.
    let none = Usage::new(15, 1);
    assert_eq!(
        usage_body(&none, &Map::new()),
        json!({ "input_tokens": 15, "output_tokens": 1 })
    );
}

#[test]
fn usage_is_written_as_it_was_read() {
    for u in [
        json!({ "input_tokens": 3, "output_tokens": 1 }),
        json!({ "input_tokens": 3, "output_tokens": 1,
            "cache_read_input_tokens": 10, "cache_creation_input_tokens": 2 }),
        json!({ "input_tokens": 3, "output_tokens": 4,
            "output_tokens_details": { "thinking_tokens": 2 } }),
    ] {
        assert_eq!(
            usage_body(&usage_of(&u).expect("whole counts"), &Map::new()),
            u
        );
    }
}

#[test]
fn a_stop_reason_is_written_as_it_was_read() {
    for (reason, sequence) in [
        ("end_turn", Value::Null),
        ("stop_sequence", json!("END")),
        ("max_tokens", Value::Null),
        ("model_context_window_exceeded", Value::Null),
    ] {
        let v = json!({ "id": "m", "type": "message", "role": "assistant", "model": "c",
            "content": [], "stop_reason": reason, "stop_sequence": sequence,
            "usage": { "input_tokens": 1, "output_tokens": 1 } });
        let again = body_of(&decode_body(&v)).expect("a body");
        assert_eq!(again["stop_reason"], v["stop_reason"]);
        assert_eq!(again["stop_sequence"], v["stop_sequence"]);
        let stream = stream_of(&decode_body(&v)).expect("a stream");
        let delta = stream_events(&stream)
            .into_iter()
            .find(|e| e["type"] == "message_delta");
        let delta = delta.unwrap_or_default();
        assert_eq!(delta["delta"]["stop_reason"], v["stop_reason"]);
        assert_eq!(delta["delta"]["stop_sequence"], v["stop_sequence"]);
    }
}

#[test]
fn blocks_are_numbered_by_their_index() {
    let v = json!({ "id": "m", "type": "message", "role": "assistant", "model": "c",
        "content": [
            { "type": "text", "text": "a" },
            { "type": "tool_use", "id": "t", "name": "f", "input": {} },
            { "type": "text", "text": "b" },
        ], "stop_reason": "tool_use", "usage": { "input_tokens": 1, "output_tokens": 1 } });
    let blocks: Vec<_> = decode_body(&v)
        .into_iter()
        .filter_map(|r| match r {
            Output::BlockStart { block, .. } => Some(block),
            _ => None,
        })
        .collect();
    assert_eq!(blocks, [0, 1, 2]);
}

#[test]
fn a_tool_call_a_filter_turns_to_text_is_gone() {
    let mut replies = vec![Output::start("m", "c")];
    replies.extend(text_events(0, "[removed]"));
    let stream = stream_of(&replies).expect("a stream");
    assert!(
        stream.contains("[removed]") && !stream.contains("tool_use"),
        "{stream}"
    );
}

#[test]
fn a_text_block_with_citations_is_text_with_its_fields_and_events() {
    let out = decode(&[
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"x\",\"citations\":[{\"type\":\"c\"}]}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"citations_delta\",\"citation\":{}}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    ]);
    assert_eq!(out.len(), 5);
    assert!(matches!(&out[0], Output::BlockFields { block: 0, .. }));
    assert_eq!(out[1], Output::block_start(0, Block::Text));
    assert_eq!(out[2], Output::text(0, "x"));
    // And written as it is, in this format.
    let stream = stream_of(&out).expect("a stream");
    assert!(stream.contains("citations_delta"), "{stream}");
    // Behind reasoning withheld, as in a tool loop's later step, the citation
    // names the text's index on the wire.
    let behind = [&[Output::signature(None, "w")][..], &out].concat();
    let events = stream_events(&stream_of(&behind).expect("a stream"));
    let cited = |e: &Value| e["delta"]["type"] == "citations_delta" && e["index"] == 1;
    assert!(events.iter().any(cited), "{events:?}");
}

#[test]
fn an_event_of_another_format_is_dropped() {
    // Even one that carries content: only a client of that format could
    // read it.
    let foreign = Output::Native(OpenAiChat::native(
        json!({ "choices": [{ "index": 1, "delta": { "content": "B" } }] }),
    ));
    let stream = stream_of(std::slice::from_ref(&foreign)).expect("a stream");
    assert!(!stream.contains("\"B\""), "{stream}");
    let body = body_of(&[foreign]).expect("a body");
    assert!(!body.to_string().contains("\"B\""), "{body}");
}

#[test]
fn an_event_the_format_cannot_write_fails() {
    // Text for a block that never opened.
    assert!(stream_of(&[Output::text(0, "x")]).is_err());
    // A block that opens as another kind.
    let events = [
        Output::block_start(0, Block::Text),
        Output::block_start(0, call("t", "f")),
    ];
    assert!(stream_of(&events).is_err());
}

#[test]
fn a_text_part_that_says_more_keeps_it_in_its_extra_and_is_still_plain() {
    let part = json!({ "type": "text", "text": "hi", "citations": [{ "type": "c" }] });
    let chat = AnthropicMessages
        .decode_json(&json!({ "model": "m", "max_tokens": 1,
        "messages": [{ "role": "user", "content": [part] }] }))
        .expect("read");
    assert!(chat.messages[0].is_plain());
    assert_eq!(chat.messages[0].text(), "hi");
    let again = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        again.map(|v| v["messages"][0]["content"][0].clone()).ok(),
        Some(part)
    );
}

#[test]
fn a_tool_result_with_cited_text_is_a_result_in_any_format() {
    let result = json!({ "type": "tool_result", "tool_use_id": "t1", "content": [
        { "type": "text", "text": "hi", "citations": [{ "type": "c" }] }] });
    let chat = AnthropicMessages
        .decode_json(&json!({ "model": "m", "max_tokens": 1,
            "messages": [{ "role": "user", "content": [result] }] }))
        .expect("read");
    let again = AnthropicMessages.encode_request(&chat).expect("written");
    assert_eq!(again["messages"][0]["content"][0], result);
    let other = crate::openai::OpenAiChat
        .encode_request(&chat)
        .expect("translated");
    assert_eq!(
        other["messages"][0],
        json!({ "role": "tool", "tool_call_id": "t1", "content": "hi" })
    );
}

#[test]
fn a_system_prompt_of_several_blocks_is_edited_block_by_block() {
    let body = json!({ "model": "m", "max_tokens": 5, "system": [
        { "type": "text", "text": "one" }, { "type": "text", "text": "two sk-1" }],
        "messages": [{ "role": "user", "content": "hi" }] });
    let edited = written(body, |c| c.messages[0].content[1] = "two [x]".into());
    assert_eq!(
        edited.map(|v| v["system"].clone()).ok(),
        Some(json!([{ "type": "text", "text": "one" }, { "type": "text", "text": "two [x]" }]))
    );
}

#[test]
fn a_removed_message_takes_its_cache_marker_with_it() {
    let marked = json!({ "role": "user", "content": [
        { "type": "text", "text": "the repo", "cache_control": { "type": "ephemeral" } }] });
    let body = json!({ "model": "m", "max_tokens": 5, "messages": [
        marked, { "role": "assistant", "content": "ok" }] });
    let edited = written(body, |c| drop(c.messages.remove(0)));
    assert_eq!(
        edited.map(|v| v["messages"].clone()).ok(),
        Some(json!([{ "role": "assistant", "content": "ok" }]))
    );
}

#[test]
fn a_redacted_message_keeps_its_marker_beside_an_inserted_one() {
    let marked =
        json!({ "type": "text", "text": "the repo", "cache_control": { "type": "ephemeral" } });
    let body = json!({ "model": "m", "max_tokens": 5, "messages": [
        { "role": "user", "content": [marked] }] });
    let edited = written(body, |c| {
        c.messages.insert(0, Message::new(Role::User, "first"));
    });
    assert_eq!(
        edited.map(|v| v["messages"].clone()).ok(),
        Some(json!([
            { "role": "user", "content": "first" },
            { "role": "user", "content": [marked] },
        ]))
    );
}

#[test]
fn an_empty_answer_has_no_empty_text_block() {
    let replies = [
        Output::start("m", "c"),
        Output::block_start(0, Block::Text),
        Output::block_end(0),
    ];
    let body = body_of(&replies).expect("a body");
    assert_eq!(body["content"], json!([]));
    let stream = stream_of(&replies).expect("a stream");
    assert!(stream.ends_with("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"));
}

#[test]
fn text_released_late_goes_into_its_block_before_it_stops() {
    // A filter held the end of block 0 and the next text, and released
    // them at the end of the response, in order.
    let replies = [
        Output::start("m", "c"),
        Output::block_start(0, Block::Text),
        Output::text(0, "a"),
        Output::text(0, "b"),
        Output::block_end(0),
    ];
    let stream = stream_of(&replies).expect("a stream");
    let events = stream_events(&stream);
    let kinds: Vec<_> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(
        kinds,
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );
}

#[test]
fn blocks_that_open_together_are_written_one_at_a_time() {
    // OpenAI streams parallel calls interleaved.
    let replies = [
        Output::block_start(0, call("a", "f")),
        Output::block_start(1, call("b", "g")),
        Output::arguments(1, "{\"b\":"),
        Output::arguments(0, "{}"),
        Output::arguments(1, "1}"),
        Output::block_end(0),
        Output::block_end(1),
    ];
    let stream = stream_of(&replies).expect("a stream");
    let events = stream_events(&stream);
    let seen: Vec<String> = events
        .iter()
        .filter(|e| {
            e["type"]
                .as_str()
                .is_some_and(|t| t.starts_with("content_block"))
        })
        .map(|e| {
            let at = &e["index"];
            match e["type"].as_str().unwrap_or_default() {
                "content_block_delta" => format!("delta{at}:{}", e["delta"]["partial_json"]),
                kind => format!("{kind}{at}"),
            }
        })
        .collect();
    assert_eq!(
        seen,
        [
            "content_block_start0",
            "delta0:\"{}\"",
            "content_block_stop0",
            "content_block_start1",
            "delta1:\"{\\\"b\\\":1}\"",
            "content_block_stop1",
        ]
    );
}

#[test]
fn a_stream_error_after_the_finish_keeps_the_finish_and_ends_last() {
    let mut enc = EventStream::default();
    let mut out = BytesMut::new();
    let mut replies = vec![Output::start("m", "c")];
    replies.extend(text_events(0, "hi"));
    replies.push(Output::finished(Finish::Stop));
    for reply in &replies {
        assert!(enc.encode_into(reply, &mut out).is_ok());
    }
    let _ = enc.end_into(&Err(respan_gateway_core::Fault::upstream("boom")), &mut out);
    let text = String::from_utf8_lossy(&out);
    let delta = text.find("message_delta").unwrap_or(usize::MAX);
    let error = text.find("event: error").unwrap_or(0);
    assert!(delta < error, "{text}");
    assert!(!text.contains("message_stop"), "{text}");
}

#[test]
fn extra_fields_of_the_message_survive_in_the_same_format() {
    let body = json!({ "id": "m", "type": "message", "role": "assistant", "model": "c",
        "content": [{ "type": "text", "text": "hi" }], "stop_reason": "end_turn",
        "stop_sequence": null, "container": { "id": "k" },
        "usage": { "input_tokens": 1, "output_tokens": 1 } });
    let events = decode_body(&body);
    let Some(Output::Start(start)) = events.first() else {
        panic!("{events:?}");
    };
    assert_eq!(
        AnthropicMessages::value(&start.native),
        Some(&json!({ "container": { "id": "k" } }))
    );
    assert_eq!(
        body_of(&events).expect("a body")["container"],
        json!({ "id": "k" })
    );
    let stream = stream_of(&events).expect("a stream");
    assert_eq!(
        stream_events(&stream)[0]["message"]["container"],
        json!({ "id": "k" })
    );
}

#[test]
fn anthrope_sse_to_unary_keeps_text_tool_text_and_tool_text_order() {
    let request = http::Request::new(Bytes::from_static(b"{\"stream\":false}"));
    let call = http::Request::new(()).into_parts().0;
    for (parts, expected) in [
        (
            vec![
                json!({"type":"text","text":"before"}),
                json!({"type":"tool_use","id":"t","name":"lookup","input":{"q":"a"}}),
                json!({"type":"text","text":"after"}),
            ],
            vec!["text", "tool_use", "text"],
        ),
        (
            vec![
                json!({"type":"tool_use","id":"t","name":"lookup","input":{"q":"a"}}),
                json!({"type":"text","text":"after"}),
            ],
            vec!["tool_use", "text"],
        ),
    ] {
        let mut events = vec![
            json!({"type":"message_start","message":{"id":"m","model":"claude-x","usage":{"input_tokens":3,"output_tokens":0}}}),
        ];
        for (index, part) in parts.iter().enumerate() {
            events.push(json!({"type":"content_block_start","index":index,"content_block": match part["type"].as_str() {
                Some("text") => json!({"type":"text","text":""}),
                _ => json!({"type":"tool_use","id":part["id"],"name":part["name"],"input":{}}),
            }}));
            let delta = match part["type"].as_str() {
                Some("text") => json!({"type":"text_delta","text":part["text"]}),
                _ => {
                    json!({"type":"input_json_delta","partial_json":part["input"].to_string()})
                }
            };
            events.push(json!({"type":"content_block_delta","index":index,"delta":delta}));
            events.push(json!({"type":"content_block_stop","index":index}));
        }
        events.extend([
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}),
            json!({"type":"message_stop"}),
        ]);
        let body: String = events
            .iter()
            .map(|event| {
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap_or_default()
                )
            })
            .collect();
        let mut head = http::Response::new(()).into_parts().0;
        head.headers
            .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        let replies = AnthropicMessages
            .decode_response(http::Response::from_parts(head, body.into()), &call)
            .expect("decode SSE");
        let rendered = AnthropicMessages
            .encode_response(&request, &replies)
            .expect("render unary");
        let rendered: Value = serde_json::from_slice(rendered.body()).expect("JSON answer");
        let content = rendered["content"].as_array().expect("blocks");
        let types: Vec<_> = content.iter().filter_map(|b| b["type"].as_str()).collect();
        assert_eq!(types, expected);
        assert_eq!(
            rendered["usage"],
            json!({"input_tokens":3,"output_tokens":2})
        );
        assert_eq!(rendered["stop_reason"], "tool_use");
        let texts: Vec<_> = content.iter().filter_map(|b| b["text"].as_str()).collect();
        assert_eq!(
            texts,
            if parts.len() == 3 {
                vec!["before", "after"]
            } else {
                vec!["after"]
            }
        );
        let tool = content
            .iter()
            .find(|b| b["type"] == "tool_use")
            .expect("tool");
        assert_eq!(tool["input"], json!({"q":"a"}));
    }
}

#[test]
fn a_large_content_edit_keeps_every_part_as_it_was_without_matching_them() {
    let old: Value = (0..10_000)
        .map(|n| {
            json!({
                "type": "text", "text": n.to_string(), "cache_control": {"type": "ephemeral"}
            })
        })
        .collect();
    let mut content = decode_content::<AnthropicMessages>(&old).expect("read");
    content[5_000] = Content::from("edited");
    let written = encode_content::<AnthropicMessages>(&content).expect("content");
    assert_eq!(written.as_array().expect("an array").len(), 10_000);
    assert_eq!(written[5_000], json!({"type":"text","text":"edited"}));
    assert_eq!(written[4_999], old[4_999]);
    assert_eq!(written[5_001], old[5_001]);
}

#[test]
fn large_content_in_another_order_is_written_in_that_order() {
    let old: Value = (0..1_000)
        .map(|n| json!({"type": "text", "text": n.to_string()}))
        .collect();
    let was = decode_content::<AnthropicMessages>(&old).expect("read");
    let now: Vec<_> = was.iter().rev().cloned().collect();
    let written = encode_content::<AnthropicMessages>(&now).expect("content");
    let reversed: Vec<Value> = old
        .as_array()
        .expect("an array")
        .iter()
        .rev()
        .cloned()
        .collect();
    assert_eq!(written, Value::Array(reversed));
}

#[test]
fn every_output_effort_is_the_kinds_and_reaches_openai() {
    for name in ["low", "medium", "high", "xhigh"] {
        let v = json!({ "model": "m", "max_tokens": 64, "output_config": { "effort": name },
            "messages": [{ "role": "user", "content": "hi" }] });
        let chat = AnthropicMessages.decode_json(&v).expect("read");
        assert!(chat.native.is_empty(), "{name}");
        let back = AnthropicMessages.encode_request(&chat).map(Value::from);
        assert_eq!(
            back.ok().map(|v| v["output_config"].clone()),
            Some(json!({ "effort": name }))
        );
        let sent = OpenAiChat.encode_request(&chat).map(Value::from);
        assert_eq!(
            sent.ok().map(|v| v["reasoning_effort"].clone()),
            Some(json!(name))
        );
    }
    // `max` reaches Responses as it is, and Chat, which has none, as `xhigh`.
    let v = json!({ "model": "m", "max_tokens": 64, "output_config": { "effort": "max" },
        "messages": [{ "role": "user", "content": "hi" }] });
    let chat = AnthropicMessages.decode_json(&v).expect("read");
    assert!(chat.native.is_empty());
    let back = AnthropicMessages.encode_request(&chat).map(Value::from);
    assert_eq!(
        back.ok().map(|v| v["output_config"].clone()),
        Some(json!({ "effort": "max" }))
    );
    let sent = OpenAiChat.encode_request(&chat).map(Value::from);
    assert_eq!(
        sent.ok().map(|v| v["reasoning_effort"].clone()),
        Some(json!("xhigh"))
    );
    let responses = crate::responses::OpenAiResponses.encode_request(&chat);
    assert_eq!(
        responses.ok().map(|v| Value::from(v)["reasoning"].clone()),
        Some(json!({ "effort": "max" }))
    );
}

#[test]
fn a_chats_json_output_is_written_as_anthropic_takes_it() {
    let chat = |format: Value| {
        OpenAiChat
            .decode_json(&json!({
                "messages": [{ "role": "user", "content": "JSON please" }],
                "response_format": format,
            }))
            .expect("read")
    };
    // A JSON object without a schema asks for nothing the prompt does not.
    let sent = AnthropicMessages
        .encode_request(&chat(json!({ "type": "json_object" })))
        .expect("written");
    assert!(sent.get("output_config").is_none(), "{sent:?}");
    // A wrapper's description and strictness are dropped, and the schema's
    // constraints become its descriptions.
    let format = json!({ "type": "json_schema", "json_schema": {
        "name": "r", "description": "a reply", "strict": false,
        "schema": { "type": "object", "properties": { "tags": { "type": "array", "maxItems": 2 } } },
    } });
    let back = OpenAiChat.encode_request(&chat(format.clone()));
    assert_eq!(
        back.ok().map(|v| v["response_format"].clone()),
        Some(format.clone())
    );
    let sent = AnthropicMessages
        .encode_request(&chat(format))
        .expect("written");
    assert_eq!(
        sent["output_config"],
        json!({ "format": { "type": "json_schema", "schema": { "type": "object", "properties": {
            "tags": { "description": "Note: maximum number of items: 2.", "type": "array" },
        } } } })
    );
}

#[test]
fn a_chats_effort_thinks_as_its_claude_does() {
    let sent = |model: &str, extra: Value| {
        let mut body = json!({ "model": model, "reasoning_effort": "high",
            "messages": [{ "role": "user", "content": "hi" }] });
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            body.extend(extra.clone());
        }
        let chat = OpenAiChat
            .decode_request(Bytes::from(body.to_string()))
            .expect("chat");
        let mut v = AnthropicMessages.encode_request(&chat).expect("written");
        AnthropicMessages::translated(&chat, &mut v);
        Value::Object(v)
    };
    // Adaptive, beside the effort, from Claude 4.6.
    for model in ["claude-sonnet-4-6", "claude-opus-5", "claude-sonnet-5"] {
        let v = sent(model, json!({}));
        assert_eq!(v["thinking"], json!({ "type": "adaptive" }), "{model}");
        assert_eq!(v["output_config"], json!({ "effort": "high" }), "{model}");
    }
    // A budget in its place before, with room to answer.
    for model in [
        "claude-sonnet-4-5-20250929",
        "claude-3-7-sonnet-latest",
        "claude-opus-4-1-20250805",
    ] {
        let v = sent(model, json!({}));
        assert_eq!(
            v["thinking"],
            json!({ "type": "enabled", "budget_tokens": 4096 }),
            "{model}"
        );
        assert!(v.get("output_config").is_none(), "{model}");
        assert_eq!(v["max_tokens"], 4096 + DEFAULT_MAX_TOKENS, "{model}");
    }
    // Claude 3 thinks not at all.
    let v = sent("claude-3-5-haiku-latest", json!({}));
    assert!(v.get("thinking").is_none() && v.get("output_config").is_none());
    // A call that already thinks, and another model, stay as written.
    let thinking = json!({ "type": "enabled", "budget_tokens": 2048 });
    let mut v = json!({ "model": "claude-sonnet-4-5", "max_tokens": 9, "thinking": thinking,
        "output_config": { "effort": "high" } });
    let written = v.clone();
    if let Some(call) = v.as_object_mut() {
        AnthropicMessages::translated(&Input::default(), call);
    }
    assert_eq!(v, written);
    // Sent, a call has only the thinking its Claude takes, however it was set.
    let fit = |model: &str, extra: Value| {
        let mut v = json!({ "model": model, "messages": [{ "role": "user", "content": "hi" }] });
        if let (Some(call), Some(extra)) = (v.as_object_mut(), extra.as_object()) {
            call.extend(extra.clone());
            crate::anthropic::fit_thinking(call);
        }
        v
    };
    let budget = |n: u64| json!({ "type": "enabled", "budget_tokens": n });
    let v = fit("claude-opus-4-7", json!({ "thinking": budget(2048) }));
    assert_eq!(v["thinking"], json!({ "type": "adaptive" }));
    assert_eq!(v["output_config"], json!({ "effort": "medium" }));
    let named = json!({ "thinking": budget(9000), "output_config": { "effort": "xhigh" } });
    let v = fit("claude-fable-5-2", named);
    assert_eq!(v["output_config"], json!({ "effort": "xhigh" }));
    let v = fit(
        "claude-sonnet-5-5",
        json!({ "thinking": { "type": "disabled" } }),
    );
    assert!(v.get("thinking").is_none());
    assert_eq!(v["output_config"], json!({ "effort": "low" }));
    let off = json!({ "thinking": { "type": "disabled" } });
    assert_eq!(
        fit("claude-opus-4-7", off.clone())["thinking"],
        off["thinking"]
    );
    // A tool loop's turn without its thinking, or a forced tool, drops it.
    let call = json!({ "type": "tool_use", "id": "c1", "name": "f", "input": {} });
    let result = json!({ "type": "tool_result", "tool_use_id": "c1", "content": "ok" });
    let looped = json!({ "thinking": budget(2048), "messages": [
        { "role": "user", "content": "hi" },
        { "role": "assistant", "content": [call] },
        { "role": "user", "content": [result] },
    ] });
    assert!(fit("claude-sonnet-4-5", looped).get("thinking").is_none());
    let forced = json!({ "thinking": budget(2048), "tool_choice": { "type": "any" } });
    let v = fit("claude-sonnet-4-5", forced.clone());
    assert!(v.get("thinking").is_none());
    assert_eq!(v["tool_choice"], json!({ "type": "any" }));
    // A Claude that refuses to force a tool chooses `auto`, and thinks.
    let v = fit("claude-opus-5-5", forced);
    assert_eq!(v["tool_choice"], json!({ "type": "auto" }));
    assert_eq!(v["thinking"], json!({ "type": "adaptive" }));
    let v = sent("kimi-k2", json!({}));
    assert!(v.get("thinking").is_none());
    assert_eq!(v["output_config"], json!({ "effort": "high" }));
}

#[test]
fn a_chats_reasoning_object_is_dropped_for_anthropic() {
    let chat = OpenAiChat
        .decode_json(&json!({
            "messages": [{ "role": "user", "content": "hi" }],
            "reasoning": { "effort": "high" },
        }))
        .expect("read");
    let sent = AnthropicMessages.encode_request(&chat).expect("written");
    assert!(sent.get("reasoning").is_none());
    assert_eq!(
        OpenAiChat.encode_request(&chat).expect("written")["reasoning"],
        json!({ "effort": "high" })
    );
}

/// The call a chat `body` to `model` becomes for Claude, with the thinking a
/// translated effort adds.
fn claude_call(model: &str, body: Value) -> Value {
    let mut chat = json!({ "model": model, "reasoning_effort": "low",
        "messages": [{ "role": "user", "content": "hi" }] });
    if let (Some(chat), Some(body)) = (chat.as_object_mut(), body.as_object()) {
        chat.extend(body.clone());
    }
    let chat = OpenAiChat
        .decode_request(Bytes::from(chat.to_string()))
        .expect("chat");
    let mut v = AnthropicMessages.encode_request(&chat).expect("written");
    AnthropicMessages::translated(&chat, &mut v);
    Value::Object(v)
}

#[test]
fn a_chats_effort_adds_no_thinking_beside_what_anthropic_refuses_with_it() {
    let tool = json!([{ "type": "function", "function": { "name": "f", "parameters": { "type": "object" } } }]);
    let calls =
        json!([{ "id": "c1", "type": "function", "function": { "name": "f", "arguments": "{}" } }]);
    let refused = [
        json!({ "temperature": 0.2 }),
        json!({ "top_p": 0.5 }),
        json!({ "tools": tool, "tool_choice": "required" }),
        json!({ "tools": tool, "tool_choice": { "type": "function", "function": { "name": "f" } } }),
        // A tool loop whose turn of the assistant's has no thinking to open with.
        json!({ "tools": tool, "messages": [
            { "role": "user", "content": "hi" },
            { "role": "assistant", "content": null, "tool_calls": calls },
            { "role": "tool", "tool_call_id": "c1", "content": "ok" },
        ] }),
        // A last turn of the assistant's to continue.
        json!({ "messages": [
            { "role": "user", "content": "hi" },
            { "role": "assistant", "content": "The answer is" },
        ] }),
    ];
    for extra in refused {
        // Claude 4.6 and later keeps the effort alone.
        let v = claude_call("claude-sonnet-4-6", extra.clone());
        assert!(v.get("thinking").is_none(), "{extra}: {v}");
        assert_eq!(v["output_config"], json!({ "effort": "low" }), "{extra}");
        // A budgeted Claude has no effort of its own to keep.
        let v = claude_call("claude-sonnet-4-5", extra.clone());
        assert!(
            v.get("thinking").is_none() && v.get("output_config").is_none(),
            "{extra}: {v}"
        );
    }
    // A temperature of 1, an auto choice, or a finished tool loop think.
    for extra in [
        json!({ "temperature": 1.0, "top_p": 0.95 }),
        json!({ "tools": tool, "tool_choice": "auto" }),
        json!({ "messages": [
            { "role": "user", "content": "hi" },
            { "role": "assistant", "content": null, "tool_calls": calls },
            { "role": "tool", "tool_call_id": "c1", "content": "ok" },
            { "role": "assistant", "content": "done" },
            { "role": "user", "content": "thanks" },
        ] }),
    ] {
        let v = claude_call("claude-sonnet-4-6", extra.clone());
        assert_eq!(v["thinking"], json!({ "type": "adaptive" }), "{extra}: {v}");
    }
}

#[test]
fn media_that_does_not_decode_is_refused_and_unusual_base64_is_read() {
    let read = |block: Value| {
        let body = json!({"max_tokens": 1, "messages": [{"role": "user", "content": [block]}]});
        AnthropicMessages.decode_request(Bytes::from(body.to_string()))
    };
    let image = |data: &str| json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}});
    let result =
        |block: Value| json!({"type": "tool_result", "tool_use_id": "t", "content": [block]});
    let hello = |mime: &'static str| Ok((mime, b"hello".to_vec()));
    let cases = [
        (image("aGVsbG8"), hello("image/png")),
        (
            json!({"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "hello"}}),
            hello("text/plain"),
        ),
        (result(image("-_8=")), Ok(("image/png", vec![0xfb, 0xff]))),
        (
            image("not*base64!"),
            Err("`source.data` is not valid base64"),
        ),
        (
            result(image("not*base64!")),
            Err("`source.data` is not valid base64"),
        ),
        (
            json!({"type": "image", "source": {"type": "base64", "data": "aGVsbG8="}}),
            Err("`source.media_type` is required"),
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

#[test]
fn a_dotted_claude_3_7_keeps_its_thinking_budget() {
    for (model, expects_budget) in [
        ("claude-3-7-sonnet-20250219", true),
        ("anthropic/claude-3.7-sonnet", true),
        ("claude-sonnet-3.7", true),
        ("claude-sonnet-3-7", true),
        ("3.7-sonnet", true),
        ("claude-sonnet-4-latest", true),
        ("claude-opus-4:thinking", true),
        ("claude-sonnet-4.5", true),
        ("claude-3-5-sonnet-20241022", false),
        ("claude-3-haiku-20240307", false),
    ] {
        let mut v = serde_json::Map::new();
        v.insert("model".into(), model.into());
        v.insert("max_tokens".into(), 8000.into());
        v.insert(
            "messages".into(),
            json!([{ "role": "user", "content": "hi" }]),
        );
        let thinking = json!({ "type": "enabled", "budget_tokens": 2048 });
        v.insert("thinking".into(), thinking.clone());
        crate::anthropic::fit_thinking(&mut v);
        assert_eq!(
            v.get("thinking"),
            expects_budget.then_some(&thinking),
            "{model}"
        );
    }
    // 4.6+ upgrades budget to adaptive rather than dropping thinking.
    let mut v = serde_json::Map::new();
    v.insert("model".into(), "claude-opus-4-6".into());
    v.insert("max_tokens".into(), 8000.into());
    v.insert(
        "messages".into(),
        json!([{ "role": "user", "content": "hi" }]),
    );
    v.insert(
        "thinking".into(),
        json!({ "type": "enabled", "budget_tokens": 2048 }),
    );
    crate::anthropic::fit_thinking(&mut v);
    assert_eq!(v.get("thinking"), Some(&json!({ "type": "adaptive" })));
}

#[test]
fn message_start_usage_passes_before_content_while_start_is_held() {
    use crate::schema::Held;
    use respan_gateway_http::{Decoder, Sse};

    let start = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-opus-4-6\",\"content\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":2,\"cache_read_input_tokens\":7,\"cache_creation_input_tokens\":3}}}\n\n";
    let text = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n";
    let error = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"busy\"}}\n\n";

    let mut d = Sse::new(Held::new(AnthropicMessages.decoder()));
    let mut first = Vec::new();
    d.decode(Bytes::from(start), &mut first).expect("start");
    assert_eq!(first.len(), 1, "{first:?}");
    let Output::Usage(usage) = &first[0] else {
        panic!("expected Usage, got {first:?}");
    };
    assert_eq!(usage.input_tokens, 20);
    assert_eq!(usage.output_tokens, 2);
    assert_eq!(usage.cached_input_tokens, 7);
    assert_eq!(usage.cache_write_input_tokens, 3);

    let mut second = Vec::new();
    d.decode(Bytes::from(text), &mut second).expect("text");
    assert!(matches!(&second[0], Output::Start(s) if s.id == "msg_1"));
    assert!(
        second
            .iter()
            .any(|e| matches!(e, Output::Delta { delta: respan_gateway_conversation::Delta::Text(t), .. } if t == "Hi"))
    );

    // Pre-content failure emits no held Start after Usage already passed.
    let mut failed = Sse::new(Held::new(AnthropicMessages.decoder()));
    let mut before_err = Vec::new();
    failed
        .decode(Bytes::from(start), &mut before_err)
        .expect("start");
    assert!(matches!(&before_err[..], [Output::Usage(_)]));
    let mut on_err = Vec::new();
    assert!(failed.decode(Bytes::from(error), &mut on_err).is_err());
    assert!(on_err.is_empty(), "{on_err:?}");
}

#[test]
fn native_anthropic_calls_preserve_thinking_effort_and_sampling() {
    let round_trip = |original: Value| {
        let chat = AnthropicMessages.decode_json(&original).expect("read");
        let mut v = AnthropicMessages.encode_request(&chat).expect("encode");
        AnthropicMessages::prepare_call(&mut v);
        AnthropicMessages::respell(&original, &mut v);
        Value::Object(v)
    };

    // Thinking budget on Claude 4.6 stays enabled instead of rewriting to adaptive.
    let opus_46 = json!({
        "model": "claude-opus-4-6",
        "max_tokens": 4096,
        "thinking": { "type": "enabled", "budget_tokens": 32000 },
        "messages": [{ "role": "user", "content": "hi" }],
    });
    let out = round_trip(opus_46);
    assert_eq!(
        out["thinking"],
        json!({ "type": "enabled", "budget_tokens": 32000 })
    );
    assert!(out.get("output_config").is_none(), "{out}");

    // `thinking: disabled` alongside `output_config.effort` both survive verbatim.
    let disabled_with_effort = json!({
        "model": "claude-opus-4-6",
        "max_tokens": 1024,
        "thinking": { "type": "disabled" },
        "output_config": { "effort": "high" },
        "messages": [{ "role": "user", "content": "hi" }],
    });
    let out = round_trip(disabled_with_effort);
    assert_eq!(out["thinking"], json!({ "type": "disabled" }));
    assert_eq!(out["output_config"], json!({ "effort": "high" }));

    // Native temperature, top_p, max_tokens, and budget_tokens < 1024 survive verbatim.
    let native_sampling = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 800,
        "temperature": 0.5,
        "top_p": 0.9,
        "thinking": { "type": "enabled", "budget_tokens": 500 },
        "tool_choice": { "type": "any" },
        "messages": [{ "role": "user", "content": "hi" }],
    });
    let out = round_trip(native_sampling);
    assert_eq!(out["max_tokens"], 800);
    assert_eq!(out["temperature"], 0.5);
    assert_eq!(out["top_p"], 0.9);
    assert_eq!(
        out["thinking"],
        json!({ "type": "enabled", "budget_tokens": 500 })
    );
    assert_eq!(out["tool_choice"], json!({ "type": "any" }));
}

#[test]
fn a_jpg_image_is_sent_as_the_jpeg_anthropic_takes() {
    let image =
        json!({ "type": "image_url", "image_url": { "url": "data:image/jpg;base64,/9j/4AAQ" } });
    let body = json!({ "model": "claude-sonnet-4-5",
        "messages": [{ "role": "user", "content": [image] }] });
    let chat = OpenAiChat
        .decode_request(Bytes::from(body.to_string()))
        .expect("read");
    let v = Value::Object(AnthropicMessages.encode_request(&chat).expect("written"));
    let source = &v["messages"][0]["content"][0]["source"];
    assert_eq!(source["media_type"], "image/jpeg", "{v}");
}

/// A reply in which the gateway ran a call: text, the call (its input in
/// two parts), its result (in two parts) and the text after it.
fn ran_reply(is_error: bool) -> Vec<Output> {
    let call = Block::GatewayCall {
        id: "toolu_1".into(),
        name: "gh__search".into(),
    };
    let result = Block::ToolResult {
        id: "toolu_1".into(),
        is_error,
    };
    let mut events = vec![Output::start("msg_1", "claude")];
    events.extend(text_events(0, "Looking."));
    events.extend([
        Output::block_start(1, call),
        Output::arguments(1, "{\"q\":"),
        Output::arguments(1, "\"rust\"}"),
        Output::block_end(1),
        Output::block_start(2, result),
        Output::result(2, "found "),
        Output::result(2, "rust"),
        Output::block_end(2),
    ]);
    events.extend(text_events(3, "Done."));
    events.push(Output::usage(Usage::new(5, 2)));
    events.push(Output::finished(Finish::Stop));
    events
}

#[test]
fn a_call_the_gateway_ran_is_an_mcp_tool_use_then_its_result() {
    let replies = ran_reply(false);
    let call = json!({ "type": "mcp_tool_use", "id": "toolu_1", "name": "gh__search",
        "server_name": "respan-gateway", "input": { "q": "rust" } });
    let result = json!({ "type": "mcp_tool_result", "tool_use_id": "toolu_1", "is_error": false,
        "content": [{ "type": "text", "text": "found rust" }] });
    let body = body_of(&replies).expect("a body");
    let text = |text: &str| json!({ "type": "text", "text": text });
    assert_eq!(
        body["content"],
        json!([text("Looking."), call, result, text("Done.")])
    );
    // Streamed, the call and its result each come whole as they end: the
    // call's input in its start, as an SDK without the beta types drops the
    // input_json_deltas of an mcp_tool_use.
    let events = stream_events(&stream_of(&replies).expect("a stream"));
    let blocks: Vec<&Value> = (events.iter())
        .filter(|e| e["index"] == 1 || e["index"] == 2)
        .collect();
    assert_eq!(
        blocks,
        [
            &json!({ "type": "content_block_start", "index": 1, "content_block": call }),
            &json!({ "type": "content_block_stop", "index": 1 }),
            &json!({ "type": "content_block_start", "index": 2, "content_block": result }),
            &json!({ "type": "content_block_stop", "index": 2 }),
        ]
    );
    assert_eq!(
        events.last().map(|e| &e["type"]),
        Some(&json!("message_stop"))
    );
    // A failed call says so.
    let failed = body_of(&ran_reply(true)).expect("a body");
    assert_eq!(failed["content"][2]["is_error"], true);
}

#[test]
fn a_history_with_the_gateways_calls_reads_as_its_tool_turns() {
    let said = body_of(&ran_reply(true)).expect("a body");
    let request = json!({ "model": "claude", "max_tokens": 50, "messages": [
        { "role": "user", "content": "find rust" },
        { "role": "assistant", "content": said["content"] },
        { "role": "user", "content": "thanks" },
    ]});
    let chat = AnthropicMessages.decode_json(&request).expect("read");
    let turns: Vec<(Role, Vec<Content>)> = (chat.messages.iter())
        .map(|m| (m.role.clone(), m.content.clone()))
        .collect();
    let call = Content::tool_call("toolu_1", "gh__search", "{\"q\":\"rust\"}");
    let result = Content::tool_result("toolu_1", vec!["found rust".into()], true);
    assert_eq!(
        turns,
        [
            (Role::User, vec!["find rust".into()]),
            (Role::Assistant, vec!["Looking.".into(), call]),
            (Role::User, vec![result]),
            (Role::Assistant, vec!["Done.".into()]),
            (Role::User, vec!["thanks".into()]),
        ]
    );
    // The model is sent them as its own tool turns, in any format.
    let sent = AnthropicMessages.encode_request(&chat).expect("written");
    assert_eq!(
        sent["messages"],
        json!([
            { "role": "user", "content": "find rust" },
            { "role": "assistant", "content": [
                { "type": "text", "text": "Looking." },
                { "type": "tool_use", "id": "toolu_1", "name": "gh__search", "input": { "q": "rust" } },
            ] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_1", "content": "found rust", "is_error": true },
            ] },
            { "role": "assistant", "content": "Done." },
            { "role": "user", "content": "thanks" },
        ])
    );
    let chat_sent = OpenAiChat.encode_request(&chat).expect("written");
    let roles: Vec<&Value> = (chat_sent["messages"].as_array().into_iter().flatten())
        .map(|m| &m["role"])
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant", "user"]);
    assert_eq!(
        chat_sent["messages"][1]["tool_calls"][0]["function"]["name"],
        "gh__search"
    );
}

#[test]
fn another_servers_blocks_and_a_call_without_its_result_stay_as_they_came() {
    let request = json!({ "model": "c", "max_tokens": 5, "messages": [
        { "role": "user", "content": "echo" },
        { "role": "assistant", "content": [
            { "type": "mcp_tool_use", "id": "mcptoolu_1", "name": "echo",
              "server_name": "example-mcp", "input": { "x": 1 } },
            { "type": "mcp_tool_result", "tool_use_id": "mcptoolu_1", "is_error": false,
              "content": [{ "type": "text", "text": "1" }] },
            { "type": "mcp_tool_use", "id": "toolu_9", "name": "gh__search",
              "server_name": "respan-gateway", "input": {} },
            { "type": "text", "text": "ok" },
        ] },
        { "role": "user", "content": "more" },
    ]});
    assert_eq!(written(request.clone(), |_| {}).ok(), Some(request.clone()));
    let chat = AnthropicMessages.decode_json(&request).expect("read");
    assert_eq!(chat.messages.len(), 3);
    let calls = (chat.messages.iter().flat_map(|m| &m.content))
        .filter(|c| matches!(c, Content::ToolCall { .. } | Content::ToolResult { .. }))
        .count();
    assert_eq!(calls, 0);
}
