# Conversation formats over HTTP

`respan-gateway-conversation-http` is the
[conversation kind](../../kinds/conversation/README.md) over HTTP.

The kind's wire is HTTP: JSON requests, JSON or SSE responses. Each vendor's
format is usable on either edge, as a client format over `ClientIo` and a
provider format over `ProviderIo`, and they translate through the kind's
events.

- `Schema`: what a vendor supplies, its names and its JSON both ways
  (`decode_json`/`encode_json`, `decode_part`/`encode_part`, `encode_whole`,
  its stream encoder and its error body). Its provided methods are the HTTP
  binding on both edges, which a format's `Format` implementations call
  (`bind_client`, `bind_provider`). `decode_*`/`encode_*` convert finite
  values; `read_*`/`write_*` bind lazy event streams to a body.
- `Schema::Decoding`: a format's decoder (a `respan_gateway_http::Decoder`)
  of one streamed response into events, holding a response's start until
  its first content.
- `Schema::FRAMING`: how a streamed response is framed, server-sent events
  unless the format names the media type of a body it frames itself
  (`Framing::Own`), as Converse's AWS event stream.
- `StreamResponse(bool)`: a call extension choosing whether the provider is
  asked to stream; without it the call follows the client's request.

A provider's SSE stream ends at Chat's `[DONE]`, Responses'
`response.completed` or `response.incomplete`, Anthropic's `message_stop`
or Gemini's last response (a finish reason or a blocked prompt). The
decoder reads that event in full, including its usage, and leaves the
rest of the body unread. Chat's `finish_reason` alone leaves room for a
usage chunk.

The helpers the formats share (messages and parts, the `native` fields a
value keeps for its own format, usage totals and the faults of what cannot be
written) are private to this crate. How a provider's error body reads,
leniently, as compatible servers send it, is public, `read_provider_error`,
for the HTTP formats of other JSON kinds, such as the media kinds'.

What a format has no form for stays native to it (a `Native` only it, or
code that names it through `Schema::fields` and `Schema::with_fields`, reads), is written
only by that format, and is dropped by another, silently: what has meaning
beyond its format belongs in the kind. Media a format's reader finds and
cannot decode, such as base64 that is not, is not kept native: the request is
refused with a 400 before any provider is called. Base64 is read with or
without padding, in either alphabet, across line breaks, and a `data:` URL's
data may be percent-encoded. A message whose every part a format drops is left out. A call
to a provider of the client's own format carries the client's spec headers and
query parameters too (`Schema::CARRIED`, such as `anthropic-beta` and
`?beta=true`): the request round-trips, and no bytes of it are reused.

## OpenAI Chat Completions

`openai::OpenAiChat`: a `POST` to a path ending in `/chat/completions`; its
provider base URL includes the version, such as `https://api.openai.com/v1`.
A Chat Completions request with `n > 1` is refused before the provider
is called, including when the selected provider speaks another format.
Its end user is `user`, or else the newer `safety_identifier`, in this
format and in Responses; a call to a provider of the client's own format
names it as the client did, and a translated one as `user`.

`OpenAiChat`, named `openai-chat`, is the spec and nothing else: it reads
OpenAI's fields, and keeps what else a provider sends native, where it
appeared, so a relay in this format sends it back and a vendor's dialect
can read it (the module docs give each shape): the response's own fields in the start's
`native`, or, when a later chunk changes them, as a native
`{"response": {..}}`; a choice's and its message's or delta's as a native
`{"choices": [..]}`; usage's own as a native `{"usage": {..}}`. A vendor's
other departures from the spec are its plugins' in the
[vendors crate](../../vendors/README.md), which read these. A compatible
vendor's filter reason (`sensitive`, `content_filtered`,
`guardrail_intervened`) is a native finish whose fallback is filtered, and an
`error` on the first choice is the response's error. A response's
reasoning is read from `reasoning_content`, else `reasoning`, where
OpenAI-compatible vendors that reason say it, and written as
`reasoning_content`; a request has no field for a past turn's reasoning,
which is dropped. Media in a tool result leads the message after the
results. An answer's `content` that is
an array of `text` and `thinking` parts, as some servers send for a model
that reasons, is read as its text and reasoning, so a client gets strings;
content with any other part stays native. A part Chat has no form for
(audio but WAV or MP3, a document by URL) is dropped.

