use super::*;
use crate::anthropic::AnthropicMessages;
use crate::gemini::GeminiGenerate;
use crate::openai::OpenAiChat;
use crate::schema::{Own, Schema};
use respan_gateway_core::Fault;

use super::encode::reason_of;
use super::request::is_synthetic;
use respan_gateway_conversation::Delta;
use respan_gateway_http::Decoder;
use respan_gateway_http::bytes::{Bytes, BytesMut};

use respan_gateway_conversation::{Content, Media, MediaSource, Role, ToolChoice};

/// The responses of `chunks`, each decoded in turn.
fn decode(chunks: &[Value]) -> Result<Vec<Output>, Fault> {
    let mut reader = GeminiDecoder::default();
    let mut out = Vec::new();
    for c in chunks {
        reader.event(Bytes::from(format!("data: {c}\n\n")), &mut out)?;
    }
    reader.end(Ok(()), &mut out)?;
    Ok(out)
}

fn decode_body(v: &Value) -> Vec<Output> {
    let mut out = Vec::new();
    GeminiDecoder::default()
        .body(v, &mut out)
        .expect("a whole response");
    out
}

fn stream_of(replies: &[Output]) -> Result<String, Fault> {
    let mut enc = EventStream::default();
    let mut out = BytesMut::new();
    for reply in replies {
        enc.encode_into(reply, &mut out)?;
    }
    enc.end_into(&Ok(()), &mut out)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn stream_events(stream: &str) -> Vec<Value> {
    let data = stream
        .split("\n\n")
        .filter_map(|e| e.lines().find_map(|l| l.strip_prefix("data: ")));
    data.filter_map(|d| serde_json::from_str(d).ok()).collect()
}

fn body_of(replies: &[Output]) -> Result<Value, Fault> {
    let mut whole = Assembled::default();
    replies.iter().try_for_each(|r| whole.push(r))?;
    GeminiGenerate.encode_whole(&whole)
}

fn uri(path: &str) -> http::Uri {
    path.parse().expect("a uri")
}

fn written(body: Value, edit: impl FnOnce(&mut Input)) -> Result<Value, Fault> {
    let mut chat = GeminiGenerate.decode_json(&body).expect("read");
    edit(&mut chat);
    Ok(GeminiGenerate.encode_request(&chat)?.into())
}

#[test]
fn a_path_names_the_model_and_the_method() {
    let call = |p: &str| call_of(&uri(p)).map(|(m, s)| (m, s.to_owned()));
    assert_eq!(
        call("/v1beta/models/gemini-2.5-flash:generateContent"),
        Some(("gemini-2.5-flash".into(), "generateContent".into()))
    );
    assert_eq!(
        call("/gw/v1beta/models/g:streamGenerateContent?alt=sse"),
        Some(("g".into(), "streamGenerateContent".into()))
    );
    // An escaped model name is unescaped, as a gateway's route names one.
    assert_eq!(
        call("/v1beta/models/openai%2Fgpt-4o:generateContent"),
        Some(("openai/gpt-4o".into(), "generateContent".into()))
    );
    assert!(GeminiGenerate::streams(&uri(
        "/v1beta/models/g:streamGenerateContent?alt=sse"
    )));
    assert!(!GeminiGenerate::streams(&uri(
        "/v1beta/models/g:generateContent"
    )));
    for no in [
        "/v1beta/models/g:countTokens",
        "/v1beta/models:generateContent",
        "/v1/chat/completions",
        "/v1beta/tunedModels/g:generateContent",
    ] {
        assert_eq!(call(no), None, "{no}");
    }
}

#[test]
fn a_call_is_posted_to_the_path_of_its_model_and_method() {
    let mut chat = Input::default();
    chat.model = Some("models/gemini-2.5-flash".into());
    let target = |chat: &Input, stream| GeminiGenerate.target(chat, stream);
    assert_eq!(
        target(&chat, false).expect("a path"),
        Some("/models/gemini-2.5-flash:generateContent".into())
    );
    assert_eq!(
        target(&chat, true).expect("a path"),
        Some("/models/gemini-2.5-flash:streamGenerateContent?alt=sse".into())
    );
    chat.model = Some("../x".into());
    assert!(target(&chat, false).is_err());
    chat.model = None;
    assert!(target(&chat, false).is_err());
}

#[test]
fn a_request_reads_as_the_conversation_it_says_and_writes_back() {
    let body = json!({
        "systemInstruction": { "parts": [{ "text": "be brief" }] },
        "contents": [
            { "role": "user", "parts": [{ "text": "weather in Paris?" }] },
            { "role": "model", "parts": [
                { "text": "checking" },
                { "functionCall": { "name": "weather", "args": { "city": "Paris" } },
                  "thoughtSignature": "sig" },
            ] },
            { "role": "user", "parts": [
                { "functionResponse": { "name": "weather", "response": { "temp": 21 } } },
            ] },
        ],
        "tools": [{ "functionDeclarations": [{
            "name": "weather", "description": "d",
            "parameters": { "type": "OBJECT", "properties": { "city": { "type": "STRING" } } },
        }] }],
        "toolConfig": { "functionCallingConfig": { "mode": "ANY", "allowedFunctionNames": ["weather"] } },
        "generationConfig": { "temperature": 0.5, "topP": 0.9, "maxOutputTokens": 50,
            "stopSequences": ["END"], "candidateCount": 1 },
    });
    let chat = GeminiGenerate.decode_json(&body).expect("read");
    assert!(chat.native.is_empty(), "{:?}", chat.native);
    assert_eq!(chat.messages[0].role, Role::System);
    assert_eq!(chat.messages[0].text(), "be brief");
    assert_eq!(chat.messages[1].role, Role::User);
    assert_eq!(chat.messages[2].role, Role::Assistant);
    let Content::ToolCall {
        id,
        name,
        arguments,
        native,
        ..
    } = &chat.messages[2].content[1]
    else {
        panic!("a call: {:?}", chat.messages[2]);
    };
    assert!(is_synthetic(id));
    assert_eq!(name, "weather");
    assert_eq!(arguments, r#"{"city":"Paris"}"#);
    assert!(native.is_empty());
    // Its signature is the part after it.
    assert_eq!(
        chat.messages[2].content[2],
        Content::Signature("sig".into())
    );
    // The result finds its call by name.
    let Content::ToolResult {
        id: answered,
        content,
        ..
    } = &chat.messages[3].content[0]
    else {
        panic!("a result");
    };
    assert_eq!(answered, id);
    assert_eq!(content, &[Content::from(r#"{"temp":21}"#)]);
    assert_eq!(chat.tools[0].name, "weather");
    assert_eq!(
        chat.tools[0].parameters,
        json!({ "type": "object", "properties": { "city": { "type": "string" } } })
    );
    assert_eq!(
        chat.options.tool_choice,
        Some(ToolChoice::Tool("weather".into()))
    );
    assert_eq!(chat.options.max_output_tokens, Some(50));
    assert_eq!(chat.options.temperature, Some(0.5));
    assert_eq!(chat.options.top_p, Some(0.9));
    assert_eq!(chat.options.stop, ["END"]);

    // Written again, the tools say JSON Schema, and no id the format made.
    let written = written(body, |_| {}).expect("a request");
    assert_eq!(
        written["contents"][1]["parts"][1]["functionCall"],
        json!({
        "name": "weather", "args": { "city": "Paris" } })
    );
    assert_eq!(
        written["contents"][1]["parts"][1]["thoughtSignature"],
        "sig"
    );
    assert_eq!(
        written["contents"][2]["parts"][0]["functionResponse"],
        json!({
        "name": "weather", "response": { "temp": 21 } })
    );
    assert_eq!(
        written["systemInstruction"],
        json!({ "parts": [{ "text": "be brief" }] })
    );
    assert_eq!(
        written["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
        json!({
        "type": "object", "properties": { "city": { "type": "string" } } })
    );
    assert_eq!(
        written["toolConfig"]["functionCallingConfig"],
        json!({
        "mode": "ANY", "allowedFunctionNames": ["weather"] })
    );
    assert_eq!(
        written["generationConfig"],
        json!({
        "temperature": 0.5, "topP": 0.9, "maxOutputTokens": 50, "stopSequences": ["END"] })
    );
    assert!(written.get("model").is_none());
}

#[test]
fn a_request_reads_the_same_in_the_apis_own_field_names() {
    let own = json!({
        "system_instruction": { "parts": [{ "text": "be brief" }] },
        "contents": [
            { "role": "user", "parts": [
                { "text": "weather here?" },
                { "inline_data": { "mime_type": "image/png", "data": "aGk=" } },
                { "file_data": { "mime_type": "application/pdf", "file_uri": "gs://b/f" } },
            ] },
            { "role": "model", "parts": [
                { "function_call": { "name": "weather", "args": { "zip_code": "75001" } },
                  "thought_signature": "sig" },
            ] },
            { "role": "user", "parts": [
                { "function_response": { "name": "weather", "response": { "temp_c": 21 } } },
            ] },
        ],
        "tools": [{ "function_declarations": [{
            "name": "weather",
            "parameters": { "type": "OBJECT", "properties": { "zip_code": {
                "any_of": [{ "type": "STRING", "max_length": 5 }], "default": { "a_b": 1 },
            } } },
        }] }],
        "tool_config": { "function_calling_config": {
            "mode": "ANY", "allowed_function_names": ["weather"] } },
        "generation_config": { "top_p": 0.9, "max_output_tokens": 50, "stop_sequences": ["END"],
            "response_mime_type": "application/json",
            "response_json_schema": { "properties": { "in_c": { "type": "number" } } },
            "thinking_config": { "thinking_budget": 100 } },
        "safety_settings": [{ "category": "HARM_CATEGORY_HARASSMENT", "threshold": "OFF" }],
    });
    let json = json!({
        "systemInstruction": { "parts": [{ "text": "be brief" }] },
        "contents": [
            { "role": "user", "parts": [
                { "text": "weather here?" },
                { "inlineData": { "mimeType": "image/png", "data": "aGk=" } },
                { "fileData": { "mimeType": "application/pdf", "fileUri": "gs://b/f" } },
            ] },
            { "role": "model", "parts": [
                { "functionCall": { "name": "weather", "args": { "zip_code": "75001" } },
                  "thoughtSignature": "sig" },
            ] },
            { "role": "user", "parts": [
                { "functionResponse": { "name": "weather", "response": { "temp_c": 21 } } },
            ] },
        ],
        "tools": [{ "functionDeclarations": [{
            "name": "weather",
            "parameters": { "type": "OBJECT", "properties": { "zip_code": {
                "anyOf": [{ "type": "STRING", "maxLength": 5 }], "default": { "a_b": 1 },
            } } },
        }] }],
        "toolConfig": { "functionCallingConfig": {
            "mode": "ANY", "allowedFunctionNames": ["weather"] } },
        "generationConfig": { "topP": 0.9, "maxOutputTokens": 50, "stopSequences": ["END"],
            "responseMimeType": "application/json",
            "responseJsonSchema": { "properties": { "in_c": { "type": "number" } } },
            "thinkingConfig": { "thinkingBudget": 100 } },
        "safetySettings": [{ "category": "HARM_CATEGORY_HARASSMENT", "threshold": "OFF" }],
    });
    let read = |body: &Value| GeminiGenerate.decode_json(body).expect("read");

    // Another format's provider gets all of it.
    let chat = OpenAiChat.encode_json(&read(&own)).expect("a request");
    assert_eq!(chat["messages"][0]["content"], "be brief");
    assert_eq!(chat["tools"][0]["function"]["name"], "weather");
    assert_eq!(chat["messages"][1]["content"][1]["type"], "image_url");
    let call = &chat["messages"][2]["tool_calls"][0]["function"];
    assert_eq!(call["arguments"], r#"{"zip_code":"75001"}"#);

    // And Gemini gets each field once, its tools as the client wrote them.
    let written = |body: &Value| {
        let mut v = GeminiGenerate
            .encode_request(&read(body))
            .expect("a request");
        GeminiGenerate::respell(body, &mut v);
        v
    };
    // What only Gemini reads goes back in the spelling it came in.
    let mut expected = written(&json);
    let safety = expected.shift_remove("safetySettings");
    expected.insert("safety_settings".into(), safety.expect("settings"));
    expected["tools"][0]["functionDeclarations"][0]["parameters"] =
        own["tools"][0]["function_declarations"][0]["parameters"].clone();
    assert_eq!(written(&own), expected);
}

#[test]
fn a_name_that_is_not_geminis_keeps_its_spelling() {
    let schema = json!({
        "type": "object",
        "$defs": { "max_length": { "type": "integer" } },
        "properties": { "any_of": { "$ref": "#/$defs/max_length" } },
        "patternProperties": { "^min_items": { "type": "string" } },
        "dependentRequired": { "max_items": ["any_of"] },
        "const": { "any_of": 1 },
        "enum": [{ "min_length": 1, "nullable": true }],
    });
    let body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "tools": [{ "functionDeclarations": [{ "name": "f", "parameters": schema }] }],
        "generationConfig": {
            "responseMimeType": "application/json", "responseSchema": schema, "host_option": 1 },
        "host_trace_id": "t",
        "labels": { "cost_center": "a" },
    });
    let input = GeminiGenerate.decode_json(&body).expect("read");
    let native = GeminiGenerate::fields(&input.native);
    assert_eq!(native["host_trace_id"], "t");
    assert_eq!(native["labels"], json!({ "cost_center": "a" }));
    assert_eq!(native["generationConfig"], json!({ "host_option": 1 }));
    assert_eq!(input.tools[0].parameters, schema);

    let mut written = GeminiGenerate.encode_request(&input).expect("a request");
    GeminiGenerate::respell(&body, &mut written);
    assert_eq!(Value::from(written), body);
}

#[test]
fn a_call_signed_in_the_apis_own_spelling_is_not_signed_again() {
    let call = json!({
        "function_call": { "name": "f", "args": {}, "will_continue": false },
        "thought_signature": "sig",
    });
    let body = json!({ "contents": [
        { "role": "user", "parts": [{ "text": "hi" }] },
        { "role": "model", "parts": [call] },
    ] });
    let input = GeminiGenerate.decode_json(&body).expect("read");
    let mut written = GeminiGenerate.encode_request(&input).expect("a request");
    request::sign_calls(&mut written);
    assert_eq!(written["contents"][1]["parts"][0], call);
}

#[test]
fn signed_media_and_dual_spellings_do_not_duplicate_fields() {
    let body = json!({
        "contents": [{ "role": "model", "parts": [{
            "inline_data": { "mime_type": "image/png", "data": "aGk=" },
            "thought_signature": "sig",
        }] }],
        "tools": [{ "functionDeclarations": [{
            "name": "f",
            "parameters": { "type": "object", "maxLength": 5, "max_length": 9 },
        }] }],
        "generationConfig": { "maxOutputTokens": 50, "max_output_tokens": 99 },
    });
    let input = GeminiGenerate.decode_json(&body).expect("read");
    let written = GeminiGenerate.encode_request(&input).expect("a request");
    let part = &written["contents"][0]["parts"][0];
    assert_eq!(part["thoughtSignature"], "sig");
    assert!(part.get("thought_signature").is_none(), "{part}");
    assert_eq!(written["generationConfig"]["maxOutputTokens"], 50);
    assert!(
        written["generationConfig"]
            .get("max_output_tokens")
            .is_none()
    );
    let params = &written["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"];
    assert_eq!(params["maxLength"], 5);
    assert!(params.get("max_length").is_none(), "{params}");
}

#[test]
fn what_the_kind_has_no_form_for_stays_native_and_goes_back() {
    let body = json!({
        "contents": [{ "role": "user", "parts": [
            { "text": "hi" },
            { "videoMetadata": { "startOffset": "1s" }, "fileData": { "mimeType": "video/mp4", "fileUri": "gs://v" } },
        ] }],
        "safetySettings": [{ "category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "BLOCK_NONE" }],
        "tools": [{ "googleMaps": {} }],
        "toolConfig": { "functionCallingConfig": { "mode": "VALIDATED" } },
        "generationConfig": { "responseLogprobs": true, "thinkingConfig": { "thinkingBudget": -1 }, "temperature": 1 },
    });
    let chat = GeminiGenerate.decode_json(&body).expect("read");
    let native = GeminiGenerate::fields(&chat.native);
    for key in ["safetySettings", "tools", "toolConfig", "generationConfig"] {
        assert!(native.contains_key(key), "{key}");
    }
    assert_eq!(
        native["generationConfig"],
        json!({ "responseLogprobs": true, "thinkingConfig": { "thinkingBudget": -1 } })
    );
    assert_eq!(chat.options.temperature, Some(1.0));
    assert!(matches!(chat.messages[0].content[1], Content::Native(..)));
    let back = written(body.clone(), |_| {}).expect("a request");
    assert_eq!(back["safetySettings"], body["safetySettings"]);
    assert_eq!(back["tools"], body["tools"]);
    assert_eq!(back["toolConfig"], body["toolConfig"]);
    assert_eq!(back["contents"], body["contents"]);
    assert_eq!(back["generationConfig"]["responseLogprobs"], true);
    assert_eq!(back["generationConfig"]["temperature"], 1.0);
}

#[test]
fn a_wildcard_type_is_not_sent() {
    for mime in ["image/*", "IMAGE/*"] {
        let image = Media::new(mime, MediaSource::Url("u".into()));
        assert_eq!(
            media_part(&image),
            json!({ "fileData": { "fileUri": "u" } }),
            "{mime}"
        );
    }
}

#[test]
fn a_jpg_is_sent_as_the_jpeg_gemini_takes() {
    let bytes = Media::new("image/jpg", MediaSource::Bytes(vec![1].into()));
    assert_eq!(media_part(&bytes)["inlineData"]["mimeType"], "image/jpeg");
    let url = Media::new("IMAGE/JPG", MediaSource::Url("u".into()));
    assert_eq!(media_part(&url)["fileData"]["mimeType"], "image/jpeg");
}

#[test]
fn media_reads_by_its_mime_type_and_writes_as_it_came() {
    let body = json!({ "contents": [{ "role": "user", "parts": [
        { "inlineData": { "mimeType": "image/png", "data": "aGk=" } },
        { "inlineData": { "mimeType": "audio/wav", "data": "aGk=" } },
        { "fileData": { "mimeType": "application/pdf", "fileUri": "https://x/y.pdf" } },
    ] }] });
    let chat = GeminiGenerate.decode_json(&body).expect("read");
    let parts = &chat.messages[0].content;
    assert!(matches!(parts[0], Content::Image(..)));
    assert!(matches!(parts[1], Content::Audio(..)));
    assert!(matches!(parts[2], Content::Document(..)));
    let back = written(body.clone(), |_| {}).expect("a request");
    assert_eq!(back["contents"], body["contents"]);
}

#[test]
fn results_of_one_turn_are_one_content_and_name_their_tools() {
    let mut chat = Input::new([
        respan_gateway_conversation::Message::new(Role::User, "go"),
        {
            let mut m = respan_gateway_conversation::Message::new(Role::Assistant, "");
            m.content = vec![
                Content::tool_call("call_a", "one", "{}"),
                Content::tool_call("call_b", "two", r#"{"x":1}"#),
            ];
            m
        },
    ]);
    for (id, text) in [("call_b", "plain"), ("call_a", r#"{"k":1}"#)] {
        let mut m = respan_gateway_conversation::Message::new(Role::User, "");
        m.content = vec![Content::tool_result(id, vec![text.into()], id == "call_a")];
        chat.messages.push(m);
    }
    let v = GeminiGenerate.encode_request(&chat).expect("a request");
    let contents = &v["contents"];
    assert_eq!(contents.as_array().map(Vec::len), Some(3));
    assert_eq!(contents[1]["parts"][0]["functionCall"]["id"], "call_a");
    assert_eq!(
        contents[2]["parts"],
        json!([
            { "functionResponse": { "name": "two", "response": { "output": "plain" }, "id": "call_b" } },
            { "functionResponse": { "name": "one", "response": { "k": 1 }, "id": "call_a" } },
        ])
    );
    // A result of an unknown call is named by its id.
    chat.messages.push({
        let mut m = respan_gateway_conversation::Message::new(Role::User, "");
        m.content = vec![Content::tool_result("nope", vec!["x".into()], false)];
        m
    });
    let v = GeminiGenerate.encode_request(&chat).expect("a request");
    assert_eq!(
        v["contents"][2]["parts"][2]["functionResponse"]["name"],
        "nope"
    );
    // A Responses turn's text drops its fields, and images and documents are `parts`.
    let annotated = json!([{ "type": "file_citation", "file_id": "f" }]);
    let text = |t: &str| json!({ "type": "input_text", "text": t, "annotations": annotated });
    let body = json!({ "model": "m", "input": [
        { "role": "user", "content": "go" },
        { "type": "function_call", "call_id": "a", "name": "run", "arguments": "{}" },
        { "type": "function_call", "call_id": "b", "name": "run", "arguments": "{}" },
        { "type": "function_call_output", "call_id": "a", "output": [text("a chart"),
            { "type": "input_image", "image_url": "data:image/png;base64,iVBORw==" },
            { "type": "input_file", "file_data": "data:application/pdf;base64,JVBERi0=", "filename": "r.pdf" }] },
        { "type": "function_call_output", "call_id": "b", "output": [text(r#"{"ok":true}"#)] },
    ] });
    let chat = crate::responses::OpenAiResponses
        .decode_json(&body)
        .expect("read");
    let written = GeminiGenerate.encode_request(&chat).expect("written");
    assert_eq!(
        written["contents"][2]["parts"],
        json!([
            { "functionResponse": { "name": "run", "id": "a", "response": { "output": "a chart" }, "parts": [
                { "inlineData": { "mimeType": "image/png", "data": "iVBORw==" } },
                { "inlineData": { "mimeType": "application/pdf", "data": "JVBERi0=", "displayName": "r.pdf" } },
            ] } },
            { "functionResponse": { "name": "run", "id": "b", "response": { "ok": true } } },
        ])
    );
}

#[test]
fn structured_output_is_a_mime_type_and_a_schema() {
    let schema = json!({ "type": "object", "properties": { "a": { "type": "integer" } } });
    let body = json!({ "contents": [{ "parts": [{ "text": "x" }] }],
        "generationConfig": { "responseMimeType": "application/json",
            "responseSchema": { "type": "OBJECT", "properties": { "a": { "type": "INTEGER" } } } } });
    let chat = GeminiGenerate.decode_json(&body).expect("read");
    assert!(chat.native.is_empty());
    assert_eq!(
        chat.options.response_format,
        Some(respan_gateway_conversation::ResponseFormat::JsonSchema {
            name: "response".into(),
            description: None,
            schema: schema.clone(),
            strict: None,
        })
    );
    let back = written(body, |_| {}).expect("a request");
    assert_eq!(
        back["generationConfig"],
        json!({
        "responseMimeType": "application/json", "responseJsonSchema": schema })
    );
    let json_object = json!({ "contents": [{ "parts": [{ "text": "x" }] }],
        "generationConfig": { "responseMimeType": "application/json" } });
    let chat = GeminiGenerate.decode_json(&json_object).expect("read");
    assert_eq!(
        chat.options.response_format,
        Some(respan_gateway_conversation::ResponseFormat::JsonObject)
    );
}

#[test]
fn what_gemini_cannot_say_is_dropped_or_its_nearest() {
    let one = json!({ "contents": [{ "parts": [{ "text": "x" }] }] });
    let refused = |edit: fn(&mut Input)| written(one.clone(), edit).is_err();
    let body = |edit: fn(&mut Input)| written(one.clone(), edit).expect("written");
    assert_eq!(body(|c| c.user = Some("u".into())), body(|_| {}));
    assert_eq!(
        body(|c| c.options.parallel_tool_calls = Some(false)),
        body(|_| {})
    );
    assert!(refused(|c| c.messages.clear()));
    // A message of what Gemini drops alone is left out.
    let withheld = |c: &mut Input| {
        let mut m = respan_gateway_conversation::Message::new(Role::Assistant, "");
        m.content = vec![Content::Withheld("w".into())];
        c.messages.push(m);
    };
    assert_eq!(body(withheld), body(|_| {}));
    let late = body(|c| {
        let m = respan_gateway_conversation::Message::new(Role::System, "late");
        c.messages.push(m);
    });
    assert_eq!(
        late["contents"][1],
        json!({ "role": "user", "parts": [{ "text": "late" }] })
    );
    assert!(!refused(|c| c.options.parallel_tool_calls = Some(true)));
    // Another format's native fields are dropped.
    assert!(!refused(|c| {
        c.native = OpenAiChat::with_fields(&c.native, |f| _ = f.insert("seed".into(), 1.into()));
    }));
}

fn text_chunk(text: &str) -> Value {
    json!({ "candidates": [{ "content": { "role": "model", "parts": [{ "text": text }] }, "index": 0 }],
        "modelVersion": "gemini-x", "responseId": "r1" })
}

fn last_chunk(text: &str, reason: &str) -> Value {
    let mut v = text_chunk(text);
    v["candidates"][0]["finishReason"] = reason.into();
    v["usageMetadata"] = json!({ "promptTokenCount": 4, "candidatesTokenCount": 2,
        "thoughtsTokenCount": 3, "cachedContentTokenCount": 1, "totalTokenCount": 9 });
    v
}

#[test]
fn a_stream_is_a_block_of_text_a_finish_and_usage() {
    let events =
        decode(&[text_chunk("Hel"), text_chunk("lo"), last_chunk("!", "STOP")]).expect("events");
    let mut usage = Usage::default();
    for e in &events {
        if let Output::Usage(u) = e {
            usage += u;
        }
    }
    assert_eq!(
        usage,
        Usage {
            input_tokens: 4,
            output_tokens: 5,
            cached_input_tokens: 1,
            reasoning_tokens: 3,
            ..Usage::default()
        }
    );
    let words: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Output::Delta {
                delta: Delta::Text(t),
                block,
            } => Some((*block, t.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(words, [(0, "Hel"), (0, "lo"), (0, "!")]);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Output::Start(s) if s.id == "r1" && s.model == "gemini-x"))
    );
    assert!(events.contains(&Output::finished(Finish::Stop)));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Output::BlockStart { .. }))
            .count(),
        1
    );
}

#[test]
fn a_finish_keeps_the_whole_last_response_and_ignores_later_events() {
    let mut last = last_chunk("Hi", "STOP");
    let other = json!({"index": 1, "finishReason": "MAX_TOKENS"});
    last["candidates"] = json!([last["candidates"][0], other]);
    let error = json!({"error": {"message": "overloaded"}});
    assert!(decode(std::slice::from_ref(&error)).is_err());
    let events = decode(&[
        last,
        text_chunk("late"),
        json!({"usageMetadata": {"candidatesTokenCount": 20}}),
        error,
    ])
    .expect("complete");
    assert!(events.contains(&Output::text(0, "Hi")));
    assert!(!events.contains(&Output::text(1, "late")));
    let tokens: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Output::Usage(u) => Some(u.output_tokens),
            _ => None,
        })
        .collect();
    assert_eq!(tokens, [5]);
    let extra = events.iter().find_map(|e| match e {
        Output::Native(n) => GeminiGenerate::value(n)?.get("candidate"),
        _ => None,
    });
    assert_eq!(extra, Some(&other));
}

#[test]
fn an_empty_finish_reason_does_not_end_the_stream() {
    let mut first = text_chunk("Hi");
    first["candidates"][0]["finishReason"] = "".into();
    let empty = json!({"promptFeedback": {"blockReason": ""}});
    let events = decode(&[empty, first, last_chunk("!", "STOP")]).expect("complete");
    assert!(events.contains(&Output::text(0, "!")));
}

#[test]
fn a_stream_that_ends_without_a_finish_was_cut() {
    let cut = decode(&[text_chunk("Hel")]);
    assert!(cut.is_err());
}

#[test]
fn a_native_chunk_cannot_bypass_a_filter_that_edits_its_text() {
    let mut events = decode(&[last_chunk("upstream text", "STOP")]).expect("events");
    let text = events.iter_mut().find_map(|event| match event {
        Output::Delta {
            delta: Delta::Text(text),
            ..
        } => Some(text),
        _ => None,
    });
    *text.expect("text delta") = "filtered text".into();
    let stream = stream_of(&events).expect("stream");
    assert!(stream.contains("filtered text"));
    assert!(!stream.contains("upstream text"));
}

#[test]
fn a_tool_use_prompt_is_input_and_is_written_back_as_it_came() {
    let metadata = json!({
        "promptTokenCount": 10, "toolUsePromptTokenCount": 150,
        "candidatesTokenCount": 20, "totalTokenCount": 180 });
    let usage = usage_of(&metadata).expect("usage");
    assert_eq!((usage.input_tokens, usage.output_tokens), (160, 20));
    assert_eq!(usage_body(&usage, &extra_usage(&metadata)), Some(metadata));
    let elsewhere = usage_body(&usage, &Map::new()).expect("usage");
    assert_eq!(
        (
            elsewhere["promptTokenCount"].clone(),
            elsewhere["totalTokenCount"].clone()
        ),
        (json!(160), json!(180))
    );
}

#[test]
fn search_grounding_does_not_count_tool_context_as_input() {
    let body = json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": "answer" }] },
            "groundingMetadata": { "webSearchQueries": ["weather"] },
            "finishReason": "STOP", "index": 0
        }],
        "usageMetadata": {
            "promptTokenCount": 10, "toolUsePromptTokenCount": 150,
            "candidatesTokenCount": 20, "totalTokenCount": 180
        }
    });
    let events = decode_body(&body);
    let usage = events.iter().find_map(|event| match event {
        Output::Usage(usage) => Some(usage.input_tokens),
        _ => None,
    });
    assert_eq!(usage, Some(10));
    let written = body_of(&events).expect("body");
    assert_eq!(written["usageMetadata"]["promptTokenCount"], 10);
    assert_eq!(written["usageMetadata"]["toolUsePromptTokenCount"], 150);
    assert_eq!(written["usageMetadata"]["totalTokenCount"], 180);

    let url_context = json!({
        "promptTokenCount": 10, "toolUsePromptTokenCount": 150,
        "candidatesTokenCount": 20
    });
    assert_eq!(usage_of(&url_context).expect("usage").input_tokens, 160);

    let mut grounding = text_chunk("answer");
    grounding["candidates"][0]["groundingMetadata"] = json!({ "webSearchQueries": ["weather"] });
    let mut usage = last_chunk("", "STOP");
    usage["usageMetadata"] = json!({
        "promptTokenCount": 10, "toolUsePromptTokenCount": 150,
        "candidatesTokenCount": 20
    });
    let events = decode(&[grounding, usage]).expect("stream");
    assert!(events.iter().any(|event| matches!(
        event,
        Output::Usage(Usage {
            input_tokens: 10,
            ..
        })
    )));
    let canonical: Vec<_> = events
        .iter()
        .filter(|event| super::decode::Chunk::of(event).is_none())
        .cloned()
        .collect();
    let streamed = stream_events(&stream_of(&canonical).expect("encoded stream"));
    let last_usage = streamed
        .iter()
        .find_map(|chunk| chunk.get("usageMetadata"))
        .expect("usageMetadata");
    assert_eq!(last_usage["promptTokenCount"], 10);
    assert_eq!(last_usage["toolUsePromptTokenCount"], 150);
    assert_eq!(last_usage["totalTokenCount"], 180);

    let extra_candidate = json!({
        "candidates": [
            {
                "content": { "role": "model", "parts": [{ "text": "first" }] },
                "finishReason": "STOP", "index": 0
            },
            {
                "content": { "role": "model", "parts": [{ "text": "second" }] },
                "groundingMetadata": { "webSearchQueries": ["weather"] },
                "finishReason": "STOP", "index": 1
            }
        ],
        "usageMetadata": {
            "promptTokenCount": 10, "toolUsePromptTokenCount": 150,
            "candidatesTokenCount": 20, "totalTokenCount": 180
        }
    });
    let extra_events = decode_body(&extra_candidate);
    let extra_written = body_of(&extra_events).expect("multi-candidate body");
    assert_eq!(extra_written["usageMetadata"]["promptTokenCount"], 10);
    assert_eq!(extra_written["usageMetadata"]["totalTokenCount"], 180);

    let top_level = json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": "answer" }] },
            "finishReason": "STOP", "index": 0
        }],
        "groundingMetadata": { "webSearchQueries": ["weather"] },
        "usageMetadata": {
            "promptTokenCount": 10, "toolUsePromptTokenCount": 150,
            "candidatesTokenCount": 20, "totalTokenCount": 180
        }
    });
    let top_events = decode_body(&top_level);
    let top_written = body_of(&top_events).expect("top-level body");
    assert_eq!(top_written["usageMetadata"]["promptTokenCount"], 10);
    assert_eq!(top_written["usageMetadata"]["totalTokenCount"], 180);
}

