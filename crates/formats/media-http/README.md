# Media formats over HTTP

`respan-gateway-media-http` is the [media kinds](../../kinds/media/README.md)
over HTTP.

`JOB_IDS` is what each video format starts its jobs' ids with, by the
format's name, and `job_ids(format)` one format's: a host routes a job's
follow-up by it (`video::VideoJobs`), and a Veo client's poll or download
is the gateway's only for an id spelled so. A new video format is a row
there.

`openai::{OpenAiImages, OpenAiTranscriptions, OpenAiSpeech, OpenAiVideos,
OpenAiEmbeddings}`, named `openai-images`, `openai-transcriptions`,
`openai-speech`, `openai-videos` and `openai-embeddings`: OpenAI's endpoints, as OpenAI and compatible vendors serve
them. A client's request is a `POST` to a path ending in the endpoint
(`/v1/images/generations` and `/openai/v1/images/generations` alike), or a
video job's by its method and path; a provider's base URL includes the
version, as OpenAI's SDKs take it: `https://api.openai.com/v1`,
`https://api.groq.com/openai/v1`,
`https://generativelanguage.googleapis.com/v1beta/openai`.

| Format | Endpoints | Request | Response |
| --- | --- | --- | --- |
| `openai-images` | `/images/generations`, `/images/edits` | JSON; an edit a form (`image` or `image[]`, `mask`), or JSON naming its images by `image_url` | JSON; with `stream`, `image_generation.*` or `image_edit.*` events |
| `openai-transcriptions` | `/audio/transcriptions`, `/audio/translations` | A form (`file`) | JSON (`json`, `verbose_json`, `diarized_json`) or text (`text`, `srt`, `vtt`); with `stream`, `transcript.text.*` events |
| `openai-speech` | `/audio/speech` | JSON | The audio's bytes; with `stream_format: "sse"`, `speech.audio.*` events |
| `openai-embeddings` | `/embeddings` | JSON; `input` a text, texts, token ids or lists of them, or a list of `{"content": [..]}`, each a list of parts (`text`, `image_url`, `input_audio`, `input_video`, `input_file`), read as typed parts and written back as they were read; any other list of objects is relayed as written | JSON; vectors as `encoding_format` asks, `float` or `base64`, whatever the provider answers; input tokens by modality as `usage.prompt_tokens_details.{text,image,audio,video,file}_tokens` |
| `openai-videos` | `POST /videos`, `GET /videos`, `GET` or `DELETE /videos/{id}`, `GET /videos/{id}/content`, `POST /videos/{id}/remix` | JSON, or a form with an `input_reference` file | A job, a list or a deletion in JSON; content as its bytes |

- A provider is asked to stream as the call's `StreamResponse` says, else
  as the client's request did, if to the same endpoint, else not. `stream`
  and `stream_format` are framing, not part of an `Input`.
- An edit goes to `/images/edits` as a form of its images' bytes, or in JSON
  if one, or the mask, is a URL. An image a client names by file id cannot be
  relayed and is refused. The mask is the image kind's `mask`
  (`mask: {"image_url"}`, a data URL of a form's file, or a form's file).
- An answer's image is of its `output_format`, else of the type its bytes
  say, else PNG.
- An image request's `aspect_ratio`, `resolution`, `seed`,
  `negative_prompt` and `output_format` (extra keys compatible vendors take
  under the kind's names) are the kind's, and written back under the same
  names; its `quality` and `user`, and an answer's `created`,
  `revised_prompt` and streamed partial images, are `openai-images`' native
  fields: another format drops them.
- A video request's `aspect_ratio`, `resolution`, `generate_audio`,
  `negative_prompt` and `seed`, a speech request's `sample_rate` and an
  embeddings request's `input_type` (`query`, `document`, `classification`
  or `clustering`) are read the same way, and written back under the same
  names.
- A file's type is its part's, unless that says none or
  `application/octet-stream`, which OpenAI refuses for images; then its
  name's, then its first bytes'.
- Text a provider rendered (`srt`, say) is kept as it came and given back as
  `text/plain`; a client that asked for text a provider gave as JSON gets
  the transcript's text, or SubRip or WebVTT of its segments. Generated
  WebVTT cues escape `&`, `<` and `>` so players display the transcript literally.
- Audio is relayed chunk by chunk as it comes, the provider read no faster
  than the client takes it. Speech asked with no `response_format` is asked
  for as `mp3`; its raw audio is labelled as its first bytes show (WAV, MP3,
  FLAC, AAC), else as its `response_format` names, and PCM always as asked;
  a video's content likewise, as its variant's: `video/mp4`, `image/webp` for
  a thumbnail, `image/jpeg` for a spritesheet.
- A video's `seconds` is a string in OpenAI's API, as it is written; a
  client may send a number. Its `/videos/{id}` never takes
  `/videos/{id}/content` or `/remix`; an id is escaped in a call's path.
  A remix, a deletion, a page of jobs and a still (`?variant=thumbnail` or
  `spritesheet`) are the format's own operations, relayed as they came, the
  answer too, to an `openai-videos` provider only.
- Usage `{"type": "tokens"}` is `Usage`, `{"type": "duration"}` `Seconds`; a
  usage object's other fields, such as `input_token_details`, stay native.
- Speech and transcription streams stop at their `*.done` event, keeping
  its usage and leaving later data unread. A stream that ends before its
  end event fails `truncated`.
  OpenAI image streams stop after the requested number of completed images
  and are truncated if fewer arrive.
- An embeddings answer must hold one vector for each item of the call (one
  or more for a list relayed as written), each at its own `index`, in any
  order; a count that differs, an index twice or one past the inputs is a
  provider fault. Vectors in the same answer must have the same number of
  components after decoding.
- An embedding vector with a non-finite component, including a JSON number
  outside the range of `f32`, is refused as an unreadable provider response
  instead of being rewritten with JSON `null` components.
- A client body without its required field (`prompt`, an edit's `image`,
  `file`, `input`) is refused, 400, before any call. A provider's error is
  read leniently, as compatible servers write it, and a client's is written
  in OpenAI's schema, `{"error": {"message", "type", "param", "code"}}`,
  under its status.

A client of `openai-speech`, `openai-transcriptions` or `openai-videos` may
also send a top-level `provider`, `{"options": {"<vendor id>": {..}}}`, each
vendor's own settings by the id the vendors' config names it with
(`ProviderIo::vendor`); a form sends it as JSON text. A provider-only format
(`minimax-speech`, `minimax-videos`, `dashscope-transcriptions`,
`dashscope-videos`, `dashscope-speech`, `gemini-speech`, `zai-videos`,
`together-videos`, `empiriolabs-videos`, `bfl-images`, `bfl-videos`,
`elevenlabs-speech`, `elevenlabs-transcriptions`, `vidu-videos`,
`runway-images`, `runway-videos`, `ideogram-images`, `meta-videos`) reads the settings of its
call's vendor
alone, as if they were its own native fields, and lets through only the keys it
lists; this is the one bridge between formats' native fields, and only from
these three clients. A key it does not list, or one a field of the request
already maps (a `size`, `seconds`, `voice`, `language`), is refused, 400, naming
`provider.options.<vendor>.<key>`, so no setting can go around what the gateway
reads of a request. The keys:

