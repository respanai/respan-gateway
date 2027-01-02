# Realtime over WebSocket

`respan-gateway-realtime-ws` is the [realtime kind](../../kinds/realtime/README.md)
over a WebSocket session ([`respan-gateway-ws`](../../wires/ws/README.md)),
a format per spec:

- `OpenAiRealtime`, `openai-realtime`: at `/realtime` after
  `wss://api.openai.com/v1`, in the subprotocol `realtime` its browser
  clients offer.
- `GeminiLive`, `gemini-live`: at
  `/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`
  after `wss://generativelanguage.googleapis.com`. Its server sends JSON in
  binary frames, which its transport takes as text.
- `GeminiLiveInteractions`, `gemini-live-interactions`: at
  `/interactions/live` after `wss://generativelanguage.googleapis.com/v1beta`,
  the Live Interactions API spoken by `gemini-live-duplex-1` and
  `gemini-live-1`. Its server sends JSON in binary frames, which its
  transport takes as text.
- `OpenAiRealtimeBeta`, `openai-realtime-beta`: OpenAI Realtime's beta
  protocol, which providers that adopted it before GA still speak, sent to
  `/realtime` after the provider's base URL. It is no client's format: GA
  serves `/realtime`. Each frame is respelled at the wire (some server
  events' names, a session's fields at its top, its formats' names such as
  `pcm16`, a model's message parts' types), so it reads and writes as
  `OpenAiRealtime` does, and its natives are OpenAI Realtime's. A
  transcription session is refused. Its PCM names no rate: OpenAI heard it
  at 24 kHz (`OpenAiRealtimeBeta::DEFAULT`), and a provider that hears it at
  another says so (`OpenAiRealtimeBeta::hearing`), which the user's audio is
  converted to until a session names a format.
- `MistralRealtime`, `mistral-realtime`: Mistral's realtime transcription, at
  `/audio/transcriptions/realtime` after `wss://api.mistral.ai/v1`.
- `MetaRealtime`, `meta-realtime`: Meta's Muse Realtime Voice, at
  `/voice/realtime` after `wss://api.meta.ai/v1`. Its provider ignores HTTP
  `Authorization` and authenticates on the first JSON frame
  (`authorization.access_token`), which its transport injects before sending.
- `OpenAiLive`, `openai-live`: OpenAI's Live API, which its full-duplex
  Live models (`gpt-live-1`) speak, at `/live/sessions` after
  `wss://api.openai.com/v1`, with no query.
- `PhonicSts`, `phonic-sts`: Phonic's speech-to-speech, which its models
  (`phonic-1`) speak, at `/sts/ws` after `wss://api.phonic.ai/v1`, with no
  query.
- `DashScopeLive`, `dashscope-live`: DashScope's Live API, which
  Qwen-Audio-Live speaks, sent to `/live` after a workspace's base URL, the
  service (`qwen-audio-3.1-live`) at `?model=`. It is no client's format:
  its events are OpenAI Live's but for its session, so each frame is
  respelled at the wire and it reads and writes as `OpenAiLive` does, its
  natives OpenAI Live's. A session's start is its first `session.update`,
  which names the speech model that talks
  (`DashScopeLive::DEFAULT`'s is `qwen-audio-3.1-realtime-flash`, another's
  by `DashScopeLive::voiced_by`) in place of the service, or none for
  `qwen-audio-4-live`, which talks with its own, its voice at its
  top, and a `delegation`, the client's own unless the session says
  another. It hears PCM at 16 kHz, which the user's audio is converted to,
  and speaks it at 24 kHz; a session names neither format. The defaults it
  says at connect (`session.created`) are not read. A session whose inputs
  end is sent `session.close`, as its `session.closed` says its last usage,
  which is read if it comes within the transport's `close_wait`.

Each is served at a path ending in its own, but not in another's that ends
in it (Mistral's in OpenAI's `/realtime`), and sends to it;
`format.transport(base_url)` is a `WsTransport` to its provider, set as its
frames need. The key is the transport's (`with_headers`: OpenAI's and
Mistral's `Authorization: Bearer`, Gemini's `x-goog-api-key`) or the
client's. A format that speaks a subprotocol offers it to the provider
beside the client's own offers, and gives it back to a client that offered
it. They share their session's handshake, and differ in their spec and
their codec.