#[test]
fn a_function_call_is_a_tool_block_and_stop_with_it_is_a_tool_use() {
    let chunk = json!({ "candidates": [{ "content": { "role": "model", "parts": [
        { "text": "ok" },
        { "functionCall": { "name": "f", "args": { "a": 1 } }, "thoughtSignature": "s" },
        { "text": "", "thoughtSignature": "t" },
    ] }, "finishReason": "STOP" }], "responseId": "r" });
    let events = decode(std::slice::from_ref(&chunk)).expect("events");
    let call = events.iter().find_map(|e| match e {
        Output::BlockStart {
            kind: Block::ToolCall { id, name },
            ..
        } => Some((id.clone(), name.clone())),
        _ => None,
    });
    assert_eq!(call, Some(("gemini_call_r_1".into(), "f".into())));
    assert!(events.contains(&Output::finished(Finish::ToolUse)));
    assert!(events.contains(&Output::arguments(1, r#"{"a":1}"#)));
    // Each signature is the kind's, over its part's block.
    assert!(events.contains(&Output::signature(Some(1), "s")));
    assert!(events.contains(&Output::signature(Some(2), "t")));
    assert_eq!(
        decode_body(&chunk),
        events
            .iter()
            .filter(|e| super::decode::Chunk::of(e).is_none())
            .cloned()
            .collect::<Vec<_>>()
    );

    // A Chat client has them in `extra_content`: the call's on its entry, the
    // text's on the message, whole and streamed.
    let google = |s: &str| json!({ "google": { "thought_signature": s } });
    let chat = crate::openai::OpenAiChat;
    let mut whole = Assembled::default();
    events
        .iter()
        .try_for_each(|e| whole.push(e))
        .expect("events");
    let message = chat.encode_whole(&whole).expect("a body")["choices"][0]["message"].take();
    assert_eq!(message["extra_content"], google("t"));
    assert_eq!(message["tool_calls"][0]["extra_content"], google("s"));
    let (mut stream, mut frames) = (chat.stream_encoder(Asked::default()), Vec::new());
    events
        .iter()
        .try_for_each(|e| stream.encode(e, &mut frames))
        .expect("a stream");
    stream.end(Ok(()), &mut frames).expect("end of stream");
    let text: String = frames.iter().map(|f| String::from_utf8_lossy(f)).collect();
    let deltas: Vec<Value> = text
        .split("\n\n")
        .filter_map(|e| serde_json::from_str(e.strip_prefix("data: ")?).ok())
        .map(|c: Value| c["choices"][0]["delta"].clone())
        .collect();
    assert!(
        deltas.contains(&json!({ "extra_content": google("t") })),
        "{text}"
    );
    let call = deltas.iter().find(|d| d["tool_calls"][0]["id"].is_string());
    assert_eq!(
        call.map(|d| &d["tool_calls"][0]["extra_content"]),
        Some(&google("s"))
    );

    // Sent back, the client's are its parts' again.
    let turn = json!({ "model": "gemini-3-pro", "messages": [
        { "role": "user", "content": "go" }, message,
    ] });
    let back = GeminiGenerate
        .encode_request(&chat.decode_json(&turn).expect("read"))
        .expect("a request");
    let parts = &Value::from(back)["contents"][1]["parts"];
    assert_eq!(parts[0]["thoughtSignature"], "t");
    assert_eq!(parts[1]["thoughtSignature"], "s");
}

#[test]
fn finish_reasons_map_to_the_kinds_and_back() {
    let reason = |r: &str| {
        decode_body(&last_chunk("x", r))
            .into_iter()
            .find_map(|e| match e {
                Output::Finish(f) => Some(f),
                _ => None,
            })
    };
    assert_eq!(reason("STOP"), Some(Finish::Stop));
    assert_eq!(reason("MAX_TOKENS"), Some(Finish::Length));
    assert_eq!(reason("SAFETY"), Some(Finish::Filtered));
    let recitation = reason("RECITATION").expect("a finish");
    assert_eq!(reason_of(&recitation).ok(), Some("RECITATION"));
    assert_eq!(FINISH.reason(&Finish::Filtered).ok(), Some("SAFETY"));
    assert_eq!(FINISH.reason(&Finish::ToolUse).ok(), Some("STOP"));
    let malformed = reason("MALFORMED_FUNCTION_CALL").expect("a finish");
    assert_eq!(reason_of(&malformed).ok(), Some("MALFORMED_FUNCTION_CALL"));
}

#[test]
fn a_blocked_prompt_is_filtered_and_written_as_it_came() {
    let v = json!({ "promptFeedback": { "blockReason": "SAFETY" },
        "usageMetadata": { "promptTokenCount": 3, "totalTokenCount": 3 } });
    let events = decode_body(&v);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Output::Finish(Finish::Native { .. })))
    );
    let again = body_of(&events).expect("a body");
    assert_eq!(again["promptFeedback"], v["promptFeedback"]);
    assert!(again.get("candidates").is_none());
    assert_eq!(again["usageMetadata"]["promptTokenCount"], 3);
}

