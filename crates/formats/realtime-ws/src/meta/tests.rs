use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use respan_gateway_conversation::{Message, Role};
use respan_gateway_core::{FaultKind, Format, Native};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::Request;
use respan_gateway_http::{Body, ClientIo, Decoder};
use respan_gateway_realtime::{
    Audio, AudioFormat, Cause, Input, Modality, Output, Purpose, Session, Tool, ToolResult, Turns,
    Vad,
};
use serde_json::{Value, json};

use super::{Applied, MetaRealtime, inject_auth, input, output};
use crate::Natives as _;
use crate::openai::OpenAiRealtime;
use crate::session::say;

fn decode_client(model: Option<&str>, frames: &[Value]) -> Vec<Input> {
    let mut client = input::Client::new(model.map(str::to_owned));
    let mut out = Vec::new();
    for frame in frames {
        client
            .read(Bytes::from(frame.to_string()), &mut out)
            .expect("decode");
    }
    out
}

fn encode_provider(
    events: &[Input],
    voiced: bool,
    model: Option<&str>,
) -> Result<Vec<Value>, String> {
    let mut provider = input::Provider::new(
        model.map(str::to_owned),
        voiced,
        Applied::default(),
        say().0,
    );
    let mut frames = Vec::new();
    for event in events {
        if let Err(fault) = provider.write(event, &mut frames) {
            return Err(fault.message().to_owned());
        }
    }
    Ok(frames
        .into_iter()
        .map(|f| serde_json::from_slice(&f).expect("JSON"))
        .collect())
}

#[test]
fn handshake_strips_authorization_on_decode_and_injects_on_first_frame() {
    let handshake = json!({
        "model": "muse-realtime-voice-1.0",
        "authorization": { "access_token": "client-secret" },
        "session": {
            "instructions": "Be concise.",
            "delegation": { "type": "RESPONSES", "responses": { "model": "muse-ember-1.1" } },
            "audio": {
                "input": {
                    "format": { "type": "audio/pcm", "rate": 24000 },
                    "turn_detection": {
                        "create_response": true,
                        "vad_settings": { "type": "native_vad", "endpointing_delay_ms": 600 }
                    }
                },
                "output": {
                    "format": { "type": "audio/pcm", "rate": 24000 },
                    "voice": "rain"
                }
            }
        }
    });
    let events = decode_client(None, &[handshake]);
    let [Input::Session(session)] = events.as_slice() else {
        panic!("expected Input::Session, got {events:?}");
    };
    assert_eq!(session.model.as_deref(), Some("muse-realtime-voice-1.0"));
    assert_eq!(session.voice.as_deref(), Some("rain"));
    let native = MetaRealtime::fields(&session.native);
    assert!(!native.contains_key("authorization"));
    assert_eq!(
        Value::Object(native.clone()).pointer("/session/delegation/type"),
        Some(&json!("RESPONSES"))
    );

    let frames = encode_provider(&events, true, None).expect("encode");
    assert_eq!(frames.len(), 1);
    assert!(frames[0].get("authorization").is_none());
    assert_eq!(frames[0]["session"]["audio"]["output"]["voice"], "rain");
    assert_eq!(frames[0]["session"]["delegation"]["type"], "RESPONSES");

    let injected = inject_auth(Bytes::from(frames[0].to_string()), "provider-key").expect("inject");
    let parsed: Value = serde_json::from_slice(&injected).expect("JSON");
    assert_eq!(parsed["authorization"]["access_token"], "provider-key");
}