| Format | Vendor id | Keys |
| --- | --- | --- |
| `minimax-speech` | `minimax` | `vol`, `pitch`, `emotion` (into `voice_setting`), `language_boost`, `pronunciation_dict`, `text_normalization_mode`, `voice_modify` |
| `minimax-videos` | `minimax` | `extra` |
| `dashscope-transcriptions` | `qwen` | `asr_options`, joined field by field to the `language` of the request |
| `dashscope-videos` | `qwen` | `prompt_extend`, `watermark`, `shot_type` (into `parameters`) |
| `dashscope-speech`, `gemini-speech` | `qwen`, `gemini` | none |
| `zai-videos` | `zai` | `fps`, `quality` |
| `together-videos` | `together` | `fps`, `steps`, `guidance_scale`, `output_quality` |
| `empiriolabs-videos` | `empiriolabs` | `mode` |
| `bfl-images` | `bfl` | `safety_tolerance`, `prompt_upsampling`, `disable_pup`, `raw`, `steps`, `guidance`, `image_prompt_strength` |
| `bfl-videos` | `bfl` | `safety_tolerance` |
| `elevenlabs-speech` | `elevenlabs` | `stability`, `similarity_boost`, `style`, `use_speaker_boost` (into `voice_settings`), `language_code`, `seed`, `previous_text`, `next_text`, `apply_text_normalization` |
| `elevenlabs-transcriptions` | `elevenlabs` | `diarize`, `num_speakers`, `tag_audio_events`, `timestamps_granularity` |
| `vidu-videos` | `vidu` | `off_peak`, `movement_amplitude`, `voice_id`, `is_rec`, `watermark` |
| `runway-images` | `runway` | `contentModeration` |
| `runway-videos` | `runway` | `contentModeration`, `videoUri` |
| `ideogram-images` | `ideogram` | `magic_prompt`, `background`, `style_type`, `style_preset`, `style_codes`, `image_weight`, `enable_copyright_detection` |
| `meta-videos` | `meta` | `safety_identifier`, `reference_images`, `reference_audios` |

`openrouter-videos` sends a client's `provider` as it is: it is OpenRouter's
own field.

The OpenAI formats never send `provider` on to a provider, so no vendor sees
another's settings; the one exception is a vendor whose dialect names `provider`
among its own fields (`Dialect::own_fields`), which is OpenRouter.
A vendor of an OpenAI format, a dialect of it included, takes the request's
other extra fields at the top level, and needs no `provider.options` entry.

Vendors' fields the kind has no form for (Groq's `x_groq`, Together's
`steps`) stay native, so a relay in the same format keeps them.

A vendor's departures from one of these formats are its dialect of it,
laid over the format (`respan_gateway_http::dialect::Dialected`), so a
client of the spec is still relayed to it. A dialect or a host reaches a
format's native only through that format's own functions: `fields`, and,
for each but Gemini's images, `with_fields`.

`gemini::GeminiImages`, named `gemini-images`: Gemini's image models,
such as Nano Banana, through `generateContent`, to clients and providers,
at `https://generativelanguage.googleapis.com/v1beta` with the key in
`x-goog-api-key`.

- A call is `POST /models/{model}:generateContent`, one user turn of the
  images to edit (`inlineData`, or `fileData` for one named by URL) and the
  prompt. Its `aspect_ratio` is the `imageConfig`'s `aspectRatio` and its
  `resolution` the `imageSize` (`1K`, `2K`, `4K`), as given; what they do
  not say its `size` does, as the nearest aspect ratio
  Gemini draws (1:1, 2:3, 3:2, 3:4, 4:3, 4:5, 5:4, 9:16, 16:9, 21:9;
  within 5%, else 400), with an `imageSize` of `2K` or `4K` above 1K; its
  count `candidateCount`, which Gemini's image models refuse above 1. As
  Gemini edits by prompt alone, a mask is dropped.
- An answer's images are its parts' `inlineData` (or `fileData`), not its
  thoughts'; its text is dropped; its usage is `usageMetadata`'s. An
  answer with no image is refused, 400 `no_image`, saying why: the
  `finishReason` or block reason, and what the model said.
- A client of it, served by any provider of the kind: a `POST` to
  `.../models/{model}:generateContent` or `:streamGenerateContent`, one
  user turn of text and images; a history is refused, 400.
  Image parts accept both JSON and proto field names (`inlineData` or
  `inline_data`, `fileData` or `file_data`, likewise for MIME type and file URI).
  `generationConfig`'s `candidateCount` is the count, its `imageConfig`'s
  `aspectRatio` and `imageSize` the `aspect_ratio` and `resolution`, and, of
  one of those aspect ratios (and `1K`, `2K` or `4K`), a size too, about
  Gemini's own (`1248x832` for 3:2); `responseModalities` is dropped, as
  the answer is images; the rest of it, and the body's other fields, are
  this format's native fields. The answer is one candidate of the images
  and the usage; a stream is that response once, as SSE with `alt=sse`,
  else in a JSON array.

`gemini::GeminiImagen`, named `gemini-imagen`: Gemini's Imagen models
through `predict`, to clients and providers, at
`https://generativelanguage.googleapis.com/v1beta` with the key in
`x-goog-api-key`.

- A call is `POST /models/{model}:predict`, one instance of the prompt.
  Its `aspect_ratio` is the `aspectRatio` and its `resolution` the
  `imageSize` (`1K`, `2K`), as given; what they do not say its `size`
  does, as the `aspectRatio` of the nearest ratio Imagen draws (1:1, 3:4,
  4:3, 9:16, 16:9; or one of its own sizes, such as `1280x896` for 4:3;
  within 5%, else 400), with an `imageSize` of `2K` above 1K. Its count is
  `sampleCount`. Imagen on the Gemini API draws from a prompt alone,
  so images to edit are refused, 400.
- An answer's images are its `predictions`' `bytesBase64Encoded` (or
  `gcsUri`). An answer with no image is refused, 400 `no_image`, with a
  prediction's `raiFilteredReason` if it has one. Imagen reports no usage.
- A client of it, served by any provider of the kind: a `POST` to
  `.../models/{model}:predict`, one instance of a prompt alone.
  `parameters`' `sampleCount` is the count, its `aspectRatio` and
  `imageSize` the `aspect_ratio` and `resolution`, and also a size when
  Imagen draws that ratio (`896x1280` for 3:4, twice that at `2K`); the
  rest of them, and the body's other fields, are this format's native
  fields. The answer is the images as `predictions`, each with its
  `mimeType` and `bytesBase64Encoded`, or `gcsUri` for an image a provider
  keeps at a URL.