#[test]
fn a_body_is_written_from_the_events_it_decoded_to() {
    let v = json!({
        "candidates": [{
            "content": { "role": "model", "parts": [
                { "text": "think", "thought": true },
                { "text": "answer" },
                { "functionCall": { "name": "f", "args": { "a": 1 }, "id": "c1" } },
            ] },
            "finishReason": "STOP", "index": 0,
            "safetyRatings": [{ "category": "X", "probability": "NEGLIGIBLE" }],
        }],
        "usageMetadata": { "promptTokenCount": 4, "candidatesTokenCount": 2, "thoughtsTokenCount": 3,
            "totalTokenCount": 9, "promptTokensDetails": [{ "modality": "TEXT", "tokenCount": 4 }] },
        "modelVersion": "gemini-x", "responseId": "r1",
    });
    let again = body_of(&decode_body(&v)).expect("a body");
    assert_eq!(again, v);
}

#[test]
fn a_stream_is_written_a_response_per_delta_and_a_last_with_the_finish() {
    let replies = [
        Output::start("r1", "gemini-x"),
        Output::block_start(0, Block::Text),
        Output::text(0, "Hel"),
        Output::text(0, "lo"),
        Output::block_end(0),
        Output::block_start(
            1,
            Block::ToolCall {
                id: "c".into(),
                name: "f".into(),
            },
        ),
        Output::arguments(1, r#"{"a":"#),
        Output::arguments(1, "1}"),
        Output::block_end(1),
        Output::Usage(Usage {
            input_tokens: 4,
            output_tokens: 5,
            cached_input_tokens: 1,
            reasoning_tokens: 3,
            ..Usage::default()
        }),
        Output::finished(Finish::ToolUse),
    ];
    let events = stream_events(&stream_of(&replies).expect("a stream"));
    let parts: Vec<Value> = events
        .iter()
        .flat_map(|e| {
            e["candidates"][0]["content"]["parts"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        parts,
        [
            json!({ "text": "Hel" }),
            json!({ "text": "lo" }),
            json!({ "functionCall": { "name": "f", "args": { "a": 1 }, "id": "c" } }),
        ]
    );
    let last = events.last().expect("a last response");
    assert_eq!(last["candidates"][0]["finishReason"], "STOP");
    assert_eq!(
        last["usageMetadata"],
        json!({
        "promptTokenCount": 4, "candidatesTokenCount": 2, "thoughtsTokenCount": 3,
        "cachedContentTokenCount": 1, "totalTokenCount": 9 })
    );
    assert_eq!(last["responseId"], "r1");
    assert_eq!(events[0]["modelVersion"], "gemini-x");
    assert_eq!(
        events
            .iter()
            .filter(|e| e.get("usageMetadata").is_some())
            .count(),
        1
    );
}

#[test]
fn what_another_format_says_is_dropped_and_what_none_can_is_refused() {
    let alien = Output::Native(AnthropicMessages::native(json!({ "type": "x" })));
    let stream = stream_of(std::slice::from_ref(&alien)).expect("a stream");
    assert!(!stream.contains("\"x\""), "{stream}");
    let body = body_of(&[alien]).expect("a body");
    assert!(!body.to_string().contains("\"x\""), "{body}");
    let video = Output::Native(GeminiGenerate::native(
        json!({ "type": "part", "part": { "executableCode": {} } }),
    ));
    assert!(stream_of(std::slice::from_ref(&video)).is_ok());
    // A cache write cannot be said.
    let mut usage = Usage::new(5, 1);
    usage.cache_write_input_tokens = 2;
    assert!(stream_of(&[Output::Usage(usage)]).is_err());
}

#[test]
fn an_error_body_is_googles() {
    let fault = Fault::bad_request("no good");
    let body = GeminiGenerate::error_body(&fault);
    assert_eq!(
        body,
        json!({ "error": { "code": 400, "message": "no good", "status": "INVALID_ARGUMENT" } })
    );
}

/// A history in which the model called `f` and `g` at once, `g` signed,
/// written for `model`.
fn signed_for(model: &str) -> Value {
    let body = json!({ "contents": [
        { "role": "user", "parts": [{ "text": "go" }] },
        { "role": "model", "parts": [
            { "functionCall": { "name": "f", "args": {} } },
            { "functionCall": { "name": "g", "args": {} }, "thoughtSignature": "own" }] },
        { "role": "user", "parts": [
            { "functionResponse": { "name": "f", "response": { "a": 1 } } },
            { "functionResponse": { "name": "g", "response": { "b": 2 } } }] },
    ] });
    written(body, |chat| chat.model = Some(model.into())).expect("a request")
}

#[test]
fn a_gemini_3_turns_first_call_without_a_signature_takes_the_placeholder() {
    for model in [
        "models/gemini-2.5-flash",
        "google/gemini-2.5-flash",
        "Gemini-2.5-Flash",
        "google/models/GEMINI-1-5-pro",
    ] {
        let parts = &signed_for(model)["contents"][1]["parts"];
        assert!(
            parts[0].get("thoughtSignature").is_none(),
            "{model}: {parts}"
        );
        assert_eq!(parts[1]["thoughtSignature"], "own");
    }
    for model in ["gemini-3-flash-preview", "gemini-10-flash", "other"] {
        let parts = &signed_for(model)["contents"][1]["parts"];
        assert_eq!(
            parts[0]["thoughtSignature"], SIGNATURE_PLACEHOLDER,
            "{model}"
        );
        assert_eq!(parts[1]["thoughtSignature"], "own");
    }
    assert!(needs_signatures(None));
}

/// The signatures of the `model` contents of `contents`, written for a Gemini 3
/// or later model: each content's parts as their signature, or `-` for none.
fn signatures(contents: Value) -> Vec<Vec<String>> {
    let body = json!({ "contents": contents });
    let v = written(body, |chat| chat.model = Some("gemini-4-argon".into())).expect("a request");
    let sig = |p: &Value| {
        p.get("thoughtSignature")
            .and_then(Value::as_str)
            .unwrap_or("-")
            .to_owned()
    };
    v["contents"]
        .as_array()
        .expect("contents")
        .iter()
        .filter(|c| c["role"] == "model")
        .map(|c| {
            c["parts"]
                .as_array()
                .expect("parts")
                .iter()
                .map(sig)
                .collect()
        })
        .collect()
}

#[test]
fn a_call_after_text_takes_the_placeholder_too() {
    // Gemini 3.8 and 4 refuse [call, text, call] with only the first call signed.
    let call = |n: &str| json!({ "functionCall": { "name": n, "args": {} } });
    let answer = |n: &str| json!({ "functionResponse": { "name": n, "response": {} } });
    let got = signatures(json!([
        { "role": "user", "parts": [{ "text": "go" }] },
        { "role": "model", "parts": [call("f"), call("g"), { "text": "and" }, call("h"), call("i")] },
        { "role": "user", "parts": [answer("f"), answer("g"), answer("h"), answer("i")] },
    ]));
    let p = SIGNATURE_PLACEHOLDER;
    assert_eq!(got, [[p, "-", "-", p, "-"]]);
}

#[test]
fn only_the_current_turn_is_signed() {
    // A turn starts at the last user content that answers no call.
    let call = json!({ "functionCall": { "name": "f", "args": {} } });
    let answer = json!({ "functionResponse": { "name": "f", "response": {} } });
    let got = signatures(json!([
        { "role": "user", "parts": [{ "text": "first" }] },
        { "role": "model", "parts": [call] },
        { "role": "user", "parts": [answer] },
        { "role": "model", "parts": [{ "text": "done" }] },
        { "role": "user", "parts": [{ "text": "second" }] },
        { "role": "model", "parts": [call] },
        { "role": "user", "parts": [answer] },
        { "role": "model", "parts": [call] },
    ]));
    let p = SIGNATURE_PLACEHOLDER;
    assert_eq!(got, [vec!["-"], vec!["-"], vec![p], vec![p]]);
}

/// Writes each value as one event whose data spans two lines.
struct TwoLines;

impl respan_gateway_http::Encoder<Output> for TwoLines {
    fn encode(&mut self, _: &Output, out: &mut Vec<Bytes>) -> Result<(), Fault> {
        out.push(respan_gateway_sse::event(None, "{\"a\":\n1}").into());
        Ok(())
    }
}

#[test]
fn a_json_array_element_joins_the_data_lines_of_its_event() {
    let mut array = JsonArray::new(Box::new(TwoLines));
    let mut out = BytesMut::new();
    for _ in 0..2 {
        array
            .encode_into(&Output::Finish(Finish::Stop), &mut out)
            .expect("written");
    }
    array.end_into(&Ok(()), &mut out).expect("ended");
    let elements: Value = serde_json::from_slice(&out).expect("one JSON array");
    assert_eq!(elements, json!([{ "a": 1 }, { "a": 1 }]));
}

#[test]
fn a_thinking_level_gemini_lacks_stays_native_and_the_kinds_is_its_own() {
    use respan_gateway_conversation::{Effort, Reasoning};
    for level in ["MINIMAL", "LOW", "MEDIUM", "HIGH", "XHIGH"] {
        let v = json!({ "contents": [{ "role": "user", "parts": [{ "text": "x" }] }],
            "generationConfig": { "thinkingConfig": { "thinkingLevel": level } } });
        let chat = GeminiGenerate.decode_json(&v).expect("read");
        assert!(chat.options.reasoning.is_some(), "{level}");
        assert_eq!(written(v.clone(), |_| {}).ok(), Some(v), "{level}");
    }
    let v = json!({ "contents": [{ "role": "user", "parts": [{ "text": "x" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "max" } } });
    assert!(
        GeminiGenerate
            .decode_json(&v)
            .expect("read")
            .options
            .reasoning
            .is_none()
    );
    assert_eq!(written(v.clone(), |_| {}).ok(), Some(v));
    let one = json!({ "contents": [{ "role": "user", "parts": [{ "text": "x" }] }] });
    let sent = written(one, |c| {
        c.options.reasoning = Some(Reasoning::effort(Effort::XHigh))
    });
    assert_eq!(
        sent.ok().map(|v| v["generationConfig"].clone()),
        Some(json!({ "thinkingConfig": { "thinkingLevel": "XHIGH" } }))
    );
}

#[test]
fn thinking_level_round_trip_preserves_original_case() {
    for (input_level, expected_encoded, expected_respelled) in [
        ("XHIGH", "XHIGH", "XHIGH"),
        ("xhigh", "XHIGH", "xhigh"),
        ("HIGH", "HIGH", "HIGH"),
    ] {
        let original = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "x" }] }],
            "generationConfig": { "thinkingConfig": { "thinkingLevel": input_level } },
        });
        let chat = GeminiGenerate.decode_json(&original).expect("read");
        let mut encoded = GeminiGenerate.encode_request(&chat).expect("encode");
        assert_eq!(
            encoded["generationConfig"]["thinkingConfig"]["thinkingLevel"], expected_encoded,
            "{input_level}"
        );
        GeminiGenerate::respell(&original, &mut encoded);
        assert_eq!(
            encoded["generationConfig"]["thinkingConfig"]["thinkingLevel"], expected_respelled,
            "{input_level}"
        );
    }
}