`OpenAiRealtime` decodes each frame into the kind's events: a session's
configuration, audio (its bytes, in the session's format), messages, tools'
calls and answers, a response's start, content, usage and end, errors.
What the kind has no place for stays OpenAI's: an event's other fields in
its `native`, as the frame has them, and events of no form in the kind,
such as its items and content parts, as `Output::Native`. A field is taken
as the kind's only where it writes back as it came, so a relay to OpenAI
keeps what every event says, not its exact bytes (audio is base64 anew,
padded).

`GeminiLive` does the same for the Live API's messages: a client's `setup`
(first and once, its model without `models/`; a message of more than one
field closes the session 1007), `clientContent` turns, `realtimeInput`
audio and text, `activityEnd`, `toolResponse`; the server's
`setupComplete`, model turns of audio and text, transcripts, `toolCall`,
`interrupted`, `voiceActivity` (its `type` and `audioOffset`),
`turnComplete` and `usageMetadata` (each turn's own counts). A
message that says several things is several events: what it says beyond
them stays on the first its client writes, so it is written back as it
came, unless its events are written as several messages, such as a turn
of two parts. Messages and tools' answers are held until what answers
them, so `clientContent` and `toolResponse` are written whole.
`activityStart`, `audioStreamEnd`, `goAway`, `toolCallCancellation` and
`sessionResumptionUpdate` stay native.

`OpenAiLive` does the same for OpenAI's Live API: the session's start and
updates (its model, instructions, voice and one audio format), audio both
ways, both transcripts and errors. Its usage, the session's seconds so far,
is `Duration` beyond the last (DashScope's standby seconds apart from its
active ones), beside the event, which stays native, as
delegation and the rest do. It is full duplex: no turns or responses.

`GeminiLiveInteractions` does the same for Google's Live Interactions API:
`interaction.create` (its model, `store: false`, instructions, function tools,
voice and input audio rate), `interaction.update`, audio both ways (16 kHz
PCM in, 24 kHz PCM out), `output.transcript.*`, `function_call` /
`function_result`, `output.interrupted`, token deltas (`usage_update` and
cumulative fields on `interaction.status_update` / `interaction.completed` /
`interaction.cancelled`), billed duration (`Output::Duration` from
`total_audio_seconds`, `total_audio_video_seconds`, and `total_standby_seconds`),
and errors.
Video frames (`input.video.append`), `step.*`, `interaction.requires_reconnection`,
and session lifecycle events stay native.

`PhonicSts` does the same for Phonic's speech-to-speech: its `config` (its
model, system prompt, voice and both audio formats), audio both ways, its
tools' calls (`tool_call`) and answers (`tool_call_output`), the
user's turns (`user_started_speaking`, `user_finished_speaking`) and
transcript (`input_text`, a word at a time, spaced as it is told), the
model's turns
(`assistant_started_speaking`, `assistant_finished_speaking`,
`interrupted_response`) and the transcript each audio chunk carries, and
errors. It bills a conversation by its minutes and says no usage, so the
seconds since its `conversation_created` are `Duration` at each frame but
its audio, and at its end. A tool's call ends the response it is made in,
and the audio after it begins another, so a response's start or end that
Phonic did not say is made up, and not written to its own client. A
`config`'s own tools and push to talk, `say`, `generate_reply` and the rest
stay native.

`OpenAiRealtime`, `GeminiLive`, `GeminiLiveInteractions`, `MetaRealtime`, `OpenAiLive` and `PhonicSts` write each other's events
too: see [Translation](#translation).

Plugins filter events with `cx.filter(|e: &mut Output| ..)` (client edge)
or `px.filter(..)` (provider edge), and drop one with a `Filter` that does
not push it. A handshake one refuses is answered with the fault's error
code, never its message.

## Translation

The target format's writer converts audio its spec cannot carry: G.711 is
decoded for Gemini, which takes PCM at any rate it is told; Gemini's
clients' audio is resampled to OpenAI's 24 kHz; Gemini's 24 kHz audio is
encoded as the G.711 an OpenAI client asked for. A response from Gemini
reaches an OpenAI client with the items, content parts and ids OpenAI
would send, its usage in `response.done`.

What one spec has and the other has not is emulated, dropped or refused:

- To Gemini: the session is created before its setup; a later session is
  acknowledged, what it changes dropped (Gemini fixes its setup);
  `response.cancel` ends the response at once and drops the rest of its
  turn; with manual turns the user's audio opens an activity and its
  commit ends it. The usage of a response that ended in calls or an
  interruption, which Gemini reports after, at its turn's end, is in the
  next `response.done`. `conversation.item.truncate` is dropped, as Gemini
  keeps only what it sent; so are ids, tracing, noise reduction,
  transcription settings, VAD tuning and OpenAI's own tool choice, output
  limit and `create_response`/`interrupt_response`, as are a commit and a
  `response.create` to nothing under server VAD (Gemini answers each turn
  itself). The user's text alone is answered at once; any other message,
  such as history, is a `clientContent` turn, a system message the user's,
  its parts but text dropped, and a message with no text dropped whole.
  Item edits and response overrides are refused.
  A transcription session (`type: "transcription"`, the kind's
  `Purpose::Transcription`), which the Live API answers all the same, has
  its answers dropped: the user's transcript streams, and is whole at an
  answer's end, the user's next turn, or a transcriber's end of its
  generation.
- To OpenAI: Gemini's client routes by `?model=` on its URL (OpenAI takes
  its model at connect), and its `activityStart` while the model speaks is
  `response.cancel` (one that reaches OpenAI as the response ends is refused
  there for want of a response, and that refusal is dropped, not a close);
  its tools' schemas name their types as JSON Schema
  does (`object` for `OBJECT`); a response that calls tools, or is
  interrupted, ends its turn with `turnComplete`, as the Live API's do;
  context compression, VAD sensitivities and
  `audioStreamEnd` are dropped; sampling, resumption, proactivity, Google
  Search, non-blocking functions and video are refused. An error closes a
  Gemini client, which knows a refusal only as a close: 1007 if its cause
  is `Invalid`, and none if `NothingToCancel`.
  From any client, an audio format OpenAI does not take (PCM at a rate
  but 24 kHz) is left out, and the audio converted to 24 kHz PCM.

- To OpenAI Live: the session is fixed at its start, in the client's
  audio format if it takes it, else 24 kHz PCM; a later session is
  acknowledged, what it changes dropped. Voice detection and transcription
  settings are dropped; anything else it has none of, such as tools, text
  output, commits, messages and responses, is refused.
- From OpenAI Live: the first session told of is its `session.started`;
  turns, responses, token usage and whole transcripts are not written;
  text and tools' calls are refused. OpenAI sends a session with a Live
  model (`gpt-live-` and a version) to its Live API, any other to Realtime.
- To Gemini Live Interactions: the session is created before its
  `interaction.create`. Of a later session only its tools are sent, as a
  duplex model takes no other change, and it is acknowledged with the session
  as it then is; a Live Interactions client's own update is sent whole. The
  user's audio is converted to 16 kHz PCM, unless it is 24 kHz PCM for a model
  that is not duplex. A voice is kept only from a Live Interactions client. A commit and a `response.create` are
  dropped, as it answers by its own voice detection. `response.cancel` ends
  the response at once and drops the rest of it, until the user's next turn,
  as the API's own cancel ends the whole interaction. A tool's answer that is
  no JSON object is the object `{"output": ..}`. A transcription, text output and,
  to a duplex model, turns the client ends and messages are refused. Its audio
  never pauses: silence between responses is not written to another format's
  client.
- From Gemini Live Interactions: the first session told of is its
  `interaction.created`; transcripts are told in `output.transcript.*`, an
  interrupted response as `output.interrupted`, and usage, responses' starts
  and whole transcripts of the user's are not written; text is refused. Gemini
  sends a session with a duplex model (`gemini-live-duplex-`) to this API, any
  other to the Live API unless its client speaks this one to `gemini-live-1`.
- To Meta: the session is created before its handshake, and Meta's
  `session.created` acknowledges it; a later session is acknowledged, what it
  changes dropped, as the handshake fixes the session. The user's audio is
  converted to 24 kHz PCM, the one format Meta takes. A voice is kept only from
  a Meta client, as another format's names another vendor's. A VAD's silence is
  the nearest of the delays Meta takes (200 to 1000 ms, by 200). With turns the
  client ends, Meta answers each commit, and the response asked for right
  after it is dropped, as Meta ignores one that comes so soon. A system
  message is a developer instruction. A commit under its voice detection, other
  VAD tuning and a response's own settings are dropped. A transcription, text
  output, tools and their answers, and any other message are refused.
- From Meta: its wall-clock seconds since `session.created` are told at each
  event but audio, and at its end; its delegations, and the whole transcript
  of a user's turn it has begun to answer, are not told to another format's
  client. An error of its key is the provider's, not the client's.
  To a Meta client, the first session told of is its `session.created`, and
  usage is not written; text and tools' calls are refused.
- To Phonic: the session is fixed at its `config`, each audio format the
  client's if it takes it, else 44.1 kHz PCM; a later session is
  acknowledged, what it changes dropped. Audio is sent in chunks of at most 40 ms, the
  longest it takes. A voice is kept only from a Phonic client, as another
  format's names another vendor's. Each tool is one its client runs,
  defined for the conversation, its arguments always matching its schema;
  a tool's answer is written as it comes, and the response asked for after
  it dropped, as Phonic answers it itself. Turns the client ends are its
  push to talk: the user's first audio of a turn unmutes it, and its commit
  mutes it, with a second of silence, which Phonic waits for before it
  answers. It hears audio only as fast as it plays, so audio sent faster is
  cut at its commit. Voice detection and transcription settings and
  another format's tool choice are dropped; anything else it has none of,
  such as text output, a commit under its voice detection, messages,
  cancels and a response to nothing it answers, is refused.
- From Phonic: the first session told of is its
  `ready_to_start_conversation`; the model's transcript goes with its next
  audio chunk, or with an empty one at its turn's end, the user's a word at a time, another format's parts of a
  word joined, not whole, and usage is not written;
  text, and a tool's call whose arguments are not JSON, are refused.

`MistralRealtime` transcribes and says nothing else, so it is the provider of
an OpenAI Realtime transcription session (`type: "transcription"`), and a
conversation (`type: "realtime"`) is refused. It has no voice detection: its
transcript streams as the audio comes, and is whole at a commit. It decodes
`session.created` and `session.updated` (a transcription, its model and the
audio format, PCM 16-bit or G.711),
`transcription.text.delta` as an input transcript's delta,
`transcription.done` as its whole text with the session's usage (prompt tokens
as audio input tokens, completion tokens as output), and `error`. Its
`transcription.language` and `transcription.segment` stay native, so an
OpenAI client is not told of them. It writes a session's audio format
(`session.update`), the user's audio in appends of at most 256 KiB
(`input_audio.append`, converted to the session's format, 16 kHz until a
session says another), a commit as `input_audio.flush`, and, when the
client's events end, `input_audio.end`, which makes it send the whole
transcript. Turn settings (server VAD or manual), ids and transcription
settings are dropped, as the text is the same; a message, a tool's answer, a
response to make or cancel, instructions, a voice, tools, an output modality
and a change of model are refused. Its model is taken at connect, as
OpenAI's is. Its own `target_streaming_delay_ms` is a native field of a
session (`session.target_streaming_delay_ms`) that a plugin sets, and
another format's provider may drop.