#[test]
fn non_meta_clients_strip_voice_and_resample_audio() {
    let mut s = Session::default();
    s.model = Some("muse-realtime-voice-1.0".into());
    s.voice = Some("alloy".into());
    s.input_audio = Some(AudioFormat::pcm16(16_000));
    let events = [
        Input::Session(s),
        Input::Audio {
            audio: Audio {
                data: Bytes::from(vec![0u8; 320]),
                format: AudioFormat::pcm16(16_000),
            },
            native: Native::default(),
        },
    ];
    let frames = encode_provider(&events, false, None).expect("encode");
    assert_eq!(frames.len(), 2);
    assert!(
        frames[0]["session"]["audio"]["output"]
            .get("voice")
            .is_none()
    );
    assert_eq!(
        frames[0]["session"]["audio"]["input"]["format"]["rate"],
        24000
    );
    assert_eq!(frames[1]["type"], "input_audio_buffer.append");
    assert_eq!(frames[1]["message"]["type"], "input_audio_buffer.append");
    assert!(frames[1]["message"]["audio"].is_string());
}

#[test]
fn vad_delay_snaps_and_manual_turns_allow_commit() {
    let mut s = Session::default();
    s.model = Some("muse-realtime-voice-1.0".into());
    let mut vad = Vad::default();
    vad.silence_ms = Some(510);
    s.turns = Some(Turns::Server(vad));
    let frames = encode_provider(&[Input::Session(s.clone())], true, None).expect("encode");
    assert_eq!(
        frames[0]["session"]["audio"]["input"]["turn_detection"]["vad_settings"]["endpointing_delay_ms"],
        600
    );

    // A commit under native_vad is Meta's to refuse from its own client,
    // and dropped from another's.
    let commit = Input::Commit {
        native: Native::default(),
    };
    let events = [Input::Session(s), commit];
    for (voiced, sent) in [(true, 2), (false, 1)] {
        let frames = encode_provider(&events, voiced, None).expect("encode");
        assert_eq!(frames.len(), sent, "voiced: {voiced}");
    }

    // Manual turns allow commit.
    let mut manual = Session::default();
    manual.model = Some("muse-realtime-voice-1.0".into());
    manual.turns = Some(Turns::Manual);
    let frames = encode_provider(
        &[
            Input::Session(manual),
            Input::Commit {
                native: Native::default(),
            },
            Input::Respond {
                native: Native::default(),
            },
            Input::Cancel {
                native: Native::default(),
            },
            Input::Respond {
                native: Native::default(),
            },
        ],
        false,
        None,
    )
    .expect("manual commit");
    assert_eq!(
        frames[0]["session"]["audio"]["input"]["turn_detection"]["vad_settings"]["type"],
        "manual_endpointing"
    );
    assert_eq!(
        frames[0]["session"]["audio"]["input"]["turn_detection"]["create_response"],
        true
    );
    // Meta answers the commit, so the response asked for after it is dropped,
    // and the next is not.
    let sent: Vec<_> = frames[1..].iter().map(|v| &v["type"]).collect();
    assert_eq!(
        sent,
        [
            "input_audio_buffer.commit",
            "response.cancel",
            "response.create"
        ]
    );
}

#[test]
fn a_meta_clients_turn_detection_is_sent_as_it_came() {
    for turn_detection in [
        json!(null),
        json!({"vad_settings": {"type": "manual_endpointing"}}),
        json!({"create_response": true, "vad_settings": {"type": "manual_endpointing"}}),
        json!({"vad_settings": {"type": "native_vad"}}),
        json!({"create_response": false,
            "vad_settings": {"type": "native_vad", "endpointing_delay_ms": 200}}),
    ] {
        let format = json!({"type": "audio/pcm", "rate": 24000});
        let mut handshake = json!({"model": "muse-realtime-voice-1.0",
            "session": {"audio": {"input": {"format": format}, "output": {"format": format}}}});
        if !turn_detection.is_null() {
            handshake["session"]["audio"]["input"]["turn_detection"] = turn_detection;
        }
        let events = decode_client(None, std::slice::from_ref(&handshake));
        let frames = encode_provider(&events, true, None).expect("encode");
        assert_eq!(frames, [handshake]);
    }
}