#[test]
fn native_gemini_round_trip_preserves_property_ordering_and_plain_mime() {
    let response_schema = json!({
        "type": "OBJECT",
        "properties": {
            "b": { "type": "STRING" },
            "a": { "type": "INTEGER" },
        },
        "propertyOrdering": ["b", "a"],
    });
    let tool_params = json!({
        "type": "OBJECT",
        "properties": {
            "city": { "type": "STRING" },
            "unit": { "type": "STRING", "nullable": true },
        },
        "propertyOrdering": ["city", "unit"],
    });
    let original = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "weather?" }] }],
        "tools": [{
            "functionDeclarations": [{
                "name": "get_weather",
                "description": "Fetch weather",
                "parameters": tool_params,
            }]
        }],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseSchema": response_schema,
        },
    });
    let chat = GeminiGenerate.decode_json(&original).expect("read");
    let mut encoded = GeminiGenerate.encode_request(&chat).expect("encode");
    GeminiGenerate::respell(&original, &mut encoded);
    assert_eq!(
        encoded["generationConfig"]["responseSchema"],
        response_schema
    );
    assert!(
        encoded["generationConfig"]
            .get("responseJsonSchema")
            .is_none()
    );
    let decl = &encoded["tools"][0]["functionDeclarations"][0];
    assert_eq!(decl["parameters"], tool_params);
    assert!(decl.get("parametersJsonSchema").is_none());

    // `responseMimeType: "text/plain"` survives even when `generationConfig` would be empty.
    let plain = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "responseMimeType": "text/plain" },
    });
    let chat = GeminiGenerate.decode_json(&plain).expect("read plain");
    let mut encoded = GeminiGenerate.encode_request(&chat).expect("encode plain");
    assert!(encoded.get("generationConfig").is_none());
    GeminiGenerate::respell(&plain, &mut encoded);
    assert_eq!(
        encoded["generationConfig"]["responseMimeType"],
        "text/plain"
    );
}