Chat tool calls can interleave. A streamed argument follows its call's
`index` or, when that is absent, its `id`, even if the entry omits the
function name. An entry with neither continues the last open call.

A block is any number unique in a response, such as a plugin's own: both
formats' encoders write blocks in the order they open.

An error body is `{"error": {"message", "type", "param", "code"}}`, its
`code` the fault's. Its `type` is the fault's `openai::ErrorType`, a hint
for the class of error (`invalid_request_error` beside
`context_length_exceeded`), else the code; `responses::OpenAiResponses`
writes the same.

## Anthropic Messages

`anthropic::AnthropicMessages`, named `anthropic-messages`: a `POST` to a
path ending in `/v1/messages`; its provider base URL leaves the version out,
such as `https://api.anthropic.com`, and `anthropic-version: 2023-06-01` is
sent if the request names none.

An inline `system` message is read as instructions at that point in the
conversation. Written back to Anthropic it stays an inline `system`
message with its fields intact; other formats apply their own placement
rules, and a non-leading `system` message translated from another format
becomes a `user` message.

Thinking is the kind's reasoning; its signature, and what else the kind has
no form for, stays native to this format. Reasoning without its signature,
which Anthropic refuses, is left out of a request. A full context window
(`model_context_window_exceeded`) or a pause after compaction (`compaction`)
is a native finish whose fallback is the token limit.