#[test]
fn a_refused_key_is_the_providers_error_and_a_refused_event_the_clients() {
    for (param, expected) in [
        (json!("authorization.access_token"), Cause::Provider),
        (json!("session.instructions"), Cause::Invalid),
        (json!(null), Cause::Invalid),
    ] {
        let error = json!({"event_id": "evt_1", "type": "error", "message": {"type": "error",
            "error": {"type": "invalid_request_error", "message": "no", "param": param}}});
        let mut reader = output::Provider::new(Applied::default(), true, Box::new(Instant::now));
        let mut out = Vec::new();
        reader
            .decode(Bytes::from(error.to_string()), &mut out)
            .expect("error");
        assert!(
            matches!(out.as_slice(), [Output::Error { cause, .. }] if *cause == expected),
            "{param}: {out:?}"
        );
    }
}

#[test]
fn unsupported_session_and_input_variants_are_refused() {
    let mut transcription = Session::default();
    transcription.model = Some("muse-realtime-voice-1.0".into());
    transcription.purpose = Some(Purpose::Transcription);
    assert!(encode_provider(&[Input::Session(transcription)], true, None).is_err());

    let mut text_only = Session::default();
    text_only.model = Some("muse-realtime-voice-1.0".into());
    text_only.output = Some(Modality::Text);
    assert!(encode_provider(&[Input::Session(text_only)], true, None).is_err());

    let mut with_tools = Session::default();
    with_tools.model = Some("muse-realtime-voice-1.0".into());
    with_tools.tools = Some(vec![Tool::new("get_weather", json!({"type": "object"}))]);
    assert!(encode_provider(&[Input::Session(with_tools)], true, None).is_err());

    let mut base = Session::default();
    base.model = Some("muse-realtime-voice-1.0".into());
    assert!(
        encode_provider(
            &[
                Input::Session(base.clone()),
                Input::ToolResult(ToolResult::new("call_1", "ok")),
            ],
            true,
            None,
        )
        .is_err()
    );
    assert!(
        encode_provider(
            &[
                Input::Session(base),
                Input::Message {
                    message: Message::new(Role::User, "hello"),
                    native: Native::default(),
                },
            ],
            true,
            None,
        )
        .is_err()
    );
}

#[test]
fn developer_instructions_and_delegation_native_round_trip() {
    let dev = json!({
        "event_id": "evt_dev_1",
        "type": "conversation.item.create",
        "message": {
            "type": "conversation.item.create",
            "item": {
                "type": "instruction",
                "role": "developer",
                "content": [{ "type": "input_text", "text": "Greet the user." }]
            }
        }
    });
    let dlg = json!({
        "event_id": "evt_dlg_1",
        "type": "conversation.item.create",
        "message": {
            "type": "conversation.item.create",
            "item": {
                "type": "commentary",
                "role": "delegation_output",
                "delegation_id": "dlg_1",
                "content": [{ "type": "input_text", "text": "54F" }]
            }
        }
    });
    let handshake = json!({ "model": "muse-realtime-voice-1.0", "session": {} });
    let events = decode_client(None, &[handshake, dev.clone(), dlg.clone()]);
    assert!(matches!(&events[1], Input::Message { message, .. } if message.role == Role::System));
    assert!(matches!(&events[2], Input::Native(_)));
    let frames = encode_provider(&events, true, None).expect("encode");
    assert_eq!(frames[1], dev);
    assert_eq!(frames[2], dlg);
}

