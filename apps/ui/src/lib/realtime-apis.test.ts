import { describe, expect, it } from "vitest";
import { initialRealtime, realtimeReducer, type RealtimeState } from "./realtime";
import type { ServedFormat } from "./api";
import { servedApis } from "./playground-apis";
import {
  geminiLive,
  geminiLiveInteractions,
  metaRealtime,
  mistralRealtime,
  openaiLive,
  phonicSts,
  realtimeApis,
} from "./realtime-apis";

/** The state a session reaches from Gemini Live's `messages`, as the page reads them. */
function geminiSession(...messages: unknown[]): RealtimeState {
  const read = geminiLive.reader();
  const live: RealtimeState = { ...initialRealtime, phase: "live" };
  return messages
    .flatMap((m) => read(m))
    .reduce<RealtimeState>((state, event) => realtimeReducer(state, { type: "event", event }), live);
}

const lines = (state: RealtimeState) =>
  state.lines.map(({ role, text, done, interrupted }) => ({ role, text, done, interrupted }));

describe("Gemini Live", () => {
  it("opens with a setup that asks for audio and both transcripts", () => {
    const gemini = geminiLive;
    expect(gemini.opening("gemini-live-2.5-flash", "conversation")).toEqual([
      {
        setup: {
          model: "models/gemini-live-2.5-flash",
          generationConfig: { responseModalities: ["AUDIO"] },
          inputAudioTranscription: {},
          outputAudioTranscription: {},
        },
      },
    ]);
    expect(gemini.audio("AAAA")).toEqual({
      realtimeInput: { audio: { mimeType: "audio/pcm;rate=24000", data: "AAAA" } },
    });
    expect(gemini.cancel).toBeUndefined();
  });

  it("reads a turn into the user's line, then the model's, in order", () => {
    const state = geminiSession(
      { setupComplete: {} },
      { serverContent: { inputTranscription: { text: "What time" } } },
      { serverContent: { modelTurn: { parts: [{ inlineData: { mimeType: "audio/pcm;rate=24000", data: "AAAA" } }] } } },
      { serverContent: { inputTranscription: { text: " is it?" } } },
      { serverContent: { outputTranscription: { text: "It is noon." } } },
      { serverContent: { turnComplete: true } },
    );
    expect(lines(state)).toEqual([
      { role: "user", text: "What time is it?", done: false, interrupted: false },
      { role: "assistant", text: "It is noon.", done: true, interrupted: false },
    ]);
    expect(state.speaker).toBeNull();
  });

  it("plays the model's audio as OpenAI's deltas, under its turn's id", () => {
    const read = geminiLive.reader();
    const audio = { inlineData: { mimeType: "audio/pcm;rate=24000", data: "AAAA" } };
    const events = read({ serverContent: { modelTurn: { parts: [audio] } } });
    expect(events.find((e) => e.type === "response.output_audio.delta")).toEqual({
      type: "response.output_audio.delta",
      item_id: "model-0",
      content_index: 0,
      delta: "AAAA",
    });
  });

  it("marks the model's line interrupted when the user speaks over it, and starts a new turn", () => {
    const state = geminiSession(
      { serverContent: { inputTranscription: { text: "Tell me a story" } } },
      { serverContent: { outputTranscription: { text: "Once upon" } } },
      { serverContent: { interrupted: true } },
      // As Gemini sends it: the interrupted turn's end, after it.
      { serverContent: { turnComplete: true } },
      { serverContent: { inputTranscription: { text: "Stop" } } },
    );
    expect(lines(state)).toEqual([
      { role: "user", text: "Tell me a story", done: false, interrupted: false },
      { role: "assistant", text: "Once upon", done: true, interrupted: true },
      { role: "user", text: "Stop", done: false, interrupted: false },
    ]);
    expect(state.speaker).toBe("user");
  });

  it("gives a reply's late transcript to that reply, not a new turn", () => {
    const state = geminiSession(
      { serverContent: { inputTranscription: { text: "Hi" } } },
      { serverContent: { outputTranscription: { text: "Hello" } } },
      { serverContent: { turnComplete: true } },
      { serverContent: { outputTranscription: { text: " there" } } },
    );
    expect(lines(state)).toEqual([
      { role: "user", text: "Hi", done: false, interrupted: false },
      { role: "assistant", text: "Hello there", done: true, interrupted: false },
    ]);
  });

  it("ignores what is no server content, and a model's thoughts", () => {
    const read = geminiLive.reader();
    expect(read({ setupComplete: {} })).toEqual([]);
    expect(read({ usageMetadata: { totalTokenCount: 3 } })).toEqual([]);
    const thought = read({ serverContent: { modelTurn: { parts: [{ text: "planning", thought: true }] } } });
    expect(thought.some((e) => e.type === "response.output_text.delta")).toBe(false);
  });
});

