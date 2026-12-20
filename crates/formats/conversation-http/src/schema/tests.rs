//! Cross-format checks of the shared schema helpers, which are private to
//! this crate.

use respan_gateway_conversation::{Assembled, Content, Finish, Output};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::{self, StatusCode};
use serde_json::{Value, json};

use crate::Schema;
use crate::anthropic::AnthropicMessages;
use crate::gemini::GeminiGenerate;
use crate::openai::OpenAiChat;
use crate::responses::OpenAiResponses;
use crate::schema::errors::answer;
use crate::schema::{Own, decode_content, encode_content};

/// Asserts `a` and `b` are the same events, their natives by `C`'s JSON.
#[track_caller]
pub(crate) fn assert_same<C: Schema>(a: &[Output], b: &[Output]) {
    let json = |events: &[Output]| -> Vec<Option<Value>> {
        let natives = events.iter().filter_map(|e| match e {
            Output::Start(start) => Some(&start.native),
            Output::BlockFields { native, .. } | Output::BlockNative { native, .. } => Some(native),
            Output::Native(native) | Output::Finish(Finish::Native { native, .. }) => Some(native),
            _ => None,
        });
        natives.map(|n| C::value(n).cloned()).collect()
    };
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    assert_eq!(json(a), json(b));
}

#[test]
fn a_cache_marker_stays_with_its_own_part_among_equal_text() {
    let old = json!([
        { "type": "text", "text": "A", "cache_control": { "type": "ephemeral" } },
        { "type": "text", "text": "A" },
    ]);
    let mut content = decode_content::<AnthropicMessages>(&old).expect("read");
    // A part that says more is text with its own native, and so equal text
    // beside it is a part of its own.
    assert!(matches!(&content[0], Content::Text { native, .. } if !native.is_empty()));
    assert_eq!(content[1], Content::from("A"));
    content.insert(0, Content::from("B"));
    content.push(Content::from("A"));
    let written = encode_content::<AnthropicMessages>(&content).expect("content");
    assert_eq!(written[0], json!({"type":"text","text":"B"}));
    assert_eq!(written[1], old[0], "the marker stays with its own part");
    assert_eq!(written[2], json!({"type":"text","text":"A"}));
    assert_eq!(written[3], json!({"type":"text","text":"A"}));
    // Another format drops a cache marker.
    let dropped = encode_content::<OpenAiChat>(&content).expect("content");
    assert_eq!(dropped[1], json!({"type":"text","text":"A"}));
}

#[test]
fn a_translated_error_keeps_each_formats_schema() {
    let shapes = [
        json!({"type": "error", "error": {"type": "overloaded_error", "message": ""}}),
        json!({"type": "https://tools.ietf.org/html/rfc7231#section-6.5.1", "title": "bad", "status": 400}),
        json!({"error": null, "type": "error", "message": "nope"}),
        json!({"object": "error", "message": {"detail": [{"msg": "Field required"}]}}),
        json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "quota"}}),
    ];
    for shape in shapes {
        let mut refused = http::Response::new(Bytes::from(shape.to_string()));
        *refused.status_mut() = StatusCode::BAD_REQUEST;
        let fault = answer(&OpenAiChat, refused);
        let words = (json!(fault.code()), json!(fault.message()));
        let openai = OpenAiChat::error_body(&fault);
        let anthropic = AnthropicMessages::error_body(&fault);
        assert!(!fault.message().is_empty(), "{shape}");
        for error in [&openai["error"], &anthropic["error"]] {
            assert_eq!(
                (error["type"].clone(), error["message"].clone()),
                words,
                "{shape}"
            );
        }
        assert!(openai["error"]["code"].is_string(), "{shape}");
        assert!(openai["error"].get("error").is_none(), "{shape}");
    }
}