/// What a chat's `reasoning_effort` of `effort` to `model` asks of Gemini's
/// thinking, as a translated call writes it.
fn effort_thinking(model: &str, effort: &str) -> Result<Value, Fault> {
    let body = json!({ "model": model, "reasoning_effort": effort,
        "messages": [{ "role": "user", "content": "hi" }] });
    let chat = crate::openai::OpenAiChat.decode_request(Bytes::from(body.to_string()))?;
    let mut v = GeminiGenerate.encode_request(&chat)?;
    GeminiGenerate::translated(&chat, &mut v);
    Ok(Value::Object(v)["generationConfig"]["thinkingConfig"].clone())
}

#[test]
fn older_models_receive_no_translated_thinking_settings() {
    for thinking in [
        json!({"thinkingBudget": 2048}),
        json!({"includeThoughts": true}),
        json!({"thinkingLevel": "HIGH", "includeThoughts": false}),
    ] {
        let mut call = Map::from_iter([(
            "generationConfig".into(),
            json!({"temperature": 1, "thinkingConfig": thinking}),
        )]);
        let mut newer = call.clone();
        super::request::effort_thinking("gemini-2.0-flash", &mut call);
        assert_eq!(
            Value::Object(call),
            json!({"generationConfig": {"temperature": 1}})
        );
        super::request::effort_thinking("gemini-2.5-flash", &mut newer);
        let expected = if thinking.get("thinkingLevel").is_some() {
            json!({"thinkingBudget": 4096, "includeThoughts": false})
        } else {
            thinking
        };
        assert_eq!(newer["generationConfig"]["thinkingConfig"], expected);
    }
}