- The gateway serves it beside `gemini-generate`, at the same paths: a
  call is an image's if routing sends its model, of the image kind, to a
  provider that cannot take the call as `generateContent`, else a chat's.
  So a Gemini client draws with OpenAI's models, and Gemini's own image
  models are asked as they were, as chats, which keep a conversation.

`gemini::GeminiOmni`, named `gemini-omni`: Gemini Omni's videos as the Gemini API serves them, to clients and providers,
at `https://generativelanguage.googleapis.com/v1beta` with the key in
`x-goog-api-key`.

- A `Create` needs a Gemini Omni model (`gemini-omni-*`, else 400) and is
  `POST /interactions`: its prompt, after its reference image if any, the
  `input`, its `aspect_ratio` and `resolution` the `response_format`'s as
  given, else its `size` those (16:9 or 9:16, else 400), its `seconds` the
  `duration` (`"8s"`); its other native fields (`negativePrompt`,
  `personGeneration`) have no place, so they are dropped.
  Its video is a file of the Files API, asked at a URI, and the file is its
  job: its name, `files/{id}`, in unpadded base64url after `omni_`
  (`GeminiOmni::job_id`, `GeminiOmni::file`), as a path segment holds it.
  An id that starts `veo_`, as these were spelled before, names its file the
  same, so jobs issued so still poll and fetch; another id is not found, 404.
  A job is retrieved by `GET /files/{id}`, `in_progress` until the file is
  `ACTIVE`, `completed` then with the file's download URI as its video,
  `failed` if `FAILED`. An error in place of an interaction or file is
  reported even on HTTP 200. An answer with no video or error is the
  provider's fault, 502.
  The interaction's `usage`, its tokens by modality, is the created job's
  native `usage`; a file reports none.
- Content is a `GET` of the URL its job names at the provider's base, its
  path after the version, so the key goes to no other host. The Gemini API
  may redirect it to storage: the transport follows only if told to
  (`HttpTransport::follow_redirects`, which says which locations), else the
  answer is a 502. A redirect to another origin leaves the key behind.
- Another format's operation, such as OpenAI's remix, delete, list or
  thumbnail, is refused, 400 `unsupported`, before any call.
- A client of it, served by any provider of the kind, in the Gemini API's
  long-running operation dialect: it creates with
  `POST .../models/{model}:predictLongRunning` (one instance; its prompt,
  its base64 `image`; `aspectRatio`, `resolution` and `negativePrompt` read
  as the kind's, the first two as a size too, `durationSeconds` as seconds,
  its other parameters kept as `gemini-omni` native fields). A job is answered as an operation named
  `models/{model}/operations/{job id}`, polled at `GET .../{name}`, so a
  follow-up reaches the job's provider by its id; done, it names its video
  at the gateway, `GET .../files/{job id}:download?alt=media`, never the
  provider's own URL, which would need its key. A failure is the
  operation's `error`, or, filtered, a response of
  `raiMediaFilteredReasons`; a refusal is Google's `{"error": {code,
  message, status}}`. An operation reports no progress: it is done or not.
  Polling a Gemini Omni operation by its qualified name returns that same
  name, including when the provider reports the video through the Files API.

`openrouter::OpenRouterVideos`, named `openrouter-videos`: OpenRouter's video
generation, as a provider only, its key a bearer token. Its job ids start
`gen-vid-`, which `video::VideoJobs` routes a follow-up by.

- `POST /videos` makes a job: the kind's `seconds` go as `duration`, its
  `size` as it is, its `aspect_ratio`, `resolution`, `generate_audio` and
  `seed` as they are (it takes no negative prompt), its reference image, a
  URL or a data URL of its bytes, as the first of the `frame_images`, and
  its `openrouter-videos` native fields as they are.
- `GET /videos/{id}` polls it: `pending` is `queued`, `in_progress`,
  `completed` and `failed` are the kind's, its error a string; `cancelled`
  and `expired` are `failed`, with that as the error unless one is said; its
  `unsigned_urls` are the job's videos; its `usage`, the cost of a job
  done, is the job's native `usage`; the signed `urls` of its video are
  dropped.
  It reports no progress, model, size or length. `GET /videos/{id}/content`
  is the video's bytes, relayed as they come. It answers a 404 for the
  content of a job not finished, as for a job it never made, so
  `video::LocateContent` retrieves the job first and refuses one not
  finished, 400 `video_not_ready`.
- Another format's operation, such as OpenAI's remix, delete, list or
  thumbnail, is refused, 400 `unsupported`, before any call.

`together::TogetherVideos`, named `together-videos`: Together's video
generation, as a provider only, its key a bearer token, its base URL the
API's host with no version (`https://api.together.xyz`). Its job ids are
Together's after `together_`, which `video::VideoJobs` routes a follow-up by.

- `POST /v2/videos` makes a job: the kind's `seconds` go as they are, as
  text, its `size` as `width` and `height`, its reference image, a URL or a
  data URL of its bytes, as the first of the media's `frame_images`, its
  `aspect_ratio` as `ratio`, its `resolution`, `generate_audio`,
  `negative_prompt` and `seed` as they are, and its `together-videos` native
  fields as they are.
- `GET /v2/videos/{id}` polls it: `queued`, `in_progress`, `completed` and
  `failed` are the kind's, its error `{code, message}`; `cancelled` is
  `failed`, with that as the error unless one is said; its model, size and length
  are the job's; the `video_url` of its `outputs` is its video, and their
  `cost`, what it charged, the job's native `cost`.
- It serves the video only at that URL, so content is refused, 400
  `unsupported`, before any call, as is another format's operation, such as
  OpenAI's remix, delete, list or thumbnail.

`gemini::GeminiSpeech`, named `gemini-speech`: Gemini's speech models
(`gemini-3.8-flash-tts`) on `POST /interactions`, as a provider only, its key
in `x-goog-api-key`.

- The text is one user turn, `instructions` its `speech_metadata` `style`, a
  voice a prebuilt voice of the `speech_config`, and the audio format the
  `response_format`'s `mime_type`: `mp3` (unless asked), `wav` or `pcm`
  (`audio/l16`, 16-bit at 24 kHz). Another format, a `speed` and
  `instructions` with no voice (Gemini refuses a style without one) are
  refused, 400, before the call.
- The audio is the answer's base64 `audio` content, the whole of it at once.
  Empty parts are skipped. An answer with no audio bytes is a provider fault.
  Usage counts input and output tokens. Other counts, such as tokens by
  modality, stay in the native `{"usage": {..}}`.