#[test]
fn provider_meters_wall_clock_seconds_and_skips_audio_deltas() {
    let now_ms = Arc::new(AtomicU64::new(0));
    let clock_ms = now_ms.clone();
    let base = Instant::now();
    let mut reader = output::Provider::new(
        Applied::default(),
        true,
        Box::new(move || base + Duration::from_millis(clock_ms.load(Ordering::Relaxed))),
    );
    let mut out = Vec::new();
    let created = json!({
        "event_id": "evt_1",
        "type": "session.created",
        "message": {
            "type": "session.created",
            "session": {
                "model": "muse-realtime-voice-1.0",
                "audio": {
                    "input": { "format": { "type": "audio/pcm", "rate": 24000 } },
                    "output": { "format": { "type": "audio/pcm", "rate": 24000 }, "voice": "jade" }
                }
            }
        }
    });
    reader
        .decode(Bytes::from(created.to_string()), &mut out)
        .expect("created");
    assert!(matches!(out[0], Output::Opened(_)));
    assert_eq!(out.len(), 1);

    // Advance 2.5 s while receiving an audio delta -> no Output::Duration yet.
    now_ms.store(2_500, Ordering::Relaxed);
    out.clear();
    let audio = json!({
        "event_id": "evt_2",
        "type": "response.output_audio.delta",
        "message": {
            "type": "response.output_audio.delta",
            "delta": "AAAA"
        }
    });
    reader
        .decode(Bytes::from(audio.to_string()), &mut out)
        .expect("audio");
    assert!(matches!(out.as_slice(), [Output::Audio { .. }]));

    // Next non-audio frame flushes elapsed 2.5 s.
    now_ms.store(3_000, Ordering::Relaxed);
    out.clear();
    let done = json!({
        "event_id": "evt_3",
        "type": "response.done",
        "message": {
            "type": "response.done",
            "response": { "status": "completed" }
        }
    });
    reader
        .decode(Bytes::from(done.to_string()), &mut out)
        .expect("done");
    assert!(matches!(out[0], Output::Duration(d) if (d.audio - 3.0).abs() < 1e-6));
    assert!(matches!(out[1], Output::ResponseDone { .. }));

    // Closing after 1.5 s more flushes 1.5 s on end().
    now_ms.store(4_500, Ordering::Relaxed);
    out.clear();
    reader.end(Ok(()), &mut out).expect("end");
    assert!(matches!(out.as_slice(), [Output::Duration(d)] if (d.audio - 1.5).abs() < 1e-6));
}

#[test]
fn cross_format_translation_with_openai_realtime() {
    // OpenAI Realtime client -> MetaRealtime provider
    let oa_client = crate::openai::OpenAiRealtime;
    let oa_req = Request::builder()
        .uri("/v1/realtime?model=muse-realtime-voice-1.0")
        .header("upgrade", "websocket")
        .body(Body::default())
        .expect("req");
    let (io, _) = ClientIo::accept_live(oa_req, 0);
    assert!(Format::<ClientIo, Input, Output>::matches(&oa_client, &io));
    assert!(!Format::<ClientIo, Input, Output>::matches(
        &MetaRealtime,
        &io
    ));

    let meta_req = Request::builder()
        .uri("/v1/voice/realtime?model=muse-realtime-voice-1.0")
        .header("upgrade", "websocket")
        .body(Body::default())
        .expect("req");
    let (meta_io, _) = ClientIo::accept_live(meta_req, 0);
    assert!(Format::<ClientIo, Input, Output>::matches(
        &MetaRealtime,
        &meta_io
    ));
    assert!(!Format::<ClientIo, Input, Output>::matches(
        &OpenAiRealtime,
        &meta_io
    ));

    // MetaRealtime client writer translates provider events from OpenAI Realtime.
    let mut meta_out = output::Client::new();
    let mut s = Session::default();
    s.model = Some("gpt-realtime".into());
    let mut bytes = Vec::new();
    for ev in [
        Output::Opened(s),
        Output::ResponseStart {
            native: Native::default(),
        },
        Output::Transcript {
            text: "Hello ".into(),
            native: Native::default(),
        },
        Output::Transcript {
            text: "world.".into(),
            native: Native::default(),
        },
        Output::ResponseDone {
            status: respan_gateway_realtime::Status::Completed,
            native: Native::default(),
        },
    ] {
        meta_out.write(&ev, &mut bytes).expect("write");
    }
    let written: Vec<Value> = bytes
        .into_iter()
        .map(|b| serde_json::from_slice(&b).expect("JSON"))
        .collect();
    let types: Vec<_> = written
        .iter()
        .map(|v| v["type"].as_str().expect("type"))
        .collect();
    assert_eq!(
        types,
        [
            "session.created",
            "response.created",
            "response.output_audio_transcript.delta",
            "response.output_audio_transcript.delta",
            "response.output_audio_transcript.done",
            "response.done",
        ]
    );
    assert_eq!(written[4]["message"]["transcript"], "Hello world.");
    assert_eq!(written[5]["message"]["response"]["status"], "completed");
}