Its client's session is a transcription from its connect, of the model at
its `?model=`, its turns the client's: an append is the user's audio (16 kHz
PCM until its session says another format), and a flush or the end of its
audio a commit, which makes the transcript whole. It is told the session
(`session.created` and `session.updated`: the model and audio format), the
transcript's deltas and its end, with the usage reported since the last in
`usage`, and errors with their code; what tells of an answer, which a
transcription has none of, is not written. So a Mistral client transcribes
with OpenAI's or Gemini's models, and a relay to Mistral says what it said.

A refused input is `bad_request` coded `unsupported`, closing the client
1008; a refused output the gateway's, coded `untranslatable`. Another format's natives, fields and events alike, are
dropped by a writer, with a warning at the provider's: what has meaning
beyond its format belongs in the kind. OpenAI's and Gemini's
open their own to code that names them (`fields`, `with_fields`), OpenAI
Live's for reading (`fields`), Mistral's to say what its transcript heard
(`heard_seconds`), and `Calls` leaves some tools' calls out of OpenAI's and
Gemini's. An error says its
cause as any format reads it (`Cause`: `Invalid`, `NothingToCancel`,
`Provider`), set by the format that read it from its own codes.

A session's first input arrives only once it is routed, so routing reads
its model from the handshake: `requested_model(&Original)` is `?model=`,
OpenAI's and, by the gateway's convention, a Gemini or OpenAI Live
client's. The model routing chose goes in the call as `SessionModel`, which
OpenAI's and Mistral's providers dial (else the client's `?model=`; with
neither the session is refused), and into the opening `Session` by
`realtime::set_model`, which Gemini's setup and OpenAI Live's start name. Each provider writes its
own query, never the client's.

A transcription is one from its connect, as OpenAI's is: its client asks
for it at `?intent=transcription`, beside the `?model=` that routes it, and
OpenAI's provider dials `?intent=transcription` with no model, naming the
model routing chose as the one that transcribes, in every session. Its
first session is then a transcription, unless it says otherwise; a session
that says nothing of it is a conversation.

Used by: the [binary](../../../apps/gateway/src/main.rs), and the
[realtime examples](../../../examples/recipes/realtime.rs).