#[test]
fn a_chats_effort_is_the_thinking_its_gemini_has() {
    let budget = |n: u64, shown: bool| json!({ "thinkingBudget": n, "includeThoughts": shown });
    let level = |l: &str, shown: bool| json!({ "thinkingLevel": l, "includeThoughts": shown });
    let cases = [
        ("gemini-2.5-flash-lite", "none", budget(0, false)),
        ("gemini-2.5-flash-lite", "minimal", budget(512, true)),
        ("gemini-2.5-flash", "minimal", budget(1, true)),
        ("gemini-2.5-pro", "minimal", budget(128, true)),
        ("gemini-2.5-flash-lite", "low", budget(1024, true)),
        ("gemini-2.5-flash-lite", "medium", budget(2048, true)),
        ("gemini-2.5-flash-lite", "high", budget(4096, true)),
        ("gemini-3.5-flash-lite", "none", level("LOW", false)),
        ("gemini-3.5-flash-lite", "minimal", level("LOW", true)),
        ("gemini-3.5-flash-lite", "low", level("LOW", true)),
        ("gemini-3.5-flash-lite", "medium", level("HIGH", true)),
        ("gemini-3.5-flash-lite", "high", level("HIGH", true)),
        ("gemini-3-flash-preview", "none", level("MINIMAL", false)),
        ("gemini-3-flash-preview", "minimal", level("MINIMAL", true)),
        ("gemini-3-flash-preview", "medium", level("MEDIUM", true)),
        ("gemini-3.1-pro-preview", "minimal", level("LOW", true)),
        ("gemini-3.1-pro-preview", "medium", level("MEDIUM", true)),
        ("gemini-3-1-flash", "minimal", level("MINIMAL", true)),
        (
            "google/models/Gemini-3-1-Pro-Preview",
            "medium",
            level("MEDIUM", true),
        ),
        ("gemini-3-5-flash-lite", "medium", level("HIGH", true)),
        ("gemini-4-neon", "xhigh", level("XHIGH", true)),
        ("gemini-4.0-neon", "xhigh", level("XHIGH", true)),
        ("gemini-4-0-neon", "xhigh", level("XHIGH", true)),
        ("gemini-4.1-neon", "xhigh", level("HIGH", true)),
        ("gemini-2.0-flash", "high", Value::Null),
        ("google/GEMINI-2-0-FLASH", "high", Value::Null),
        ("models/gemini-2-5-flash", "minimal", budget(1, true)),
    ];
    for (model, effort, want) in cases {
        assert_eq!(
            effort_thinking(model, effort).ok(),
            Some(want),
            "{model} {effort}"
        );
    }
    assert_eq!(
        effort_thinking("gemini-2.5-flash", "xhigh").ok(),
        Some(budget(4096, true))
    );
}