#[test]
fn later_session_update_emits_updated_event() {
    let (say, mut said) = say();
    let mut provider = input::Provider::new(None, true, Applied::default(), say);
    let mut s = Session::default();
    s.model = Some("muse-realtime-voice-1.0".into());
    let mut out = Vec::new();
    provider
        .write(&Input::Session(s.clone()), &mut out)
        .expect("start");
    provider
        .write(&Input::Session(s), &mut out)
        .expect("update");
    assert_eq!(out.len(), 1);
    let emitted = said.try_recv().expect("updated");
    assert!(matches!(emitted, Output::Updated(_)));
}

#[test]
fn invalid_json_frame_fails_with_client_or_provider_fault() {
    let mut client = input::Client::new(None);
    let mut in_ev = Vec::new();
    let err = client
        .read(Bytes::from_static(b"{bad"), &mut in_ev)
        .expect_err("bad client json");
    assert!(err.is(FaultKind::Client));

    let mut provider = output::Provider::new(Applied::default(), true, Box::new(Instant::now));
    let mut out_ev = Vec::new();
    let err = provider
        .decode(Bytes::from_static(b"{bad"), &mut out_ev)
        .expect_err("bad provider json");
    assert!(err.is(FaultKind::Provider));
}

#[test]
fn a_whole_transcript_after_its_answer_began_is_not_told_twice() {
    let event = |kind: &str, body: Value| {
        let mut message = body;
        message["type"] = kind.into();
        Bytes::from(json!({"event_id": "evt_1", "type": kind, "message": message}).to_string())
    };
    let kind = "conversation.item.input_audio_transcription";
    let delta = |id: &str| {
        event(
            &format!("{kind}.delta"),
            json!({"item_id": id, "delta": "Hi"}),
        )
    };
    let whole = |id: &str| {
        let body = json!({"item_id": id, "transcript": "Hi"});
        event(&format!("{kind}.completed"), body)
    };
    let answer = || event("response.created", json!({}));
    // The user's second turn begins before the first's whole transcript.
    let late = [delta("a"), answer(), delta("b"), whole("a"), whole("b")];
    let unheard = [answer(), whole("a")];
    for (voiced, frames, told) in [
        (false, &late[..], 1),
        (true, &late[..], 2),
        (false, &unheard[..], 1),
    ] {
        let mut reader = output::Provider::new(Applied::default(), voiced, Box::new(Instant::now));
        let mut out = Vec::new();
        for frame in frames {
            reader.decode(frame.clone(), &mut out).expect("decode");
        }
        let whole = |e: &&Output| matches!(e, Output::InputTranscript { complete: true, .. });
        assert_eq!(out.iter().filter(whole).count(), told, "voiced: {voiced}");
    }
}

#[test]
fn foreign_client_sees_provider_session_created_as_updated() {
    let mut provider = output::Provider::new(Applied::default(), false, Box::new(Instant::now));
    let mut out = Vec::new();
    let created = json!({
        "event_id": "evt_1",
        "type": "session.created",
        "message": {
            "type": "session.created",
            "session": { "model": "muse-realtime-voice-1.0" }
        }
    });
    provider
        .decode(Bytes::from(created.to_string()), &mut out)
        .expect("created");
    assert!(matches!(out.as_slice(), [Output::Updated(_)]));
}