`gemini::GeminiTranscriptions`, named `gemini-transcriptions`: Gemini's
transcription models (`gemini-3.5-transcribe`) on
`POST /models/{model}:generateContent`, as a provider only, its key in
`x-goog-api-key`.

- A call is one user turn: the prompt, if any, as text, then the audio, as
  `inlineData` (or `fileData`, for audio named by URL). The language is the
  `languageCodes` of the `generationConfig`'s `audioTranscriptionConfig`, the
  temperature the config's. A translation is refused, 400, before the call.
  Its native fields go in the body, such as an `audioTranscriptionConfig` of
  `wordTimestamp` or `diarization`.
- The transcript is the text of the answer's `audioTranscription` parts, its
  words theirs, timed, the last one's end its length, and each part a speaker
  is named for a segment; usage is `usageMetadata`'s tokens. Audio with no
  speech is an empty transcript.

`empiriolabs::EmpirioLabsImages`, a provider format of OpenAI's name,
`openai-images`: OpenAI's images as EmpirioLabs AI serves them, its base URL
with the version (`https://api.empiriolabs.ai/v1`). An image it did not
finish within its wait, about four minutes, or was not asked to wait for
(`sync: false`), it answers as a job, which is polled at `GET /jobs/{id}`
every two seconds until it ends, within the call. The job's `result` is the
answer it would have given; a job that failed is a 502 of the error it
gives. It streams no images, so its answer is read whole.

`empiriolabs::EmpirioLabsVideos`, named `empiriolabs-videos`: EmpirioLabs
AI's video generation, as a provider only, its key a bearer token, its base
URL the API's host with no version (`https://api.empiriolabs.ai`). Its job
ids are the provider's after `empiriolabs_`, which `video::VideoJobs` routes
a follow-up by.

- `POST /v1/videos/generations` makes a job: the kind's `seconds` go as its
  `duration`, its reference image, a URL or a data URL of its bytes, as its
  `image`, its `resolution` and `aspect_ratio` as they are, else its `size`
  as a `resolution` (`<short side>p`, for 360, 480,
  540, 720, 768 or 1080) and an `aspect_ratio` (16:9, 9:16, 1:1, 4:3, 3:4,
  3:2, 2:3 or 21:9, the nearest within 5%), and its `empiriolabs-videos`
  native fields (`mode`) as they are. Its audio switch is named by model, so
  `generate_audio` is written as the model's own (`audio` on Pixverse v5.6
  and Wan 2.6 and 3.0, `generate_audio_switch` on Pixverse v6 and C1,
  `generate_audio` on Seedance 2, `sound` on Kling v3 and O3), and is not
  sent to a model with none. Any other `size` is
  refused, 400, before any call; a model that lacks the
  resolution answers with its own error.
- `GET /v1/jobs/{id}` polls it: `processing`, `completed` and `failed` are
  the kind's, `cancelled` is `failed`, with that as the error unless one is
  said, its error `{code, message}`; its model is
  the job's; the `url`s of its `result`'s `data` are its videos, their
  `duration_seconds` its length, and the `usage`'s `cost_usd`, what it
  charged, the job's native `cost_usd`.
- It serves a video only at those URLs, so content is refused, 400
  `unsupported`, before any call, as is another format's operation, such as
  OpenAI's remix, delete, list or thumbnail.

`zai::ZaiVideos`, named `zai-videos`: Z.ai's CogVideoX video generation on
its international site, as a provider only, its key a bearer token, its base
URL the API with its version (`https://api.z.ai/api/paas/v4`). Its job ids
are Z.ai's after `zai_`, which `video::VideoJobs` routes a follow-up by.

- `POST /videos/generations` makes a job: the kind's `seconds` go as
  `duration` and its `size` as `size`, as they are, its reference image, a
  URL or a data URL of its bytes, as `image_url`, `generate_audio` as
  `with_audio`, and its `zai-videos` native fields (`quality`, `fps`) as
  they are.
- `GET /async-result/{id}` polls it: `PROCESSING`, `SUCCESS` and `FAIL` are
  the kind's; the `url` of its `video_result` is its video.
- It serves the video only at that URL, so content is refused, 400
  `unsupported`, before any call, as is another format's operation, such as
  OpenAI's remix, delete, list or thumbnail.

`meta::MetaSegmentations`, named `meta-segmentations`: Meta's Segment
Anything models (`sam-3.1`) on its Responses API, of the segmentation kind,
its key a bearer token, its base URL the API with its version
(`https://api.meta.ai/v1`).

- A client sends `POST /meta/v1/responses`, as OpenAI Responses has
  `/v1/responses`: an SDK whose base URL is the gateway's `/meta/v1` calls
  it as it calls Meta. A provider is called at `/responses`.
- A request's `input` is one user message of an `input_text`, the prompt (a
  phrase, or marks on the objects in Meta's own tokens), and an
  `input_image` or an `input_video`, at a URL, as a `data:` URL or by a
  file's id. Its other fields, such as the `metadata` that says how masks
  are encoded, are the format's native fields. An `input` whose media is a
  file's id is sent as it came.
- An answer's text is the objects found, a line a frame, each a `box` and a
  `mask` in Meta's own tokens, kept as text. A stream's
  `response.output_text.delta`s are the kind's deltas and its
  `response.completed` the segmentation; its other events go to a client as
  they came, and it ends with `[DONE]`. A stream that ends without a
  `response.completed` fails `truncated`.
- The usage's `images_processed` is the images billed and its
  `video_frames_processed` the frames.

`meta::MetaTranscriptions`, named `meta-transcriptions`: Meta's speech
recognition (`muse-voice-transcribe-1.0`) on `POST /asr/transcribe`, as a
provider only, its key a bearer token, its base URL the API with its version
(`https://api.meta.ai/v1`).

- A call is a form of a `request`, JSON of the model, the `audioEncoding`,
  `WAV`, and the format's native fields (`mode`, `keywords`,
  `languageBias`), and the `audio`, its bytes. Meta takes only a WAV of mono
  16-bit PCM at 16 or 24 kHz, and refuses another itself.
- Audio at a URL, a translation, a prompt and a temperature are refused,
  400, before the call. A language is not sent: Meta takes languages by
  name, as a bias.
- The transcript is the answer's `transcript`, its length and the seconds
  billed its `audioDurationMs`, and its `turns`, which a `mode` asks for,
  the segments, each with its speaker, if named.

`meta::MetaVideos`, named `meta-videos`: Meta's video generation
(`muse-video-2.0`), as a provider only, its key a bearer token, its base
URL the API with its version (`https://api.meta.ai/v1`). Its job ids are
Meta's after `meta_`, which `video::VideoJobs` routes a follow-up by.