#[test]
fn usage_is_written_only_where_each_count_has_a_field() {
    use crate::schema::{UsageFields, check_usage};
    use respan_gateway_conversation::Usage;

    let has = |cache_writes, reasoning| UsageFields {
        cache_writes,
        reasoning,
    };
    let mut usage = Usage::new(10, 5);
    usage.cached_input_tokens = 4;
    assert!(check_usage(&usage, has(false, false)).is_ok());

    usage.cache_write_input_tokens = 6;
    assert!(check_usage(&usage, has(true, false)).is_ok());
    assert!(
        check_usage(&usage, has(false, false)).is_err(),
        "a cache write has nowhere to go"
    );
    usage.cache_write_input_tokens = 7;
    assert!(
        check_usage(&usage, has(true, false)).is_err(),
        "the parts exceed the input"
    );

    usage.cache_write_input_tokens = 0;
    usage.reasoning_tokens = 6;
    assert!(check_usage(&usage, has(false, true)).is_err());
    assert!(check_usage(&usage, has(false, false)).is_ok());

    let mut huge = Usage::new(u64::MAX, 1);
    assert!(
        check_usage(&huge, has(true, true)).is_err(),
        "the total overflows"
    );
    huge.output_tokens = 0;
    assert!(check_usage(&huge, has(true, true)).is_ok());
}

#[test]
fn a_web_search_is_asked_of_each_provider_in_its_own_terms() {
    let v =
        json!({ "messages": [{ "role": "user", "content": "news?" }], "web_search_options": {} });
    let input = OpenAiChat.decode_json(&v).expect("read");
    assert_eq!(input.provider_tools.len(), 1);
    let anthropic = AnthropicMessages.encode_request(&input).expect("anthropic");
    let search = json!({ "type": "web_search_20250305", "name": "web_search" });
    assert_eq!(anthropic["tools"], json!([search]));
    let gemini = GeminiGenerate.encode_request(&input).expect("gemini");
    assert_eq!(gemini["tools"], json!([{ "googleSearch": {} }]));
    let responses = OpenAiResponses.encode_request(&input).expect("responses");
    assert_eq!(responses["tools"], json!([{ "type": "web_search" }]));
    let chat = OpenAiChat.encode_request(&input).expect("chat");
    assert_eq!(chat["web_search_options"], json!({}));
    let anthropic = AnthropicMessages
        .decode_json(&anthropic.into())
        .expect("read");
    assert_eq!(
        OpenAiChat.encode_request(&anthropic).expect("chat")["web_search_options"],
        json!({})
    );
}

#[test]
fn a_searchs_bounds_and_hints_go_only_to_its_own_format() {
    let search = json!({
        "type": "web_search_20260209", "name": "web_search", "max_uses": 3,
        "cache_control": { "type": "ephemeral" },
    });
    let v = json!({ "messages": [{ "role": "user", "content": "hi" }], "tools": [search] });
    let input = AnthropicMessages.decode_json(&v).expect("read");
    let back = AnthropicMessages.encode_request(&input).expect("anthropic");
    assert_eq!(back["tools"], json!([search]));
    let responses = OpenAiResponses.encode_request(&input).expect("responses");
    assert_eq!(responses["tools"], json!([{ "type": "web_search" }]));
    let v = json!({ "input": "hi", "tools": [{ "type": "web_search_preview", "search_context_size": "low" }] });
    let input = OpenAiResponses.decode_json(&v).expect("read");
    assert_eq!(
        OpenAiResponses.encode_request(&input).expect("responses")["tools"],
        v["tools"]
    );
    let anthropic = AnthropicMessages.encode_request(&input).expect("anthropic");
    let plain = json!({ "type": "web_search_20250305", "name": "web_search" });
    assert_eq!(anthropic["tools"], json!([plain]));
}