describe("Gemini Live Interactions", () => {
  it("opens with interaction.create and streams input.audio.append", () => {
    const url = new URL(
      geminiLiveInteractions.url("gemini-live-duplex-1", "sk-1", { protocol: "https:", host: "gw.test" }, "conversation"),
    );
    expect([url.pathname, url.searchParams.get("model"), url.searchParams.get("key")]).toEqual([
      "/v1/interactions/live",
      "gemini-live-duplex-1",
      "sk-1",
    ]);
    expect(geminiLiveInteractions.opening("gemini-live-duplex-1", "conversation")).toEqual([
      {
        event_type: "interaction.create",
        model: "gemini-live-duplex-1",
        store: false,
        generation_config: { audio_config: { input_stream: "audio/pcm;rate=24000" } },
      },
    ]);
    expect(geminiLiveInteractions.audio("AAAA")).toEqual({
      event_type: "input.audio.append",
      data: "AAAA",
    });
  });

  it("reads transcripts and non-silent audio into lines", () => {
    const read = geminiLiveInteractions.reader();
    const state = [
      { event_type: "output.audio.append", data: "AAAA" },
      { event_type: "output.transcript.start", transcript_id: "t0", source: "user" },
      { event_type: "output.transcript.delta", transcript_id: "t0", transcription_type: "final", text: "Hello" },
      { event_type: "output.transcript.start", transcript_id: "t1", source: "model" },
      { event_type: "output.transcript.delta", transcript_id: "t1", transcription_type: "interim", text: "Hi" },
      { event_type: "output.transcript.delta", transcript_id: "t1", transcription_type: "final", text: "Hi there!" },
      { event_type: "interaction.status_update", status: "idle" },
    ]
      .flatMap((m) => read(m))
      .reduce<RealtimeState>((s, event) => realtimeReducer(s, { type: "event", event }), {
        ...initialRealtime,
        phase: "live",
      });
    expect(lines(state)).toEqual([
      { role: "user", text: "Hello", done: false, interrupted: false },
      { role: "assistant", text: "Hi there!", done: true, interrupted: false },
    ]);
  });
});

describe("OpenAI Live", () => {
  it("starts its session at its path, its model and key in its query", () => {
    const url = new URL(openaiLive.url("gpt-live-1", "sk-1", { protocol: "https:", host: "gw.test" }, "conversation"));
    expect([url.pathname, url.searchParams.get("model"), url.searchParams.get("key")]).toEqual([
      "/v1/live/sessions",
      "gpt-live-1",
      "sk-1",
    ]);
    expect(openaiLive.opening("gpt-live-1", "conversation")[0]).toMatchObject({ type: "session.start" });
  });

  it("numbers its lines by who speaks, and plays no silence", () => {
    const read = openaiLive.reader();
    const state = [
      { type: "session.output_audio.delta", delta: "AAAA" },
      { type: "session.input_transcript.delta", delta: "What time is it?" },
      { type: "session.output_audio.delta", delta: "AQID" },
      { type: "session.output_transcript.delta", delta: "It is noon." },
      { type: "session.input_transcript.delta", delta: "Thanks." },
    ]
      .flatMap((m) => read(m))
      .reduce<RealtimeState>((s, event) => realtimeReducer(s, { type: "event", event }), {
        ...initialRealtime,
        phase: "live",
      });
    expect(lines(state).map(({ role, text, done }) => ({ role, text, done }))).toEqual([
      { role: "user", text: "What time is it?", done: false },
      { role: "assistant", text: "It is noon.", done: true },
      { role: "user", text: "Thanks.", done: false },
    ]);
  });
});

describe("Phonic", () => {
  it("configures its session at its path, its model and key in its query", () => {
    const url = new URL(phonicSts.url("phonic-1", "sk-1", { protocol: "https:", host: "gw.test" }, "conversation"));
    expect([url.pathname, url.searchParams.get("model"), url.searchParams.get("key")]).toEqual([
      "/v1/sts/ws",
      "phonic-1",
      "sk-1",
    ]);
    expect(phonicSts.opening("phonic-1", "conversation")[0]).toMatchObject({
      type: "config",
      input_format: "pcm_24000",
      output_format: "pcm_24000",
    });
  });

  it("numbers its lines by turn, spaces the user's words, and plays no silence", () => {
    const read = phonicSts.reader();
    expect(read({ type: "audio_chunk", audio: "AAAA", text: "" })).toEqual([]);
    const state = [
      { type: "user_started_speaking" },
      { type: "input_text", text: "What" },
      { type: "input_text", text: "time?" },
      { type: "assistant_started_speaking" },
      { type: "audio_chunk", audio: "AQID", text: "It is noon." },
      { type: "assistant_finished_speaking" },
      { type: "user_started_speaking" },
      { type: "input_text", text: "Thanks." },
    ]
      .flatMap((m) => read(m))
      .reduce<RealtimeState>((s, event) => realtimeReducer(s, { type: "event", event }), {
        ...initialRealtime,
        phase: "live",
      });
    expect(lines(state).map(({ role, text, done }) => ({ role, text, done }))).toEqual([
      { role: "user", text: "What time?", done: false },
      { role: "assistant", text: "It is noon.", done: true },
      { role: "user", text: "Thanks.", done: false },
    ]);
  });
});