- `POST /videos` makes a job: the kind's `seconds` go as `duration`,
  `aspect_ratio` (or the nearest of `size`) as `ratio`, `resolution` as
  `resolution`, its reference image, a URL or a data URL of its bytes, as
  the item of `reference_images`, and its `meta-videos` native fields as
  they are. `negative_prompt`, `seed` and `generate_audio` are refused,
  400, before any call.
- `GET /videos/{id}` polls it (`queued`, `in_progress`, `completed` and
  `failed` are the kind's), and `GET /videos/{id}/content` downloads the
  MP4; another format's operation, such as OpenAI's remix, delete, list or
  thumbnail, is refused, 400, before any call.
- A client of OpenAI's endpoint may send `provider.options.meta` keys
  (`safety_identifier`, `reference_images`, `reference_audios`), which join
  the body unless already mapped.

`minimax::MiniMaxVideos`, named `minimax-videos`: MiniMax's video
generation (its `/v2` API, the H3 models), as a provider only, its key a
bearer token, its base URL the API's host with no version
(`https://api.minimax.io`). Its job ids are MiniMax's after `minimax_`,
which `video::VideoJobs` routes a follow-up by.

- `POST /v2/video_generation` makes a job: the kind's `seconds` go as its
  `duration`, its prompt as the `text` of its `content`, its reference image
  as the `first_frame` image there, its `aspect_ratio` as `ratio`, its
  `resolution` (upper case) and `generate_audio` as they are, else its
  `size` as a `ratio` and a
  `resolution` (`480P` or `768P` by its short side, the ratio the one of
  MiniMax's nearest, within 5%: 864x480 is 16:9, 480P), and its
  `minimax-videos` native fields (`extra`) as they are. A `size` MiniMax
  does not make is refused, 400, before any call, unless the request says
  both `aspect_ratio` and `resolution`.
- `GET /v2/query/video_generation/{id}` polls it: `queued`, `running`,
  `succeeded` and `failed` are the kind's, its error `{code, message}`;
  `cancelled` is `failed`, with that as the error unless one is said. The
  `content.url` of its task, a time-limited URL, is its video, and its
  `usage`, what it bills, the job's native `usage`.
- It serves the video only at that URL, so content is refused, 400
  `unsupported`, before any call, as is another format's operation, such as
  OpenAI's remix, delete, list or thumbnail.
- An answer whose `base_resp.status_code` is not 0 is the fault it says,
  as for `minimax-speech`, and one with an empty `task_id` is no job.

`gemini::GeminiEmbeddings`, named `gemini-embeddings`: Gemini's embedding
models on `POST /models/{model}:batchEmbedContents`, its key in
`x-goog-api-key`.

- Every text is one request of the batch, one part each; `dimensions` is
  each request's `outputDimensionality`.
- An item of parts is one request of those parts, one joint vector. Media
  goes inline from its bytes (`inlineData`), or from its URL for Gemini to
  fetch (`fileData`) with its type, which may be a family's wildcard such as
  `image/*`; a URL of no type at all is refused, 400, before the call. An
  item's native fields, such as `title`, go in its request; the `input_type`
  is each request's `taskType` (`query` is `RETRIEVAL_QUERY`, `document`
  `RETRIEVAL_DOCUMENT`, with `classification` and `clustering`).
- An answer must hold one vector for each request; another count is a
  provider fault.
- Usage is `usageMetadata`'s `promptTokenCount`, which Gemini reports for
  some models only (not `gemini-embedding-001`); its OpenAI-compatible
  endpoint reports none. `promptTokenDetails` are the input tokens of each
  modality (text, image, audio, video, document).
- Token ids are refused, 400, before the call; other fields of another
  format, such as an end user's id, are dropped.
- A vector with a non-finite component, including a JSON number outside
  the range of `f32`, is refused as a provider fault instead of being
  rewritten with JSON `null` components.
- A client speaks it too, of any provider of the kind: a `POST` to
  `.../models/{model}:embedContent`, one request, or
  `:batchEmbedContents`, its `requests`. Each batch entry may omit `model` or
  name the model in the path, with or without `models/`. A different model
  is refused before the call. A request's `content` is an item:
  a text if it is one `text` part and says no more, else parts (`text`,
  `inlineData`, `fileData`). An `outputDimensionality` every request says
  is the `dimensions`, and a `taskType` every request says, if the kind has
  it, the `input_type`; a request's other fields, such as `title`, and sizes
  or task types that differ between requests, stay its item's, for a
  Gemini provider only: another provider is not sent them. The answer is
  `embedding`, or `embeddings`, and the usage as `usageMetadata`.

`bedrock::BedrockEmbeddings`, named `bedrock-embeddings`: Amazon Bedrock's
embedding models on InvokeModel, `POST /model/{model}/invoke`, as a provider
only, its key a Bedrock API key as a bearer token.

- Cohere Embed (`cohere.embed-*`) embeds every text in one call as a
  `search_document` unless the request's `input_type` says another (`query`
  is a `search_query`, with `classification` and `clustering`); v4 takes
  `dimensions` as `output_dimension`. Titan has no input type, so one is
  dropped.
- Titan Text (`amazon.titan-embed-text-*`) and Titan Multimodal's texts
  (`amazon.titan-embed-image-v1`) embed one text per call, so a request of
  several is refused, 400; v2 and Multimodal take `dimensions`.
- An answer must hold one vector for each text; another count is a
  provider fault.
- Usage is the input tokens Bedrock counts: Titan's `inputTextTokenCount`,
  else the `x-amzn-bedrock-input-token-count` header.
- Token ids, parts and a `dimensions` the model takes none of are refused,
  400, before the call; other fields of another format, such as an end
  user's id, are dropped.
- A vector with a non-finite component, including a JSON number outside
  the range of `f32`, is refused as a provider fault instead of being
  rewritten with JSON `null` components.

`bedrock::BedrockImages`, named `bedrock-images`: Amazon Bedrock's Stability AI
models on InvokeModel, `POST /model/{model}/invoke`, as a provider only, its
key a Bedrock API key as a bearer token.

- Stable Image Core and Ultra and Stable Diffusion 3.5 Large
  (`stability.*`) draw from a prompt, with the request's `aspect_ratio` as
  given, else the nearest of its `size` (within 5%, else 400; `auto` sends
  none). Stable
  Diffusion 3.5 Large (with `mode`) and Ultra take an edit as an
  image-to-image, Core takes none.