#[test]
fn a_searchs_domains_and_place_reach_each_format_that_has_them() {
    let place = json!({ "type": "approximate", "city": "Paris", "country": "FR", "timezone": "Europe/Paris" });
    let search = json!({ "type": "web_search_20250305", "name": "web_search",
        "allowed_domains": ["example.com"], "user_location": place, "max_uses": 2 });
    let v = json!({ "messages": [{ "role": "user", "content": "hi" }], "tools": [search] });
    let input = AnthropicMessages.decode_json(&v).expect("read");
    assert_eq!(
        AnthropicMessages.encode_request(&input).expect("anthropic")["tools"],
        json!([search])
    );
    let responses = OpenAiResponses.encode_request(&input).expect("responses");
    assert_eq!(
        responses["tools"],
        json!([{ "type": "web_search", "filters": { "allowed_domains": ["example.com"] }, "user_location": place }])
    );
    let chat = OpenAiChat.encode_request(&input).expect("chat");
    assert_eq!(
        chat["web_search_options"],
        json!({ "user_location": { "type": "approximate", "approximate": {
            "city": "Paris", "country": "FR", "timezone": "Europe/Paris" } } })
    );
    let back = OpenAiResponses
        .decode_json(&responses.into())
        .expect("read");
    let anthropic = AnthropicMessages.encode_request(&back).expect("anthropic");
    assert_eq!(
        anthropic["tools"][0]["allowed_domains"],
        json!(["example.com"])
    );
    assert_eq!(anthropic["tools"][0]["user_location"], place);
}

#[test]
fn a_google_search_beside_another_google_tool_stays_geminis_own() {
    let v = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "tools": [{ "googleSearch": {}, "urlContext": {} }],
    });
    let input = GeminiGenerate.decode_json(&v).expect("read");
    assert!(input.provider_tools.is_empty());
    assert_eq!(
        GeminiGenerate.encode_request(&input).expect("gemini")["tools"],
        v["tools"]
    );
}

#[test]
fn sampling_beyond_temperature_reaches_each_format_that_has_it() {
    let v = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "topK": 40, "seed": 7, "presencePenalty": 0.5 },
    });
    let input = GeminiGenerate.decode_json(&v).expect("read");
    assert_eq!(
        GeminiGenerate.encode_request(&input).expect("gemini")["generationConfig"],
        v["generationConfig"]
    );
    let chat = OpenAiChat.encode_request(&input).expect("chat");
    assert_eq!(chat["seed"], 7);
    assert!(chat.get("presence_penalty").is_none());
    assert!(chat.get("top_k").is_none());
    let anthropic = AnthropicMessages.encode_request(&input).expect("anthropic");
    assert_eq!(anthropic["top_k"], 40);
    assert!(anthropic.get("seed").is_none());
    let input = OpenAiChat
        .decode_json(&json!({ "messages": [{ "role": "user", "content": "hi" }],
            "seed": 3, "presence_penalty": 0, "frequency_penalty": 0.1 }))
        .expect("read");
    assert_eq!(input.options.frequency_penalty, Some(0.1));
    let gemini = GeminiGenerate.encode_request(&input).expect("gemini");
    assert_eq!(gemini["generationConfig"], json!({ "seed": 3 }));
    let mut wide = input.clone();
    wide.options.seed = Some(1 << 40);
    let gemini = GeminiGenerate.encode_request(&wide).expect("gemini");
    assert!(gemini.get("generationConfig").is_none());
}

