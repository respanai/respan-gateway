# Decision formats

`respan-gateway-decision-http` is the decision kind over HTTP.

| Format | Endpoint | Served by |
| --- | --- | --- |
| `openai-decisions` (`OpenAiDecisions`) | `POST /openai/v1/decisions` in the standalone gateway | OpenAI (`vendor = "openai"`); Azure (`vendor = "azure"`); Fireworks (`vendor = "fireworks"`); Concentrate (`vendor = "concentrate"`) |
| `gemini-decisions` (`GeminiDecisions`) | `POST /v1beta/decisions` in the standalone gateway | Gemini (`vendor = "gemini"`) |
| `decisions` (`Decisions`) | `POST /v1/decisions`, `POST /v1/systemone` | Respan (`vendor = "respan"`); TypeSafe (`vendor = "typesafe"`), Fireworks (`vendor = "fireworks"`), Morph (`vendor = "morph"`), Baseten (`vendor = "baseten"`), Concentrate (`vendor = "concentrate"`) and Subquadratic (`vendor = "subquadratic"`), at `/systemone`; EmpirioLabs AI (`vendor = "empiriolabs"`), DeepInfra (`vendor = "deepinfra"`), Perplexity (`vendor = "perplexity"`) and OpenRouter (`vendor = "openrouter"`); Prime Intellect (`vendor = "primeintellect"`), at `/evaluations` in its dialect; or any compatible base URL |

A provider is called at `/decisions`. A vendor that departs from the
contract lays its dialect over the format
(`respan_gateway_http::dialect::Dialected`), a provider format of the
spec's name: TypeSafe's, Fireworks', Morph's, Baseten's, Concentrate's and Subquadratic's
move the call to `/systemone`; Prime Intellect's asks a `noul` as a `boolean` at
`/evaluations`, and reads its `probability` and camel-cased usage back.

A request is `{"model", "state", "questions": {id: question}}`, each question
`{"type", "instructions", "criteria"}`: `noul` with criteria
`{"true", "false"}`, `choice` with `{option: description or null}`, `score`
with a list of levels. A response is `{"model", "answers": {id: answer},
"usage": {"input_tokens", "output_tokens"}}`, answered whole in JSON.

A question or an answer of another type, such as `number` or `box`, is kept
whole as the format's own and written back where it was. A format with no
form for a question of another format drops it, unanswered, and refuses,
400, only a request left with no question. A refusal is
`{"error": {"message", "type", "code"}}`, whose message TypeSafe's SDKs read.

`OpenAiDecisions`, named `openai-decisions`: OpenAI's contract, evidence as
`input` and questions and answers as ordered lists. Its clients are served at
`/v1/decisions`, or at another path (`OpenAiDecisions::serving`): the
standalone gateway serves them at `/openai/v1/decisions`, beside `decisions`.

- It reads into the kind and writes from it, so either format's client is
  served by either's provider. User message content accepts `input_text`,
  `input_image`, `input_video`, and `input_file` (`file_data` as a `data:` URL
  or `file_url` with optional `mime_type`), decoded into the kind's
  `State::Parts`. Sending to an `openai-decisions` provider only accepts
  image media and refuses video, audio, or documents with a 400 before a call.
  A question's id is its `name`, or its position for one unnamed or named as
  one before it, and a provider is sent each question named for its id.
  Evidence another format gave as JSON is sent as its JSON text; a `noul`'s
  criteria, which it has no form for, are dropped.
- An answer is read against the question at its position: one out of turn,
  of another type than the question's but a `refusal`, or unreadable is the
  provider's fault. A client is answered from its own request, so its names
  and levels' labels are as it asked them. When writing a choice or score
  answer to a client, use the highest outcome probability if confidence is
  missing. Choice and score answers read from an `openai-decisions`
  provider still require confidence.
- The kind's choices are strings: a boolean is `"true"` or `"false"`, and
  keeps its type only between this format's client and provider, or where
  the client asked it as one. A `refusal` answer is this format's own, so
  a `decisions` client gets the rest of its answers without it.
- When writing an answer from another format to an `openai-decisions`
  client, a mismatched answer type is an upstream fault.
- Azure (`vendor = "azure"`) serves it in its dialect: the key in `api-key`,
  called at `/decisions` under the configured v1 base.

`GeminiDecisions`, named `gemini-decisions`: Google's contract, evidence as
`input` and questions as a map, as `decisions` has them. Its clients are
served at `/v1beta/decisions`, and a provider is called at `/decisions` under
a base URL with the version, the key in `x-goog-api-key`.

- A question is `{"type", "instructions", "criteria"}` and an answer
  `{"type", "confidence", ..}` as `decisions` has them, but a `noul`'s
  criteria are `{"true_description", "false_description"}`, `instructions`
  are required, a score's answer has a `legend`, and `input` is a text, a
  content block or a list of blocks. A response has no `model`, and its
  `usage` is `total_input_tokens` and `total_output_tokens`, read as the
  kind's usage, beside token counts the kind has no place for, which are
  written back to a client of this format. A request Google's input filters
  block is a 400 with their reason.
- Adjacent plain text blocks are one text, the kind's `State::Json`, and an
  empty choice description is none. Media blocks (`image`, `audio`, `video`,
  or `document`) are decoded into the kind's `State::Parts` as `Part::Media`,
  so a `decisions` provider refuses media evidence with a 400 before a call,
  and an `openai-decisions` provider translates image media and refuses
  non-image media with a 400. A `decisions` client's request is called with
  its `state` as a text, JSON as its text. An `openai-decisions` client's
  `State::Parts` are written using each part's MIME major type (`image`,
  `video`, `audio`, or `document`); media without a concrete MIME type, and
  instructions that are not text, are refused, 400, before a call. A block of
  this format without one is kept as its own and written back as it came.
  A `noul`'s criteria stay with the format that read them, so they are dropped
  between formats, and a question of a type the kind has no form for is kept
  and dropped as in `decisions`.
- A client of this format is answered with a `confidence` and a score's
  `legend` that the provider gave none of, as Google defines them: the
  probability of the top outcome, and the levels as the client asked them.