describe("servedApis for realtime", () => {
  it("offers the APIs the gateway serves, else OpenAI Realtime", () => {
    const ids = (serve: Pick<ServedFormat, "format" | "kind">[] | undefined) =>
      servedApis("realtime", realtimeApis, serve).map((a) => a.id);
    expect(ids([{ format: "gemini-live", kind: "realtime" }, { format: "openai-realtime", kind: "realtime" }])).toEqual(
      ["openai-realtime", "gemini-live"],
    );
    expect(ids([{ format: "gemini-live", kind: "realtime" }])).toEqual(["gemini-live"]);
    expect(ids(undefined)).toEqual(["openai-realtime"]);
  });
});

describe("Mistral Realtime", () => {
  it("transcribes alone, at its path, its model and key in its query", () => {
    expect(mistralRealtime.modes).toEqual(["transcription"]);
    const url = new URL(mistralRealtime.url("voxtral", "sk-1", { protocol: "https:", host: "gw.test" }, "transcription"));
    expect(url.pathname).toBe("/v1/audio/transcriptions/realtime");
    expect(url.searchParams.get("model")).toBe("voxtral");
    expect(url.searchParams.get("key")).toBe("sk-1");
    expect(mistralRealtime.opening("voxtral", "transcription")).toEqual([
      { type: "session.update", session: { audio_format: { encoding: "pcm_s16le", sample_rate: 24000 } } },
    ]);
    expect(mistralRealtime.cancel).toBeUndefined();
  });

  it("reads each whole transcript as a line of its own", () => {
    const read = mistralRealtime.reader();
    const live: RealtimeState = { ...initialRealtime, phase: "live" };
    const state = [
      { type: "session.created", session: {} },
      { type: "transcription.text.delta", text: "Hel" },
      { type: "transcription.text.delta", text: "lo" },
      { type: "transcription.done", text: "Hello" },
      { type: "transcription.text.delta", text: "Again" },
    ]
      .flatMap((m) => read(m))
      .reduce<RealtimeState>((st, event) => realtimeReducer(st, { type: "event", event }), live);
    expect(lines(state)).toEqual([
      { role: "user", text: "Hello", done: true, interrupted: false },
      { role: "user", text: "Again", done: false, interrupted: false },
    ]);
    expect(read({ type: "error", error: { message: "bad audio", code: 422 } })).toEqual([
      { type: "error", error: { message: "bad audio" } },
    ]);
  });
});

describe("Meta Realtime", () => {
  it("opens at its path with its model and key in the query and wraps frames", () => {
    const url = new URL(
      metaRealtime.url("muse-realtime-voice-1.0", "sk-1", { protocol: "https:", host: "gw.test" }, "conversation"),
    );
    expect([url.pathname, url.searchParams.get("model"), url.searchParams.get("key")]).toEqual([
      "/v1/voice/realtime",
      "muse-realtime-voice-1.0",
      "sk-1",
    ]);
    expect(metaRealtime.opening("muse-realtime-voice-1.0", "conversation")).toEqual([
      {
        model: "muse-realtime-voice-1.0",
        session: {
          audio: {
            input: { format: { type: "audio/pcm", rate: 24000 } },
            output: { format: { type: "audio/pcm", rate: 24000 } },
          },
        },
      },
    ]);
    expect(metaRealtime.audio("AAAA")).toEqual({
      type: "input_audio_buffer.append",
      message: { type: "input_audio_buffer.append", audio: "AAAA" },
    });
    expect(metaRealtime.cancel).toEqual({
      type: "response.cancel",
      message: { type: "response.cancel" },
    });
  });

  it("forwards response creation so buffered playback can cancel active generation", () => {
    const read = metaRealtime.reader();
    expect(read({ type: "response.created", message: { type: "response.created" } })).toEqual([
      { type: "response.created" },
    ]);
  });

  it("unwraps enveloped events into the conversation reducer", () => {
    const read = metaRealtime.reader();
    const live: RealtimeState = { ...initialRealtime, phase: "live" };
    const state = [
      { type: "session.created", message: { type: "session.created", session: { id: "s1" } } },
      { type: "input_audio_buffer.speech_started", message: { type: "input_audio_buffer.speech_started", item_id: "u1" } },
      {
        type: "conversation.item.input_audio_transcription.delta",
        message: { type: "conversation.item.input_audio_transcription.delta", item_id: "u1", delta: "Hi" },
      },
      { type: "input_audio_buffer.speech_stopped", message: { type: "input_audio_buffer.speech_stopped", item_id: "u1" } },
      {
        type: "response.output_item.added",
        message: { type: "response.output_item.added", item: { id: "m1", role: "assistant" } },
      },
      {
        type: "response.output_audio_transcript.delta",
        message: { type: "response.output_audio_transcript.delta", item_id: "m1", delta: "Hello!" },
      },
      { type: "response.done", message: { type: "response.done", response: { status: "completed" } } },
    ]
      .flatMap((m) => read(m))
      .reduce<RealtimeState>((st, event) => realtimeReducer(st, { type: "event", event }), live);
    expect(lines(state)).toEqual([
      { role: "user", text: "Hi", done: false, interrupted: false },
      { role: "assistant", text: "Hello!", done: true, interrupted: false },
    ]);
  });
});