#[test]
fn a_newer_claude_is_sent_no_sampling_it_refuses_by_another_formats_client() {
    let sampled = |model: &str, temperature: f64| {
        let mut v =
            json!({ "model": model, "temperature": temperature, "top_p": 0.9, "top_k": 40 });
        let v = v.as_object_mut().expect("an object");
        AnthropicMessages::translated(&respan_gateway_conversation::Input::default(), v);
        let mut keys: Vec<_> = v.keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(sampled("claude-opus-5-5", 0.5), ["model"]);
    assert_eq!(sampled("claude-opus-4-7", 1.0), ["model", "temperature"]);
    assert_eq!(
        sampled("claude-opus-4-6", 0.5),
        ["model", "temperature", "top_k", "top_p"]
    );
}

#[test]
fn an_allowed_tool_set_narrows_the_tools_where_a_format_can() {
    let function = |n: &str| json!({ "type": "function", "function": { "name": n } });
    let v = json!({ "messages": [{ "role": "user", "content": "x" }],
        "tools": [function("a"), function("b"), function("c")],
        "tool_choice": { "type": "allowed_tools", "allowed_tools": {
            "mode": "required", "tools": [function("a"), function("b")] } } });
    let input = OpenAiChat.decode_json(&v).expect("read");
    assert!(input.native.is_empty());
    assert_eq!(
        OpenAiChat.encode_request(&input).expect("chat")["tool_choice"],
        v["tool_choice"]
    );
    let responses = OpenAiResponses.encode_request(&input).expect("responses");
    assert_eq!(
        responses["tool_choice"],
        json!({ "type": "allowed_tools", "mode": "required", "tools": [
            { "type": "function", "name": "a" }, { "type": "function", "name": "b" }] })
    );
    let gemini = GeminiGenerate.encode_request(&input).expect("gemini");
    assert_eq!(
        gemini["toolConfig"]["functionCallingConfig"],
        json!({ "mode": "ANY", "allowedFunctionNames": ["a", "b"] })
    );
    let anthropic = AnthropicMessages.encode_request(&input).expect("anthropic");
    assert_eq!(anthropic["tool_choice"], json!({ "type": "any" }));
    let back = GeminiGenerate.decode_json(&gemini.into()).expect("read");
    assert_eq!(
        OpenAiChat.encode_request(&back).expect("chat")["tool_choice"],
        v["tool_choice"]
    );
}

#[test]
fn a_service_tier_reaches_gemini_by_its_own_name() {
    let chat = |tier: &str| {
        OpenAiChat
            .decode_json(
                &json!({ "messages": [{ "role": "user", "content": "x" }], "service_tier": tier }),
            )
            .expect("read")
    };
    let tier = |tier: &str| {
        GeminiGenerate
            .encode_request(&chat(tier))
            .expect("gemini")
            .get("serviceTier")
            .cloned()
    };
    assert_eq!(tier("flex"), Some(json!("flex")));
    assert_eq!(tier("default"), Some(json!("standard")));
    assert_eq!(tier("auto"), None);
    let v = json!({ "contents": [{ "role": "user", "parts": [{ "text": "x" }] }], "serviceTier": "standard" });
    let input = GeminiGenerate.decode_json(&v).expect("read");
    assert!(input.native.is_empty());
    assert_eq!(
        GeminiGenerate.encode_request(&input).expect("gemini")["serviceTier"],
        "standard"
    );
    assert_eq!(
        OpenAiChat.encode_request(&input).expect("chat")["service_tier"],
        "default"
    );
}

#[test]
fn an_images_detail_reaches_each_format_that_reads_it_finely() {
    let image = |detail: &str| {
        json!({ "messages": [{ "role": "user", "content": [
        { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=", "detail": detail } }] }] })
    };
    let input = OpenAiChat.decode_json(&image("high")).expect("read");
    assert_eq!(
        OpenAiChat.encode_request(&input).expect("chat")["messages"],
        image("high")["messages"]
    );
    let gemini = GeminiGenerate.encode_request(&input).expect("gemini");
    assert_eq!(
        gemini["contents"][0]["parts"][0]["mediaResolution"],
        json!({ "level": "MEDIA_RESOLUTION_HIGH" })
    );
    let responses = OpenAiResponses.encode_request(&input).expect("responses");
    assert_eq!(responses["input"][0]["content"][0]["detail"], "high");
    let mut finest = gemini.clone();
    finest["contents"][0]["parts"][0]["mediaResolution"] =
        json!({ "level": "MEDIA_RESOLUTION_ULTRA_HIGH" });
    let back = GeminiGenerate.decode_json(&finest.into()).expect("read");
    assert_eq!(
        OpenAiChat.encode_request(&back).expect("chat")["messages"][0]["content"][0]["image_url"]["detail"],
        "high"
    );
}

#[test]
fn whether_claude_shows_its_thinking_is_the_kinds() {
    let v = json!({ "model": "claude-opus-5-5", "max_tokens": 64,
        "thinking": { "type": "adaptive", "display": "omitted" },
        "messages": [{ "role": "user", "content": "hi" }] });
    let input = AnthropicMessages.decode_json(&v).expect("read");
    assert_eq!(
        input.options.reasoning.as_ref().and_then(|r| r.summary),
        Some(false)
    );
    assert_eq!(
        AnthropicMessages.encode_request(&input).expect("anthropic")["thinking"],
        v["thinking"]
    );
    let gemini = GeminiGenerate.encode_request(&input).expect("gemini");
    assert_eq!(
        gemini["generationConfig"]["thinkingConfig"]["includeThoughts"],
        false
    );
    let v = json!({ "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingBudget": 2048, "includeThoughts": true } } });
    let input = GeminiGenerate.decode_json(&v).expect("read");
    assert_eq!(
        AnthropicMessages.encode_request(&input).expect("anthropic")["thinking"],
        json!({ "type": "enabled", "budget_tokens": 2048, "display": "summarized" })
    );
}

#[test]
fn a_safety_identifier_is_the_end_user_and_keeps_its_spelling() {
    let v =
        json!({ "messages": [{ "role": "user", "content": "hi" }], "safety_identifier": "u-1" });
    let input = OpenAiChat.decode_json(&v).expect("read");
    assert_eq!(input.options.safety_identifier.as_deref(), Some("u-1"));
    assert!(input.native.is_empty());
    let anthropic = AnthropicMessages.encode_request(&input).expect("anthropic");
    assert_eq!(anthropic["metadata"], json!({ "user_id": "u-1" }));
    let sent = OpenAiChat.encode_request(&input).expect("chat");
    assert_eq!(sent.get("safety_identifier"), Some(&json!("u-1")));
    assert!(sent.get("user").is_none());
    let v = json!({ "input": "hi", "safety_identifier": "u-2" });
    let input = OpenAiResponses.decode_json(&v).expect("read");
    let sent = OpenAiResponses.encode_request(&input).expect("responses");
    assert_eq!(sent.get("safety_identifier"), Some(&json!("u-2")));
    assert_eq!(
        OpenAiChat.encode_request(&input).expect("chat")["safety_identifier"],
        "u-2"
    );
}

#[test]
fn a_gemini_function_beside_a_google_tool_still_reaches_another_format() {
    let schema = json!({ "type": "object", "properties": { "city": { "type": "string" } } });
    let weather = json!({ "name": "get_weather", "parametersJsonSchema": schema });
    let both = json!({ "name": "both", "parameters": {}, "parametersJsonSchema": {} });
    let v = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "tools": [{ "functionDeclarations": [weather, both] }, { "urlContext": {} }, { "googleSearch": {} }],
    });
    let input = GeminiGenerate.decode_json(&v).expect("read");
    assert_eq!(
        GeminiGenerate.encode_request(&input).expect("gemini")["tools"],
        v["tools"]
    );
    let anthropic = AnthropicMessages.encode_request(&input).expect("anthropic");
    assert_eq!(
        anthropic["tools"],
        json!([
            { "name": "get_weather", "input_schema": schema },
            { "type": "web_fetch_20250910", "name": "web_fetch" },
            { "type": "web_search_20250305", "name": "web_search" },
        ])
    );
    let mut added = input.clone();
    added.tools.push(respan_gateway_conversation::Tool::new(
        "lookup",
        Value::Null,
    ));
    let sent = GeminiGenerate.encode_request(&added).expect("gemini");
    assert_eq!(sent["tools"].as_array().map(Vec::len), Some(4));
    assert_eq!(
        sent["tools"][3],
        json!({ "functionDeclarations": [{ "name": "lookup" }] })
    );
}

#[test]
fn claudes_paused_search_reaches_a_chat_client_as_an_incomplete_answer() {
    let body = json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "claude",
        "content": [
            { "type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": { "query": "news" } },
            { "type": "web_search_tool_result", "tool_use_id": "srvtoolu_1", "content": [] },
            { "type": "text", "text": "It rained.", "citations": [
                { "type": "web_search_result_location", "url": "https://example.com", "cited_text": "rain" },
            ] },
        ],
        "stop_reason": "pause_turn",
        "usage": { "input_tokens": 5, "output_tokens": 3 },
    });
    let mut events = Vec::new();
    AnthropicMessages
        .decode_body(&body, &mut events)
        .expect("a response");
    let mut whole = Assembled::default();
    events
        .iter()
        .try_for_each(|e| whole.push(e))
        .expect("assembled");
    let chat = OpenAiChat.encode_whole(&whole).expect("a chat body");
    assert_eq!(chat["choices"][0]["message"]["content"], "It rained.");
    assert_eq!(chat["choices"][0]["finish_reason"], "length");
    let back = AnthropicMessages.encode_whole(&whole).expect("anthropic");
    assert_eq!(back["stop_reason"], "pause_turn");
}

/// A Chat request whose tool says `strict` as `strict`.
fn strict_tool_request(strict: serde_json::Value) -> respan_gateway_conversation::Input {
    OpenAiChat
        .decode_json(&json!({
            "messages": [{ "role": "user", "content": "x" }],
            "tools": [{ "type": "function", "function": {
                "name": "lookup", "strict": strict, "parameters": { "type": "object" } } }],
        }))
        .expect("read")
}

#[test]
fn a_strict_tool_is_only_strict_where_a_format_can_say_it() {
    let chat = strict_tool_request(json!(true));
    let sent = GeminiGenerate.encode_request(&chat).expect("gemini");
    assert!(!serde_json::Value::from(sent).to_string().contains("strict"));
    let sent = OpenAiResponses.encode_request(&chat).expect("responses");
    assert_eq!(sent["tools"][0]["strict"], true);
}

#[test]
fn a_strict_tool_and_schema_keep_their_promise_across_formats() {
    let chat = strict_tool_request(json!(true));
    let anthropic = AnthropicMessages.encode_request(&chat).expect("anthropic");
    assert_eq!(anthropic["tools"][0]["strict"], true);
    let back = AnthropicMessages
        .decode_json(&anthropic.into())
        .expect("read");
    assert_eq!(back.tools[0].strict, Some(true));
    assert!(back.tools[0].native.is_empty());
    let schema = json!({ "type": "object" });
    let v = json!({ "messages": [{ "role": "user", "content": "x" }], "response_format": {
        "type": "json_schema", "json_schema": { "name": "r", "schema": schema, "strict": true } } });
    let chat = OpenAiChat.decode_json(&v).expect("read");
    assert!(chat.native.is_empty());
    let responses = OpenAiResponses.encode_request(&chat).expect("responses");
    assert_eq!(
        responses["text"]["format"],
        json!({ "type": "json_schema", "name": "r", "schema": schema, "strict": true })
    );
    assert_eq!(
        OpenAiChat.encode_request(&chat).expect("chat")["response_format"],
        v["response_format"]
    );
}

#[test]
fn not_asking_for_a_strict_tool_says_nothing_to_another_format() {
    let chat = strict_tool_request(json!(false));
    let gemini = GeminiGenerate.encode_request(&chat).expect("a request");
    let declaration = &gemini["tools"][0]["functionDeclarations"][0];
    assert_eq!(declaration["name"], "lookup");
    assert!(declaration.get("strict").is_none());
    let claude = AnthropicMessages.encode_request(&chat).expect("a request");
    assert!(claude["tools"][0].get("strict").is_none());
    assert!(
        crate::bedrock::BedrockConverse
            .encode_request(&chat)
            .is_ok()
    );
}

#[test]
fn a_strict_tool_keeps_its_promise_in_openais_formats() {
    let chat = strict_tool_request(json!(true));
    let responses = OpenAiResponses.encode_request(&chat).expect("a request");
    assert_eq!(responses["tools"][0]["strict"], true);
    let back = OpenAiChat.encode_request(&chat).expect("a request");
    assert_eq!(back["tools"][0]["function"]["strict"], true);
}

#[test]
fn a_strict_that_is_no_boolean_stays_native() {
    let chat = strict_tool_request(json!("yes"));
    assert_eq!(chat.tools[0].strict, Some(false));
    let back = OpenAiChat.encode_request(&chat).expect("a request");
    assert_eq!(back["tools"][0]["function"]["strict"], "yes");
}

#[test]
fn a_tool_the_kind_cannot_say_costs_another_format_only_that_tool() {
    let body = json!({ "model": "m", "input": [{ "role": "user", "content": "hi" }], "tools": [
        { "type": "file_search", "vector_store_ids": ["vs_1"] },
        { "type": "function", "name": "f", "parameters": { "type": "object" }, "strict": false },
    ] });
    let chat = OpenAiResponses.decode_json(&body).expect("read");
    let sent = AnthropicMessages.encode_request(&chat).expect("anthropic");
    assert_eq!(sent["tools"].as_array().map(Vec::len), Some(1));
    assert_eq!(sent["tools"][0]["name"], "f");
    let back = OpenAiResponses.encode_request(&chat).expect("responses");
    assert_eq!(
        back["tools"], body["tools"],
        "its own format keeps the list"
    );
}

#[test]
fn a_tool_call_cut_at_the_token_limit_is_still_written_whole() {
    let call = json!({ "id": "call_1", "type": "function",
        "function": { "name": "f", "arguments": "{\"code\": \"def f(" } });
    let body = json!({ "id": "c1", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{ "index": 0, "finish_reason": "length",
            "message": { "role": "assistant", "content": null, "tool_calls": [call] } }],
        "usage": { "prompt_tokens": 5, "completion_tokens": 9, "total_tokens": 14 } });
    let mut events = Vec::new();
    OpenAiChat.decode_body(&body, &mut events).expect("read");
    let mut whole = Assembled::default();
    for e in &events {
        whole.push(e).expect("pushed");
    }
    let written = AnthropicMessages.encode_whole(&whole).expect("anthropic");
    assert_eq!(written["content"][0]["input"], json!({}), "{written}");
    assert_eq!(written["stop_reason"], "max_tokens", "{written}");
    let written = GeminiGenerate.encode_whole(&whole).expect("gemini");
    let part = &written["candidates"][0]["content"]["parts"][0];
    assert_eq!(part["functionCall"]["args"], json!({}), "{written}");
}

