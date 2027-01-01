use respan_gateway_core::{Fault, Native};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_realtime::{
    AudioFormat, Input, Output, Purpose, Session, SessionDuration, Turns,
};
use serde_json::{Value, json};

use super::{Shared, input, output};
use crate::session as spec;

fn frames<T>(
    events: &[T],
    mut write: impl FnMut(&T, &mut Vec<Bytes>) -> Result<(), Fault>,
) -> Result<Vec<Value>, Fault> {
    let mut out = Vec::new();
    for event in events {
        write(event, &mut out)?;
    }
    Ok(out
        .iter()
        .map(|f| serde_json::from_slice(f).expect("JSON"))
        .collect())
}

fn read<T>(
    frames: &[Value],
    mut read: impl FnMut(Bytes, &mut Vec<T>) -> Result<(), Fault>,
) -> Vec<T> {
    let mut out = Vec::new();
    for frame in frames {
        read(Bytes::from(frame.to_string()), &mut out).expect("read");
    }
    out
}

fn sent(model: Option<&str>, events: &[Input]) -> Result<Vec<Value>, Fault> {
    let shared = Shared::default();
    let mut provider = input::Provider::new(model.map(str::to_owned), shared, spec::say().0);
    frames(events, |e, out| provider.write(e, out))
}

fn heard(events: &[Output]) -> Result<Vec<Value>, Fault> {
    let mut client = output::Client::new();
    frames(events, |e, out| client.write(e, out))
}

#[test]
fn every_event_is_written_back_as_it_came() {
    let client = [
        json!({
            "event_type": "interaction.create",
            "model": "gemini-live-duplex-1",
            "store": false,
            "system_instruction": "Be brief.",
            "tools": [
                {"type": "function", "name": "ping", "description": "Ping", "parameters": {"type": "object"}},
                {"type": "google_search"}
            ],
            "generation_config": {
                "thinking_level": "medium",
                "speech_config": [{"voice": "Fola", "language": "en-US"}],
                "audio_config": {"input_stream": "audio/pcm;rate=16000"}
            }
        }),
        json!({"event_type": "input.audio.append", "data": "AAEC"}),
        json!({"event_type": "input.video.append", "mime_type": "image/jpeg", "data": "/9j/"}),
        json!({"event_type": "function_result", "call_id": "c1", "name": "ping", "is_error": false, "result": {"ok": true}}),
        json!({"event_type": "interaction.update", "tools": [{"type": "function", "name": "pong"}]}),
        json!({"event_type": "interaction.complete"}),
    ];
    let mut reader = input::Client::new();
    let events = read(&client, |raw, out| reader.read(raw, out));
    let Input::Session(s) = &events[0] else {
        panic!("{events:?}");
    };
    assert_eq!(s.model.as_deref(), Some("gemini-live-duplex-1"));
    assert_eq!(s.voice.as_deref(), Some("Fola"));
    assert_eq!(s.input_audio, Some(AudioFormat::pcm16(16_000)));
    assert_eq!(s.tools.as_ref().map(Vec::len), Some(1));
    assert_eq!(sent(None, &events).expect("written"), client);

    let server = [
        json!({"event_type": "interaction.created", "interaction_id": "v1_abc"}),
        json!({"event_type": "output.audio.start", "stream_id": "out_0", "mime_type": "audio/pcm;rate=24000"}),
        json!({"event_type": "interaction.status_update", "interaction_id": "v1_abc", "status": "in_progress"}),
        json!({"event_type": "output.audio.append", "stream_id": "out_0", "data": "AAEC"}),
        json!({"event_type": "output.transcript.start", "transcript_id": "tr_0", "stream_id": "out_0", "source": "model"}),
        json!({"event_type": "output.transcript.delta", "transcript_id": "tr_0", "transcription_type": "final", "text": "Hi!"}),
        json!({"event_type": "output.transcript.stop", "transcript_id": "tr_0"}),
        json!({"event_type": "function_call", "call_id": "c1", "name": "ping", "arguments": {"x": 1}}),
        json!({"event_type": "interaction.status_update", "interaction_id": "v1_abc", "status": "idle"}),
        json!({"event_type": "output.audio.stop", "stream_id": "out_0"}),
        json!({"event_type": "interaction.completed", "usage": {"total_audio_seconds": 4, "total_audio_video_seconds": 1}}),
        json!({"event_type": "error", "error": {"code": "invalid_request", "message": "Bad"}}),
    ];
    let mut reader = output::Provider::new(Shared::default());
    let events = read(&server, |raw, out| reader.read(raw, out));
    let durations: Vec<SessionDuration> = events
        .iter()
        .filter_map(|e| match e {
            Output::Duration(d) => Some(*d),
            _ => None,
        })
        .collect();
    assert_eq!(durations, [SessionDuration::new(4.0, 1.0, 0.0)]);
    assert_eq!(heard(&events).expect("written"), server);
}