A call the gateway ran ([below](#calls-the-gateway-ran)) is an `mcp_tool_use`
block of `server_name` `respan-gateway`, then the `mcp_tool_result` that
answers it. A stream writes each whole as it ends, the call's input in its
`content_block_start` with no `input_json_delta`: an SDK without the beta
types drops those deltas of an `mcp_tool_use`, and would read `input: {}`. In a request, such a block and the
`mcp_tool_result` that answers it in the same message are read back as the
call and its result, the result a user's message after the call.

## OpenAI Responses

`responses::OpenAiResponses`, named `openai-responses`: a `POST` to a path
ending in `/responses`; its provider base URL includes the version, as
`openai-chat`'s does. It is plain HTTP, a `POST /v1/responses` answered whole
or, with `stream: true`, as named SSE events; Responses over WebSocket is
its turns, each such a `POST`, by `respan-gateway-serve`'s
`ResponsesWebSocket`.

`instructions` is a leading system message and `input` the messages after it;
an assistant's consecutive messages, function calls and reasoning items are one
assistant message, and consecutive function call outputs are one user message
of results. A response's output text, function calls and reasoning (its
summary) are the kind's blocks, and its status and `incomplete_details` the
finish. If a stream opens a text part but sends its text only in
`response.output_item.done`, the decoder reads it there. It does not repeat
text already streamed for that part. A stream is written as the documented
sequence (`response.created`,
`response.in_progress`, each item's `output_item.added`, content part, delta and
`done` events, then `response.completed` or `response.incomplete` with the
response whole), one item at a time, with the ids, `output_index`,
`content_index` and `sequence_number` the kind has no place for made when
another provider answered.

Its Conversations API (`responses::conversations`) is the format's too: its
routes (`/conversations`, a conversation, its items and an item, under any
prefix) are read as `Operation`s, and what they answer, which calls no model,
is written whole from the one output its keeper answers with (`answer`), such
as the responses plugin's; with none, the request is refused `not_found`. The
module writes a conversation's items as the API lists them, from what a client
adds, a request's messages or a response's output, and reads them back as
messages.

What the kind has no form for stays native and is dropped in translation:
`previous_response_id` and `conversation` (another provider cannot resolve
them), `store: false`, `include`, `truncation`, the rest of `reasoning`
(a summary but `auto`), `metadata`, built-in tools (file search, computer use,
MCP; a web search is the kind's, with its allowed domains
and the user's location, its other options its own, and so is the code
interpreter, its container its own: another format's is given one of
OpenAI's choosing) and the items they make (but the gateway's own calls,
[below](#calls-the-gateway-ran)), refusals, and annotations. A
relay in this format sends them back. Namespaces of function tools are
flattened to `{namespace}__{name}` for other formats and rebuilt for Responses,
returning calls of those functions with `{name, namespace}`. If names collide,
a top-level tool takes precedence, then the longest namespace. A Responses
relay keeps the original tool list in that case, so neither tool is lost.
A function tool's `strict` is the kind's,
as Chat Completions and Anthropic say it too: a tool that does not say it
keeps the Responses default, and a tool another format sent is written with
`strict: false`. So is a JSON schema's `strict`, which Chat Completions says
too. Stop sequences have no form in a
request, and log probabilities are not carried. A failed tool result, which
neither Responses nor Chat Completions can flag, is written as its output led
by `Error: `. The module docs say it all.

A call the gateway ran and its result are one `mcp_call` item, its `id` the
call's and its `server_label` `respan-gateway`, the result its `output`, or,
for a call that failed (`status: "failed"`), its `error`, an
`mcp_tool_execution_error` whose `content` is the result's text. Streamed, the item is
added `in_progress`, its arguments come as `response.mcp_call_arguments.delta`
and `.done`, then `response.mcp_call.in_progress`, and as its result ends
`response.mcp_call.completed` (or `.failed`) and the item's `done`. Such an
item in a request's input is read back as the call and its result, and a
conversation keeps its `id`, which its result names.

## Google Gemini

`gemini::GeminiGenerate`, named `gemini-generate`: a `POST` to a path
`.../models/{model}:generateContent` or `:streamGenerateContent` (SSE with
`?alt=sse`, else Gemini's JSON array of the same responses; a provider is
always asked for SSE); its provider base URL
includes the version, such as `https://generativelanguage.googleapis.com/v1beta`,
with the key in `x-goog-api-key`.

The model is in the path, not the body: a client's request names it there
(with no `models/`), and a call to a provider writes it from the input's
model. Whether to stream is the method, not a field. A request's fields are
read in either of Gemini's spellings (`systemInstruction` or
`system_instruction`); one the kind has no form for goes back to Gemini in
the spelling it came in. `contents` are
messages (`model` is the assistant), `systemInstruction` a leading system
message, `thought` parts reasoning, `inlineData` and `fileData` an image,
audio or document by MIME type, and `functionCall` and `functionResponse` the
tool call and its result. Gemini names a result by its tool, not by an id:
a call without an `id` is given one of the format's own (`gemini_call_..`),
which its result finds by name and which Gemini never sees; writing a
request, a result finds its tool by the call's id. A result's `response`
object is its text as JSON; an object written stays one, other text goes under
`output` (`error` for a failure), and images and documents are its `parts`. The
results of one turn are one content. Tool declarations take `parameters`
(OpenAPI types in upper case) or `parametersJsonSchema`, and are written as the
latter; `toolConfig` is the tool choice (`ANY` with one allowed name is a named
tool, with more an allowed set); `serviceTier` is the service tier, its
`standard` OpenAI's `default`; `generationConfig` gives the output limit,
`temperature`, `topP`, `topK`, `seed`, stop sequences and structured output
(`responseMimeType` with a schema).

What the kind has no form for stays native and is dropped in another format:
`safetySettings`, `cachedContent`, a `thinkingConfig` beyond what
[reasoning](#reasoning-and-sampling) maps, and other `generationConfig` fields, tools Google runs (but a `googleSearch`, `codeExecution` or `urlContext` without options), a `toolConfig`
beyond the choice, video parts, a part's `thoughtSignature` (Gemini 3 needs one
on a function call in the history: written for one, the first call of each turn
without one takes Google's documented placeholder). Function declarations
beside such a tool are still the kind's: another format gets them, and this
one the list as it was sent, then any function the list does not name, such
as one a plugin added.
Writing drops an end user's id, one tool call at a time and a schema's
description, and refuses a request for several candidates. A system message
after the conversation starts is a user's turn, as it is in Anthropic and
Converse.

A response's first candidate is the events: consecutive text parts one text
block, a function call a tool block (its arguments whole), `STOP` a tool use
when calls were made. Reasons that filter (`SAFETY`, `RECITATION`, `BLOCKLIST`,
..) are filtered, a blocked prompt too; others (`MALFORMED_FUNCTION_CALL`,
`OTHER`, ..) stay native, and another format writes them as a stop. Usage
counts the thoughts in the output, and the cached
tokens in the input. A stream with no `finishReason` was cut. Errors are
`{"error": {"code", "message", "status"}}`.

## Amazon Bedrock Converse

`bedrock::BedrockConverse`, named `bedrock-converse`, at the provider edge
only: a `POST` to `/model/{modelId}/converse` or `/converse-stream` at a
region's runtime, `https://bedrock-runtime.{region}.amazonaws.com`, its key a
Bedrock API key as a bearer token. The model is escaped whole into the path,
so a profile's id or an ARN is one segment. A stream is the AWS event stream
(`respan-gateway-eventstream`), not SSE; an `exception` message in it is an
upstream fault of its type. The module says how each part, option and event
maps; what Converse has no field for is dropped, or written as its nearest.
Converse refuses tool calls and results in a request without `toolConfig`, so
when a request offers no tools (none, or a tool choice of `none`), the calls
and results in its history are written as text.

## Calls the gateway ran

A call the gateway ran itself, as its tool loop does (`Block::GatewayCall`),
and its result after it (`Block::ToolResult`) are for a client to keep in its
history, not to run. A format whose section above says so writes them as a
server that runs tools is in it, of the server `respan-gateway`, and reads
them back from a request that sends them, as the conversation had them: the
call a tool call of the assistant's, and its result a user's message after
it, so a provider of any format is sent them as its own tool calls and
results. Another server's items and blocks, and a call without its result,
stay native, as before. Any other format drops both, and its client gets the
answer alone. Chat Completions and Gemini have no place for a tool's result
in a response, so they return no steps: a client that uses the gateway's
tools and keeps them in its history uses Responses or Anthropic Messages.

## Cache marks

A text part's mark that the conversation up to its end is cached
(`Content::Text::cache`) is Anthropic's `cache_control: {type: "ephemeral"}`
and the `prompt_cache_breakpoint: {mode: "explicit"}` of OpenAI's two
formats. `CacheMark::Long` is the longer lifetime of each: Anthropic's
`ttl: "1h"` and Responses' `ttl: "12h"`; Chat Completions takes no lifetime
on a part, so its mark is written without one. A mark that says more, a
lifetime spelled out that is the default (`5m`, `30m`), and a mark on a part
that is no text or on a tool stay native. Gemini and Converse mark no part
and drop it, and so does a vendor of Chat Completions that refuses the field,
in its dialect. Of the cache writes a provider then reports,
`Usage::cache_write_long_input_tokens` are those of the longer lifetime:
Anthropic's `cache_creation.ephemeral_1h_input_tokens` and Responses'
`cache_write_tokens_details.ttl_12h_tokens`, each written for the other's
client.

## Reasoning and sampling

`Input.options.reasoning` is the kind's; each format reads and
writes it as below. `top_k` is Anthropic's, Gemini's and, for a Claude, Converse's
(in `additionalModelRequestFields`); `seed` is Chat's and Gemini's (Gemini's is 32 bits, so a wider one is
dropped), and the presence and frequency penalties are Chat's (a penalty of 0,
as SDKs send by default, is none; Gemini's models refuse one, so its own stays
native). A format without one drops it. A value the kind has no form for (an unknown effort, a
`summary` of `detailed`, adaptive or dynamic thinking) stays native, goes back
to its own format unchanged, and is dropped by another.

| Kind | OpenAI Chat | Responses | Anthropic | Gemini | Bedrock |
| --- | --- | --- | --- | --- | --- |
| `effort: Off` | `reasoning_effort: "none"` | `reasoning.effort: "none"` | `thinking: {type: "disabled"}`, the least effort where refused (below) | `thinkingBudget: 0` | as Anthropic's for a Claude, else dropped |
| `effort: Minimal/Low/Medium/High` | `reasoning_effort` | `reasoning.effort` | `output_config.effort` (`low` for `Minimal`) | `thinkingLevel` | as Anthropic's for a Claude, else dropped |
| `effort: XHigh` | `reasoning_effort: "xhigh"` | `reasoning.effort` | `output_config.effort` | `thinkingLevel: "XHIGH"` | as Anthropic's for a Claude, else dropped |
| `effort: Max` | `reasoning_effort: "xhigh"` | `reasoning.effort: "max"` | `output_config.effort: "max"` | `thinkingLevel: "XHIGH"` | as Anthropic's for a Claude, else dropped |
| `budget_tokens: n` | the nearest effort (below) | the nearest effort | `thinking: {type: "enabled", budget_tokens: n}` (at least 1024), on Claude 4.6+ adaptive at the nearest effort | `thinkingBudget: n` | as Anthropic's for a Claude, else dropped |
| `summary: true` | (dropped) | `reasoning.summary: "auto"` | `thinking.display: "summarized"`, beside a budget or the request's own `thinking` | `includeThoughts: true` | as Anthropic's for a Claude |
| `summary: false` | (nothing) | (no summary) | `thinking.display: "omitted"`, likewise | `includeThoughts: false` | as Anthropic's for a Claude |

An effort and a budget do not convert exactly (see the
[kind](../../kinds/conversation/README.md)): a format that has only one
writes the nearest, by the budgets the gateway gives a Claude's efforts
(`low` 1024, `medium` 2048, `high` 4096, `xhigh` 8192, `max` 16384; a budget is at most
`high`). Asked for both at once, a format writes the one it takes, the
effort if it takes either. A Claude on Converse is written as Anthropic
writes it, in `additionalModelRequestFields`. Claude 4.6 and later think adaptively to an effort
(`thinking: {type: "adaptive"}`) and 3.7 to 4.5 to a budget, so a translated
effort is the one its model takes. Beside a budget, Anthropic drops a
temperature but 1 and a `top_p` under 0.95, and its `max_tokens` exceeds the
budget (a smaller one is raised by it); a Claude on Converse thinks to its
effort before that, and drops them beside adaptive thinking too. Claude is sent no thinking it refuses: none
beside a forced tool, and, to a budget, none beside another temperature or
`top_p`, a `top_k`, an assistant's last turn, or a tool loop's assistant turn
that does not open with its thinking. Opus and Sonnet 5.5, Fable and Mythos
refuse `disabled`: it is the least effort there. Opus 4.7, Sonnet and Haiku 5,
Fable and Mythos, and later refuse a `top_k`, a `top_p` and a temperature but
1: a client of another format sends them none. Opus and Sonnet 5.5, and Fable
and Mythos 5.1 and later, refuse to force a tool: their forced tool choice is
`auto`. Claude 4.6 has no `xhigh`: a client of another format sends it `high`.
A Messages client's own `thinking`, `tool_choice`, `max_tokens`,
`temperature`, `top_p` and `output_config.effort` (beside
`thinking: {type: "disabled"}` too) are sent as written, then fitted to the
model as above.

A client of another format sends a GPT-5 or later only what it takes, on
Chat Completions and Responses alike: the nearest effort its model has
(GPT-5 has no `none`, which is its `minimal`; GPT-5.1 and later have no
`minimal`, which is `low`; GPT-6.2 has neither; `xhigh` is GPT-5.2's and
later, and Responses' `max` GPT-5.6's), no `stop`, and, where the model
thinks, no `top_p`, penalty or temperature but 1: GPT-5 always does, and a
later one unless its effort is `none`, which GPT-5.1 to 5.4 take an unnamed
effort as. A GPT before 5.6 refuses a cache breakpoint, so its call is sent
none.

A client of another format, which can name no response, asks Responses to
store nothing (`store: false`) and for its reasoning encrypted
(`include: ["reasoning.encrypted_content"]`), whose signature the client
sends back. A GPT before GPT-5 has no reasoning and refuses the ask, so its
call is sent none: neither this one, nor one a plugin added to a Responses
client's call, before the model it is sent was chosen. An ask the client
made itself is written as it is.

Gemini's signature and thinking rules read the model name after the last
`/` in either case. For example, `google/models/Gemini-3-1-Flash` and
`gemini-3.1-flash` take the same thinking levels and call signatures.
Gemini levels are read in either case and written in upper case (the
canonical Proto3 form); a native Gemini request keeps the exact casing it
sent on round-trip. Translated requests to Gemini 1.x and 2.0 omit
`thinkingConfig`, including budgets and summary requests. Translated
requests to Gemma and Gemini 1.x/2.x omit per-part `mediaResolution`.
A client of another format sends a Gemini 3 or later the
level its model has (only Gemini 4 Neon has `XHIGH`; the others get `HIGH`),
at most five stop sequences, and
`toolConfig.includeServerSideToolInvocations` when a tool Google runs is
beside function declarations, which Gemini refuses without.

## Finish

A response that made tool calls finishes as tool use when the provider says
`stop` (as OpenAI does when `tool_choice` forces a function, and Gemini
always, and Responses when `completed`); Anthropic and Bedrock say `tool_use`
themselves.