#[test]
fn a_gemini_clients_own_call_keeps_its_thinking_as_it_asked() {
    use respan_gateway_http::raw::Original;
    let body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "low" } },
    });
    let raw = Bytes::from(body.to_string());
    let request = http::Request::builder()
        .method("POST")
        .uri("/v1beta/models/gemini-3-flash-preview:generateContent")
        .body(raw.clone())
        .expect("request");
    let original = Original::new(request);
    let mut chat = GeminiGenerate.decode_request(raw).expect("read");
    chat.model = Some("gemini-3-flash-preview".into());
    let mut head = http::Request::new(()).into_parts().0;
    let call = Some(&original);
    let mut encoder =
        super::exchange::post(GeminiGenerate, &mut head, Some(&chat), call, None).expect("a call");
    let mut frames = Vec::new();
    encoder.encode(&chat, &mut frames).expect("encoded");
    let sent: Value = serde_json::from_slice(&frames.concat()).expect("json");
    let thinking = &sent["generationConfig"]["thinkingConfig"];
    assert_eq!(thinking, &json!({ "thinkingLevel": "low" }), "{sent}");
}

#[test]
fn openai_request_options_survive_both_openai_formats() {
    let fields = json!({
        "prompt_cache_key": "shared-prefix",
        "prompt_cache_retention": "24h",
        "prompt_cache_options": {"mode": "explicit", "ttl": "30m"},
        "safety_identifier": "safety-id",
        "service_tier": "default",
        "user": "legacy-id",
    });
    let mut chat = fields.clone();
    chat["messages"] = json!([{"role": "user", "content": "hi"}]);
    let mut responses = fields.clone();
    responses["input"] = json!("hi");

    for input in [
        OpenAiChat.decode_json(&chat).expect("read Chat"),
        OpenAiResponses
            .decode_json(&responses)
            .expect("read Responses"),
    ] {
        for sent in [
            OpenAiChat.encode_request(&input).expect("write Chat"),
            OpenAiResponses
                .encode_request(&input)
                .expect("write Responses"),
        ] {
            for (key, expected) in fields.as_object().expect("request options object") {
                assert_eq!(sent.get(key), Some(expected), "{key}");
            }
        }
    }
}