#[test]
fn media_that_does_not_decode_is_refused_and_unusual_base64_is_read() {
    let read = |part: Value| {
        let body = json!({"contents": [{"role": "user", "parts": [part]}]});
        GeminiGenerate.decode_request(Bytes::from(body.to_string()))
    };
    let inline = |data: &str| json!({"inlineData": {"mimeType": "image/png", "data": data}});
    let cases = [
        (inline("aGVsbG8"), Ok(b"hello".to_vec())),
        (
            inline("not*base64!"),
            Err("`inlineData.data` is not valid base64"),
        ),
        (
            json!({"inlineData": {"data": "aGVsbG8="}}),
            Err("`inlineData.mimeType` is required"),
        ),
    ];
    let bytes = |chat: &Input| match chat.messages[0].content.first() {
        Some(Content::Image(m) | Content::Audio(m) | Content::Document(m)) => match &m.source {
            MediaSource::Bytes(bytes) => bytes.to_vec(),
            other => panic!("{other:?}"),
        },
        Some(Content::ToolResult { content, .. }) => match content.first() {
            Some(Content::Image(m)) => match &m.source {
                MediaSource::Bytes(bytes) => bytes.to_vec(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    for (part, read_as) in cases {
        let said = part.to_string();
        match (read(part), read_as) {
            (Ok(chat), Ok(expected)) => assert_eq!(bytes(&chat), expected, "{said}"),
            (Err(fault), Err(refusal)) => assert_eq!(fault.message(), refusal, "{said}"),
            (read, _) => panic!("{said}: {read:?}"),
        }
    }
}

#[test]
fn an_empty_text_beside_a_call_is_no_empty_part() {
    let call = json!({ "id": "c1", "type": "function",
        "function": { "name": "f", "arguments": "{}" } });
    let body = json!({ "model": "gemini-2.5-flash", "messages": [
        { "role": "system", "content": "" },
        { "role": "user", "content": "hi" },
        { "role": "assistant", "content": "", "tool_calls": [call] },
        { "role": "tool", "tool_call_id": "c1", "content": "ok" },
    ] });
    let chat = OpenAiChat
        .decode_request(Bytes::from(body.to_string()))
        .expect("read");
    let v = Value::Object(GeminiGenerate.encode_request(&chat).expect("written"));
    let call = json!({ "functionCall": { "name": "f", "args": {}, "id": "c1" } });
    assert_eq!(v["contents"][1]["parts"], json!([call]), "{v}");
    assert!(v.get("systemInstruction").is_none(), "{v}");
    // An empty text that carries a signature is Gemini's own, and kept.
    let signed = json!({ "contents": [{ "role": "model", "parts": [
        { "functionCall": { "name": "f", "args": {} } },
        { "text": "", "thoughtSignature": "t" },
    ] }] });
    let v = written(signed, |_| {}).expect("written");
    let kept = json!({ "text": "", "thoughtSignature": "t" });
    assert_eq!(v["contents"][0]["parts"][1], kept, "{v}");
}

/// Gemini has no part for a call the gateway ran: a client of it gets what
/// it got before such calls were shown.
#[test]
fn a_call_the_gateway_ran_and_its_result_are_left_out() {
    let reply = |ran: bool| {
        let text = |block: u32, text: &str| {
            [
                Output::block_start(block, Block::Text),
                Output::text(block, text),
                Output::block_end(block),
            ]
        };
        let mut events = vec![Output::start("r1", "gemini-x")];
        events.extend(text(0, "Looking."));
        if ran {
            let call = Block::GatewayCall {
                id: "call_1".into(),
                name: "gh__search".into(),
            };
            let result = Block::ToolResult {
                id: "call_1".into(),
                is_error: true,
            };
            events.extend([
                Output::block_start(1, call),
                Output::arguments(1, "{}"),
                Output::block_end(1),
                Output::block_start(2, result),
                Output::result(2, "no access"),
                Output::block_end(2),
            ]);
        }
        events.extend(text(3, "Done."));
        events.push(Output::usage(Usage::new(3, 2)));
        events.push(Output::finished(Finish::Stop));
        events
    };
    let stream = |ran| stream_of(&reply(ran)).expect("a stream");
    assert_eq!(stream(true), stream(false));
    let body = |ran| body_of(&reply(ran)).expect("a body");
    assert_eq!(body(true), body(false));
}

#[test]
fn translated_media_resolution_omitted_for_gemma_and_pre_gemini_3() {
    let translated = |model: &str| {
        let body = json!({
            "model": model,
            "messages": [{ "role": "user", "content": [
                { "type": "image_url", "image_url": {
                    "url": "data:image/png;base64,iVBORw0KGgo=", "detail": "high" } }
            ] }],
        });
        let chat = OpenAiChat
            .decode_request(Bytes::from(body.to_string()))
            .expect("read");
        let mut v = GeminiGenerate.encode_request(&chat).expect("written");
        GeminiGenerate::translated(&chat, &mut v);
        Value::Object(v)["contents"][0]["parts"][0]
            .get("mediaResolution")
            .cloned()
    };
    assert_eq!(translated("gemma-4-31b-it"), None);
    assert_eq!(translated("google/GEMMA-4-26B-A4B-IT"), None);
    assert_eq!(translated("gemini-2.5-flash"), None);
    assert_eq!(
        translated("gemini-3.8-flash"),
        Some(json!({ "level": "MEDIA_RESOLUTION_HIGH" }))
    );

    // Native Gemini requests keep an explicit per-part mediaResolution.
    let native = json!({
        "contents": [{ "role": "user", "parts": [{
            "inlineData": { "mimeType": "image/png", "data": "iVBORw0KGgo=" },
            "mediaResolution": { "level": "MEDIA_RESOLUTION_HIGH" },
        }] }],
    });
    let back = written(native, |c| c.model = Some("gemma-4-31b-it".into())).expect("written");
    assert_eq!(
        back["contents"][0]["parts"][0]["mediaResolution"],
        json!({ "level": "MEDIA_RESOLUTION_HIGH" })
    );
}
