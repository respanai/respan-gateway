# Media kinds

`respan-gateway-media` is the media kinds. Each operation is a kind of its
own, an `Input` in and an `Output` out, in a module of its name. Their
formats over HTTP are
[`respan-gateway-media-http`](../../formats/media-http/README.md)'s.

| Module | Kind | `Input` | `Output` events |
| --- | --- | --- | --- |
| `image` | Image generation and edits | `prompt`, source `images` (an edit has them), `count`, `size`, `aspect_ratio`, `resolution`, `seed`, `negative_prompt`, `mask`, `output_format` | `Start`, `Image`, `Usage` |
| `segmentation` | The objects of an image or a video, each a box and a mask | `prompt`, `media` (the image or the video) | `Delta`, `Segmentation`, `Images`, `Frames` |
| `transcription` | Speech to text, or to English (`Task`) | `audio`, `task`, `language`, `prompt`, `temperature` | `Delta`, `Transcript`, `Rendered`, `Usage`, `Seconds` |
| `speech` | Text to speech | `text`, `voice`, `instructions`, `speed`, `audio_format`, `sample_rate` | `Audio` chunks, `Usage` |
| `embedding` | Embeddings of texts, images and videos | `items` (`Text`, `Parts` of texts and media, or a format's own item), `dimensions`, `input_type` (`Query`, `Document`, `Classification`, `Clustering`) | `Start`, `Embedding` vectors, `Usage`, `InputTokens` by modality |
| `rerank` | Documents ordered by relevance to a query | `query`, `documents` (`Text`, or a format's own), `top_n` | `Start`, `Ranked` (a document's `index`, its `score`, its `text` if the provider repeats it), `Usage` |
| `video` | Video generation, a job | an operation: `Create` (`model`, `prompt`, `seconds`, `size`, `aspect_ratio`, `resolution`, a `reference` image, `generate_audio`, `negative_prompt`, `seed`), `Retrieve`, `Content`, or a format's own (`Native`, on a job `id`) | `Job`, `Content` chunks, a format's own answer (`Native`, the jobs' `ids` it names) |

`size` is exact pixels, `resolution` the provider's named tier (`2K`, `720p`)
and `aspect_ratio` the shape alone (`16:9`): three fields, not one value under
three names. A format writes an explicit `aspect_ratio` or `resolution` as
given, and rebuilds none of them into a `size`; a `size` alone is read as the
shape and tier of a provider that takes only those.

Every `Input` has an optional `model`, read by `model()` and rewritten by
`set_model()`, as a router does; a video's is a `Create`'s alone. Media are the
conversation kind's `Media` (a MIME type, bytes or a URL, a name) and token
usage its `Usage`; a kind has a type of its own only where neither says it:
a `Transcript` (`text`, `language`, `duration`, `segments`, `words`), and
`Seconds` of audio a provider bills, as Whisper does, and a `Segmentation`
(its `text`, the objects as its format writes them), with the `Images` and
video `Frames` a provider bills. Every `Output` also has
`Native`, an event the kind has no form for.

What a kind has no form for stays as the format that decoded it has it, in
the `Native` of a value or an `Output::Native`, opaque to every other
format: only that format reads or writes it, and another drops it. Values are plain data: they keep nothing
of the bytes they were decoded from, and a response is always written again
from its events. A stream and a whole body decode into the same events, so
a client gets the framing it asked for whatever the provider's was.

The crate is the kinds' types alone, depending only on
`respan-gateway-core`, the conversation kind's types, `bytes` and
`serde_json`.

## Video jobs

A video is a job: created, polled until done, then downloaded, each a
request of its own, hours apart. A job's `id` is the provider's, opaque to
the gateway: a client gives it back as a path segment, and a follow-up
(`Retrieve`, `Content`, a format's own, read by `Input::job_id()`) must
reach the provider that made the job. Nothing in the request says which but
the id's spelling: OpenAI Videos' ids start `video_` (OpenAI's own API was
removed on 2026-09-24; a compatible provider's), Gemini Omni's `omni_` (and `veo_`, as it once spelled them), OpenRouter's
`gen-vid-`, Together's `together_`, EmpirioLabs AI's `empiriolabs_`, DashScope's `dashscope_`,
Z.ai's `zai_`, MiniMax's `minimax_`, Black Forest Labs' `bfl_`, Vidu's `vidu_`,
Runway's `runway_`, Meta's `meta_`.
`video::VideoJobs`, registered after the router, sends each follow-up (and
a page after one) to its job's provider by that spelling. Providers that
spell ids alike, such as two deployments of one vendor, have their ids
wrapped on the way out as `<provider>~<id>`, a `Job`'s and the `ids` of a
format's own answer, and unwrapped before the call.

Some providers serve a finished job's content only at the URLs the job
names (`Job::videos`), as Gemini Omni does: `video::LocateContent`, given those
providers' names and registered after the router, retrieves the job before
a `Content` request goes on, and sets its `url`. Content not ready is
refused, 400 `video_not_ready`; a provider that says so less plainly, as
OpenRouter does, is given to it for that alone.