#[test]
fn unseeded_gemini_stream_uri_drives_provider_streaming_across_schemas() {
    use crate::bedrock::BedrockConverse;
    use respan_gateway_http::raw::Original;

    let body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
    });
    let raw = Bytes::from(body.to_string());
    let mut chat = GeminiGenerate.decode_request(raw.clone()).expect("read");
    chat.model = Some("gemini-2.5-flash".into());

    let post_with = |uri: &'static str| {
        let request = http::Request::builder()
            .method("POST")
            .uri(uri)
            .body(raw.clone())
            .expect("request");
        Original::new(request)
    };

    let encode_with = |schema_name: &str, uri: &'static str| {
        let original = post_with(uri);
        let mut head = http::Request::new(()).into_parts().0;
        let mut frames = Vec::new();
        match schema_name {
            "gemini" => {
                let mut enc = super::exchange::post(
                    GeminiGenerate,
                    &mut head,
                    Some(&chat),
                    Some(&original),
                    None,
                )
                .expect("gemini call");
                enc.encode(&chat, &mut frames).expect("encode");
            }
            "bedrock" => {
                let mut enc = super::exchange::post(
                    BedrockConverse,
                    &mut head,
                    Some(&chat),
                    Some(&original),
                    None,
                )
                .expect("bedrock call");
                enc.encode(&chat, &mut frames).expect("encode");
            }
            "openai" => {
                let mut enc = super::exchange::post(
                    OpenAiChat,
                    &mut head,
                    Some(&chat),
                    Some(&original),
                    None,
                )
                .expect("openai call");
                enc.encode(&chat, &mut frames).expect("encode");
            }
            "anthropic" => {
                let mut enc = super::exchange::post(
                    AnthropicMessages,
                    &mut head,
                    Some(&chat),
                    Some(&original),
                    None,
                )
                .expect("anthropic call");
                enc.encode(&chat, &mut frames).expect("encode");
            }
            "responses" => {
                let mut enc = super::exchange::post(
                    OpenAiResponses,
                    &mut head,
                    Some(&chat),
                    Some(&original),
                    None,
                )
                .expect("responses call");
                enc.encode(&chat, &mut frames).expect("encode");
            }
            other => panic!("unexpected schema {other}"),
        }
        let body: Value = serde_json::from_slice(&frames.concat()).expect("json");
        (head.uri.to_string(), body)
    };

    for stream_uri in [
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent",
    ] {
        let (uri, _) = encode_with("gemini", stream_uri);
        assert_eq!(
            uri, "/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
            "{stream_uri}"
        );
        let (uri, _) = encode_with("bedrock", stream_uri);
        assert_eq!(
            uri, "/model/gemini-2.5-flash/converse-stream",
            "{stream_uri}"
        );
        for body_stream_schema in ["openai", "anthropic", "responses"] {
            let (_, body) = encode_with(body_stream_schema, stream_uri);
            assert_eq!(
                body.get("stream"),
                Some(&json!(true)),
                "{body_stream_schema} {stream_uri}: {body}"
            );
        }
    }

    let unary_uri = "/v1beta/models/gemini-2.5-flash:generateContent";
    let (uri, _) = encode_with("gemini", unary_uri);
    assert_eq!(uri, "/models/gemini-2.5-flash:generateContent");
    let (uri, _) = encode_with("bedrock", unary_uri);
    assert_eq!(uri, "/model/gemini-2.5-flash/converse");
    for body_stream_schema in ["openai", "anthropic", "responses"] {
        let (_, body) = encode_with(body_stream_schema, unary_uri);
        assert_ne!(
            body.get("stream"),
            Some(&json!(true)),
            "{body_stream_schema}: {body}"
        );
    }
}