- The Image Services (`stability.stable-*`: inpaint, outpaint, erase object,
  search and replace, search and recolor, remove background, style transfer,
  style guide, control sketch and structure, and the fast, creative and
  conservative upscales) edit the first image, sent as `image` (style
  transfer's `init_image`, with the second as `style_image`), and take no
  generation. The request's `mask` goes as `mask` to inpaint and erase, and is
  refused by the rest: it is Stability's, white where it paints. An edit's `size` is dropped, but for style guide's
  `aspect_ratio`; the prompt is dropped where a service takes none (erase,
  remove background, fast upscale).
- The request's `seed`, `negative_prompt` and `output_format` are sent as
  they are, and Stability's own fields are native fields of the request,
  sent as they are, a form's numbers as numbers: `style_preset`, `strength`, `search_prompt`, `select_prompt`, `grow_mask`,
  `left`, `right`, `up`, `down`, `creativity`, `control_strength`,
  `fidelity`, `composition_fidelity`, `style_strength` and `change_strength`.
  Other fields of another format, such as a `quality` or `user`, are dropped.
- An answer's `images` are the images, each of the type its bytes say; a
  `finish_reasons` entry that is not null is a fault, not an image: a filter's
  is a 400 coded `content_filter`, `Inference error` a provider fault.
  Bedrock reports no tokens for these models, so there is no usage; a call
  makes one image.
- More than one image (`n`), images or a mask by URL, an image to a model
  that takes none (or none to a service that edits), a `size` of no aspect
  ratio Stability draws, and a `response_format` but `b64_json` are refused,
  400, before the call.

`dashscope::{DashScopeSpeech, DashScopeTranscriptions}`, named
`dashscope-speech` and `dashscope-transcriptions`: Alibaba Cloud Model
Studio's audio models on DashScope's own API, as a provider only. Its
OpenAI-compatible endpoint serves chat alone. A provider's base URL is its
region's API, with the version, `https://dashscope-intl.aliyuncs.com/api/v1`,
its key a bearer token.

- Speech (`qwen-audio-3.*-tts-*`) is a `POST` to
  `/services/audio/tts/SpeechSynthesizer`, asked to stream
  (`X-DashScope-SSE: enable`), as its whole answer names the audio at a URL.
  The text, voice, `instructions` (as `instruction`), speed (as `rate`),
  `sample_rate` and audio format, `mp3` unless asked, are its `input`. Each event's base64
  `output.audio.data` is the next chunk of audio; the last event's
  (`finish_reason: "stop"`) usage is its tokens, the rest of it, such as
  the `characters` some models bill, a native `{"usage": {..}}`. A request
  without a voice, or of a format but `mp3`, `wav`, `pcm` and `opus`, is
  refused, 400, before the call; a parameter DashScope refuses, in the
  stream or as a refusal written as an event, is a 400.
- Recognition of a whole file (`qwen-audio-3.*-asr-flash`, `qwen3-asr-flash`,
  `fun-asr-flash-*`) is a `POST` to
  `/services/aigc/multimodal-generation/generation`, a user message of the
  audio as a data URI of its bytes, or its URL, with its `format` (from its
  type) and the language as both `language_hints` and `asr_options.language`
  in `parameters`, as Qwen3-ASR and the other models each read one. The answer's
  `output.text`, or its first choice's text, is the transcript
  (`qwen-audio-4-asr` takes the audio as an `input_audio` part and answers its
  `text` at the top of its body); its usage is
  the seconds billed and its tokens, if any. A translation, a prompt and a
  temperature are refused, 400, before the call.

`bfl::BflImages`, named `bfl-images`: Black Forest Labs' FLUX models on its
own API, as a provider only, the key in `x-key`. Each model is an endpoint,
`POST /{model}` (`/flux-2-pro`), which answers a task at once; the task is
run to its end within the call, so its client waits as for any other image.

- The task's `polling_url` is at a host of the region that runs it, not the
  base URL's, so the poll names its own location (`path::set_location`): the
  format allows Black Forest Labs' hosts over HTTPS alone, and a poll at
  another host carries no key, which it does not need.
- The prompt is the `prompt`. The images to edit, each a URL or a data URL
  of its bytes, are FLUX.3's `images`, FLUX1.1 and FLUX.1 dev's one
  `image_prompt`, FLUX.1 Fill's one `image`, and any other model's
  `input_image`, `input_image_2` and so on. A `size` is the `width` and
  `height`, or the `aspect_ratio` it has for Kontext and FLUX1.1 Ultra, which
  take no sides; `auto` sends none. An `aspect_ratio`, `resolution`, `seed`
  and `output_format` go as they are. A mask, as a URL or a data URL, is the
  `mask` of the first image, for FLUX.3.1 and FLUX.1 Fill, which takes its
  bytes as bare base64.
- It draws one image a call: a count above one, a mask for another model,
  FLUX.1 Fill's mask by URL, and a `response_format` but `url` are refused,
  400, before the call.
- A task is `Pending`, `Reasoning` or `Generating` until `Ready`: its image
  is its `result`'s `sample`, at a URL signed for about ten minutes. A
  moderated one (`Request Moderated`, `Content Moderated`) is a 400 coded
  `content_filter` naming why, and any other end a 502.
- What the task said of its charge when made, its `cost` in credits and the
  megapixels it read and drew (`input_mp`, `output_mp`), where the model
  reports them, is a native `{"usage": {..}}` after the image.

`ideogram::IdeogramImages`, named `ideogram-images`: Ideogram's models on
its own API, as a provider only, the key in `Api-Key`. Each model is an
endpoint, `POST /image/generate/{model}` (`/image/generate/ideogram-4-6`),
asked to answer at once (`async`) with a `generation_id`; the generation is
run to its end within the call, read at `GET /generations/{generation_id}`,
so its client waits as for any other image.

- The prompt is the `prompt`, the count the `num_images`, and a `seed` and
  `negative_prompt` go as they are. The images to edit go as files, in a
  form: Ideogram 4.5 and 4.6 take them at the same endpoint, as `images`,
  with a mask as `mask`; an Ideogram Vector model, at
  `/svg/generate/{model}`, as `images`; any other model takes one, the
  `image` of `/image/remix/{model}`, or of `/image/inpaint/{model}` with a
  mask. A mask goes as it is: Ideogram reads its black as what to redraw.
- A `size` goes as it is for Ideogram 4.5 and 4.6; it is the `resolution` of
  the others, or, for Ideogram 2, the transparent models and the vector
  ones, which take no sides, the `aspect_ratio` nearest it of those the
  model draws, and is refused, 400, where none is near; `auto` sends none
  there. An `aspect_ratio`, which Ideogram takes with no `resolution`, is
  sent without the `size`, as Ideogram spells one, `16x9`, and a
  `resolution` as it is. An OpenAI client's `quality` and `background`, but `auto`, go
  as they are; for a model but Ideogram 4.5, 4.6 and the vector ones, which
  takes a `rendering_speed` and no `quality`, a `quality` of `low`, `medium`
  or `high` is its `turbo`, `default` or `quality`, and another is refused,
  400.
- An image by URL, which Ideogram does not read, a second image for a model
  that takes one, a mask with no image, an `aspect_ratio` or a `resolution`
  for Ideogram 4.5 and 4.6, which read neither, an `output_format`, and a
  `response_format` but `url` are refused, 400, before the call.
- A generation is `pending` until `completed`: its images are the `url` of
  each of its `data`. An image that did not pass its safety check has none
  and is left out; where none did, and for a generation that `failed` as
  `content_policy_violation`, the answer is a 400 coded `content_filter`,
  and any other failure a 502.
- What the generation was charged, its `usage_cost_usd_micros`, where
  Ideogram reports it, is a native `{"usage": {..}}` after the images.

`bfl::BflVideos`, named `bfl-videos`: Black Forest Labs' FLUX 3 video
(`flux-3-video`), as a provider only, the key in `x-key`, its base URL that
of `bfl-images`. Its job ids are `bfl_`, the region's host and Black Forest
Labs' id, which `video::VideoJobs` routes a follow-up by and a poll needs.

- `POST /flux-3-video` makes a task: the kind's `seconds` as `duration`,
  its `aspect_ratio` (or the nearest of its `size`), `resolution` and
  `generate_audio` as they are, its reference image as the `keyframes` of an
  `i2v` `mode` (else `t2v`, or `v2v` where its native fields name a
  `start_video`). A `seed` and a `negative_prompt` are refused, 400, before
  any call.
- The task's `polling_url`, at its region's host, is read with `GET` without
  the key, on the hosts `bfl-images` allows. `Pending` is `queued`,
  `Reasoning` and `Generating` `in_progress`, `Ready` `completed` with its
  `result`'s `sample` as the video; a moderated task is `failed`, coded
  `content_filter`, and any other end `failed` as it says.
- Its `cost` in credits and `input_mp`, `output_mp` are the job's native
  fields. A job made has the seconds asked for, none for `auto`; a poll's has
  none, as its answer does not say its length.
- It serves the video only at that URL, so content is refused, 400
  `unsupported`, before any call, as is another format's operation.

`vidu::ViduVideos`, named `vidu-videos`: Vidu's video generation, as a
provider only, the key after `Token` in `Authorization`, its base URL the API
with its version (`https://api.vidu.com/ent/v2`). Its job ids are Vidu's
after `vidu_`, which `video::VideoJobs` routes a follow-up by.

- `POST /text2video` makes a task from a prompt alone and `POST /img2video`
  one from a reference image, a URL or a data URL of its bytes, the one of
  `images`: the kind's `seconds` as `duration`, its `resolution` and `seed`
  as they are, `generate_audio` as `audio`. A video from a prompt takes the
  `aspect_ratio`, or the nearest of the `size`; one from an image has the
  image's shape, so an `aspect_ratio` beside it is refused, 400, and so is a
  `negative_prompt`, before any call.
- `GET /tasks/{id}/creations` polls it: `created` and `queueing` are
  `queued`, `processing` `in_progress`, `success` `completed` with the `url`
  of each of its `creations` as its videos, which Vidu serves for a day;
  `failed` is the kind's, its `err_code` the error's code, `content_filter`
  where Vidu's moderation ended it, its `err_msg` the message.
- The `credits` a task cost are the job's native `credits`. A job has the
  model and the seconds its answer names.
- It serves a video only at that URL, so content is refused, 400
  `unsupported`, before any call, as is another format's operation.
- Left out: its videos between a first and a last frame
  (`/start-end2video`) and from reference subjects (`/reference2video`),
  which take more images than the kind's one reference.

`runway::RunwayImages`, named `runway-images`: Runway's image models
(`gen4_image`) on its own API, as a provider only, a bearer key. Every call
names the API's version, `X-Runway-Version: 2024-11-06`.
`POST /text_to_image` answers a task at once; the task is run to its end
within the call, `GET /tasks/{id}` read until it ends, so its client waits
as for any other image.

- The prompt is the `promptText`. The images to draw from, each a URL or a
  data URL of its bytes, are the `referenceImages`. A `size`, `WxH`, is the
  `ratio` (`1920:1080`), which Runway takes as the pixels to draw; `auto`
  sends none. A `seed` goes as it is.
- It draws one image a call, at a URL: a count above one, a mask, a
  `negative_prompt`, an `aspect_ratio`, a `resolution`, an `output_format`
  and a `response_format` but `url` are refused, 400, before the call.
- A task is `PENDING`, `THROTTLED` or `RUNNING` until it has `SUCCEEDED`:
  its images are the URLs of its `output`, served for a day or two. One that
  `FAILED` on moderation (a `failureCode` of `SAFETY`) is a 400 coded
  `content_filter`, and any other end a 502.
- The credits a task that ended was charged, its `cost`, are a native
  `{"usage": {"credits": n}}` after the images.

`runway::RunwayVideos`, named `runway-videos`: Runway's video generation
and editing (`gen4.5`, `aleph2`), as a provider only, its key, base URL and
version header those of `runway-images`. Its job ids are Runway's after
`runway_`, which `video::VideoJobs` routes a follow-up by.

- A creation is a `POST /video_to_video` where its native fields, or the
  vendor's `provider.options`, name a `videoUri`, the video to edit, a
  `POST /image_to_video` where it has a
  reference image, its `promptImage`, and a `POST /text_to_video` otherwise:
  the kind's `seconds` as `duration`, its `size`, `WxH`, as the `ratio`
  (`1280:720`), its `seed` as it is. A `negative_prompt`, a
  `generate_audio`, an `aspect_ratio` and a `resolution` are refused, 400,
  before any call.
- `GET /tasks/{id}` polls it. `PENDING` and `THROTTLED` are `queued`,
  `RUNNING` `in_progress`, `SUCCEEDED` `completed` with the URLs of its
  `output` as the videos; `FAILED` is `failed` with its `failure` and
  `failureCode`, coded `content_filter` where moderation refused it, and
  `CANCELLED` `failed` as that.
- The credits a job that ended was charged, its `cost`, are the job's native
  `credits`. A job made has the seconds asked for; a poll's has none, as its
  answer does not say its length.
- It serves a video only at its URL, so content is refused, 400
  `unsupported`, before any call, as is another format's operation.
- A call Runway refuses for its body keeps what it says of each field, its
  `issues`, in the message, as one of `runway-images` does.

`dashscope::DashScopeImages`, named `dashscope-images`: Alibaba Cloud Model
Studio's image models, as a provider only, at the same base URL. Qwen-Image
(`qwen-image-2.0`) and Wan from 2.6 (`wan2.6-t2i`) answer at once. Wan
before 2.6 (`wan2.2-t2i-flash`) and Qwen-MT-Image (`qwen-mt-image-2.0`) draw
only as a task, which is run to its end within the call: its client waits
as for any other image.

- A model that answers at once takes a `POST` to
  `/services/aigc/multimodal-generation/generation` of one user message:
  the images to edit, each a URL or a data URL of its bytes, then the
  prompt as text. Its `parameters` are the count as `n`, one unless asked
  (Wan makes four otherwise), the `size` as `1024*768` (`auto` sends none),
  and a request's `negative_prompt` and `seed`, and the `prompt_extend` and
  `watermark` OpenAI's clients send, a form's text read as a boolean. Other fields of another format, such as a `quality`, are
  dropped.
- A Wan model before 2.6 takes a `POST` to
  `/services/aigc/text2image/image-synthesis`, asked to run as a task
  (`X-DashScope-Async: enable`): its `input` is the `prompt` and the
  `negative_prompt`, its `parameters` the rest. It draws a prompt alone,
  so an image is refused, 400, before the call.
- Qwen-MT-Image, which translates the text in an image, takes a `POST` to
  `/services/aigc/image2image/image-synthesis`, as a task too: its `input`
  is the first image as `image_url`, and a request's `target_lang`, which
  it needs, its `source_lang`, `auto` unless said, and its `ext`. The
  prompt, count and size say nothing to it.
- A task is polled at `GET /tasks/{id}` every two seconds until it ends.
  Nothing times the wait but each call's own transport, and a client that
  leaves ends it. A task that failed is a 502, or a 400 for a parameter
  DashScope refused.
- An answer's images are those of its choices' content, a task's those of
  its `results` or its `image_url`, at URLs DashScope keeps for 24 hours;
  its `usage`, the images it made and their size, is a native
  `{"usage": {..}}`, as it reports no tokens.
- A mask and a `response_format` but `url` are refused, 400, before the
  call; a `size` DashScope does not draw is its own 400.

`dashscope::DashScopeVideos`, named `dashscope-videos`: Alibaba Cloud Model
Studio's Wan video generation, as a provider only, at the same base URL. Its
job ids are DashScope's task ids after `dashscope_`, which `video::VideoJobs`
routes a follow-up by.

- A `POST` to `/services/aigc/video-generation/video-synthesis`, asked to run
  as a task (`X-DashScope-Async: enable`), makes a job: the kind's prompt and
  reference image are the `input`'s `prompt` and `img_url`, its `seconds` and
  `size` (as `832*480`) the `parameters`' `duration` and `size`, and its
  `dashscope-videos` native fields the body's, an `input` or `parameters`
  object laid into those field by field (`resolution`, `prompt_extend`); the
  kind's `negative_prompt` is the `input`'s and its `seed` a parameter.
- `GET /tasks/{id}` polls it: `PENDING`, `RUNNING`, `SUCCEEDED` and `FAILED`
  are the kind's, its error the output's `code` and `message`; `CANCELED` and
  `UNKNOWN` are `failed`, with that as the error unless one is said. Its model, length and size are the job's,
  the `output.video_url` (valid for 24 hours) its video, and the `usage` its
  native `usage`.
- It serves the video only at that URL, so content is refused, 400
  `unsupported`, before any call, as is another format's operation, such as
  OpenAI's remix, delete, list or thumbnail.

`minimax::MiniMaxSpeech`, named `minimax-speech`: MiniMax's speech synthesis
on its international API, as a provider only. A provider's base URL is
`https://api.minimax.io/v1`, its key a bearer token.

- A `POST` to `/t2a_v2`, the audio asked in hex, never as a URL. The text,
  model, voice (`voice_setting.voice_id`), speed (`voice_setting.speed`) and
  audio format (`audio_setting.format`, `mp3` unless asked) are its body;
  the kind's `sample_rate` is `audio_setting.sample_rate`; native
  `voice_setting` and `audio_setting` fields (`vol`, `pitch`) join them, and
  other native fields (`language_boost`) sit at
  the top. `pcm` and `opus` are asked at 24 kHz unless a `sample_rate` is asked (MiniMax's 32 kHz is refused for Opus). A
  request without a voice, with `instructions`, or of a format but `mp3`,
  `pcm`, `flac`, `wav` and `opus`, is refused, 400, before the call.
- `mp3`, `pcm` and `opus` are streamed: each event's hex `data.audio` is the
  next chunk of audio, and the last (`data.status: 2`), which MiniMax makes
  repeat the whole audio, is asked not to (`exclude_aggregated_audio`). `wav`
  (whose streamed header has no length) and `flac` are asked whole. The
  `extra_info` (the characters billed, the audio's length) is a native
  `{"extra_info": {..}}`. A whole answer without audio is a provider fault.
- MiniMax answers an error as a success whose `base_resp.status_code` is not
  0: it is a 400 for a parameter or voice refused (2013, 1042, 2054), 401 for
  a key (1004, 2049), 402 for a balance (1008), 429 for a limit (1002, 1039),
  else a 502.

`elevenlabs::{ElevenLabsSpeech, ElevenLabsTranscriptions}`, named
`elevenlabs-speech` and `elevenlabs-transcriptions`: ElevenLabs' speech
synthesis and recognition on its own API, as a provider only. A provider's
base URL is `https://api.elevenlabs.io/v1`, or a residency host's, its key
in `xi-api-key`.

- Speech is a `POST` of JSON to `/text-to-speech/{voice_id}/stream`, the
  voice, an ElevenLabs voice id, in the path, and the audio's format in the
  query, `output_format`. The text and the model (`model_id`) are its body,
  with the speed (`voice_settings.speed`); native `voice_settings` fields
  (`stability`) join it, and other native fields (`seed`) sit at the top.
- A speech format is `mp3` (unless asked; `mp3_44100_128`, or
  `mp3_22050_32` or `mp3_24000_48` by the `sample_rate`), `pcm` and `wav`
  (at 24 kHz unless a `sample_rate` is asked), `opus` (`opus_48000_128`),
  or one in ElevenLabs' own spelling (`mp3_44100_192`, `ulaw_8000`), sent
  as it is. A `wav` is asked whole, at `/text-to-speech/{voice_id}`, as
  ElevenLabs streams none. A request without a voice, with `instructions`,
  of another format or at a rate ElevenLabs has none at is refused, 400,
  before the call. The answer is the audio's bytes, relayed as they come.
- Recognition is a `POST` of a form to `/speech-to-text`: the model
  (`model_id`), the audio, its bytes as the `file` or its URL as the
  `source_url`, for ElevenLabs to fetch, the language (`language_code`),
  the temperature and native fields (`diarize`). A translation and a prompt
  are refused, 400, before the call.
- A transcript is the answer's `text`, its language the `language_code`,
  its length the `audio_duration_secs`, which is also the seconds billed.
  Each of its `words` that is a word is a word of the transcript, with its
  `speaker_id` and `logprob` native; where words name speakers, each run of
  one speaker's is a segment. An answer of many transcripts
  (`use_multi_channel`) is not read.
- A refusal's `detail` is the error: its `message`, and its `status` as the
  code.