#[test]
fn cumulative_and_incremental_usage_do_not_double_count() {
    let shared = Shared::default();
    let mut reader = output::Provider::new(shared);
    let frames = [
        json!({
            "event_type": "usage_update",
            "total_tokens": 214,
            "total_input_tokens": 121,
            "total_output_tokens": 61,
            "output_tokens_by_modality": [{"modality": "audio", "tokens": 61}],
            "total_thought_tokens": 32
        }),
        json!({
            "event_type": "interaction.status_update",
            "interaction_id": "v1_x",
            "status": "idle",
            "usage": {
                "total_audio_seconds": 10,
                "total_audio_video_seconds": 2,
                "total_standby_seconds": 5,
                "total_input_tokens": 200,
                "total_cached_tokens": 50,
                "total_output_tokens": 61,
                "total_thought_tokens": 50
            }
        }),
        json!({
            "event_type": "interaction.completed",
            "usage": {
                "total_audio_seconds": 13,
                "total_audio_video_seconds": 2,
                "total_standby_seconds": 9,
                "total_input_tokens": 200,
                "total_cached_tokens": 50,
                "total_output_tokens": 61,
                "total_thought_tokens": 50
            }
        }),
    ];
    let events = read(&frames, |raw, out| reader.read(raw, out));
    let durations: Vec<SessionDuration> = events
        .iter()
        .filter_map(|e| match e {
            Output::Duration(d) => Some(*d),
            _ => None,
        })
        .collect();
    assert_eq!(
        durations,
        [
            SessionDuration::new(10.0, 2.0, 5.0),
            SessionDuration::new(3.0, 0.0, 4.0),
        ]
    );

    let usages: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Output::Usage(u) => Some(*u),
            _ => None,
        })
        .collect();
    assert_eq!(usages.len(), 2);
    assert_eq!(usages[0].tokens.input_tokens, 121);
    assert_eq!(usages[0].tokens.output_tokens, 93);
    assert_eq!(usages[0].tokens.reasoning_tokens, 32);
    assert_eq!(usages[0].output_audio_tokens, 61);
    assert_eq!(usages[1].tokens.input_tokens, 79);
    assert_eq!(usages[1].tokens.cached_input_tokens, 50);
    assert_eq!(usages[1].tokens.output_tokens, 18);
    assert_eq!(usages[1].tokens.reasoning_tokens, 18);
}

#[test]
fn foreign_session_drops_voice_and_resamples_audio_to_16k() {
    let mut s = Session::default();
    s.model = Some("alias".into());
    s.instructions = Some("Be brief.".into());
    s.voice = Some("marin".into());
    s.input_audio = Some(AudioFormat::pcm16(24_000));
    let audio = Input::Audio {
        audio: respan_gateway_realtime::Audio {
            data: Bytes::from(vec![0; 4800]),
            format: AudioFormat::pcm16(24_000),
        },
        native: Native::default(),
    };
    let frames = sent(Some("gemini-live-duplex-1"), &[Input::Session(s), audio]).expect("sent");
    assert_eq!(
        frames[0],
        json!({
            "event_type": "interaction.create",
            "model": "gemini-live-duplex-1",
            "store": false,
            "system_instruction": "Be brief.",
            "generation_config": {
                "audio_config": {
                    "input_stream": "audio/pcm;rate=16000"
                }
            }
        })
    );
    assert_eq!(frames[1]["event_type"], "input.audio.append");
}

#[test]
fn duplex_refuses_manual_turns_and_transcriptions() {
    let mut s = Session::default();
    s.model = Some("gemini-live-duplex-1".into());
    s.turns = Some(Turns::Manual);
    assert!(sent(None, &[Input::Session(s)]).is_err());

    let mut t = Session::default();
    t.model = Some("gemini-live-duplex-1".into());
    t.purpose = Some(Purpose::Transcription);
    assert!(sent(None, &[Input::Session(t)]).is_err());
}
