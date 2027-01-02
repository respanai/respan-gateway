//! Google's decisions contract, [`GeminiDecisions`]: evidence as `input`,
//! content blocks for media, `criteria` by question type.

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use respan_gateway_conversation_http::fields::{base64_bytes, media_type};
use respan_gateway_conversation_http::gemini::GeminiGenerate;
use respan_gateway_http::KeyIn;

const GEMINI: &str = "gemini-decisions";

type Key = crate::Own<GeminiDecisions>;

/// Google's decisions contract, as the Gemini API serves it: a client's
/// `POST` to `/v1beta/decisions`, and a provider called at `/decisions`
/// under a base URL that includes the version, with its key in
/// `x-goog-api-key`.
///
/// A request is `{"model", "input", "questions": {id: question}}`: `input`
/// a text, a content block or a list of blocks, which is the kind's `state`
/// (adjacent plain text blocks are joined into one text); each question
/// `{"type", "instructions", "criteria"}` (`instructions` a text, or text
/// blocks read as one): `noul` with optional criteria
/// `{"true_description", "false_description"}`, `choice` with `{option:
/// description}`, `score` with a list of levels. A response is `{"answers":
/// {id: answer}, "usage"}`, each answer as `decisions` has it plus a
/// `confidence`, and a score's `legend`, the levels it was asked; the usage
/// `total_input_tokens` and `total_output_tokens` beside token counts the
/// kind has no place for. A request blocked by Google's input filters is a
/// 400 with the reason.
///
/// Media blocks (`image`, `audio`, `video`, or `document`) are decoded into
/// the kind's [`State::Parts`] as [`Part::Media`] using their MIME type and
/// bytes or URI, with extra block fields kept on `media.native`. A question's
/// criteria for a `noul`, and a question or answer of a type the kind has no
/// form for, are kept and written back as `decisions` keeps them. An answer's
/// `confidence`, when a provider gives none, is the probability of its top
/// outcome, as Google defines it. Media from `openai-decisions` is written
/// using its MIME major type; media without a concrete MIME type, or question
/// instructions that are not text, are refused, 400, before any call. This
/// format's own block without one is kept and written back as it came.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeminiDecisions;

impl GeminiDecisions {
    /// The format's name, `gemini-decisions`.
    pub const NAME: &'static str = GEMINI;
    /// The path its clients are served at.
    pub const PATH: &'static str = "/v1beta/decisions";
}

impl Natives for GeminiDecisions {}

impl Format<ClientIo, Input, Output> for GeminiDecisions {
    fn name(&self) -> &str {
        GEMINI
    }

    fn matches(&self, io: &ClientIo) -> bool {
        let request = io.request();
        request.method() == Method::POST && path_ends_with(request.uri(), Self::PATH)
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        serve(io, refusal, decode_request, |events, request| {
            encode_response(events, &Asked::new(request))
        })
    }
}

/// Its spec's: the key in `x-goog-api-key`, over HTTP.
impl Upstream for GeminiDecisions {
    fn name(&self) -> &str {
        GEMINI
    }

    fn key(&self) -> KeyIn {
        KeyIn::Header("x-goog-api-key")
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for GeminiDecisions {
    fn name(&self) -> &str {
        GEMINI
    }

    /// A call: a `POST` of the whole request to `/decisions`.
    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        call(io, GEMINI, encode_request, |_| {
            Box::new(Whole::new(decode_response))
        })
    }
}

/// Google's content block type for a MIME type.
fn block_type(mime: &str) -> &'static str {
    let major = mime.split('/').next().unwrap_or_default();
    if major.eq_ignore_ascii_case("image") {
        "image"
    } else if major.eq_ignore_ascii_case("video") {
        "video"
    } else if major.eq_ignore_ascii_case("audio") {
        "audio"
    } else {
        "document"
    }
}

/// The evidence of `input` as the kind's state: plain text blocks join into
/// [`State::Json`]; media or blocks with extra fields become [`State::Parts`].
fn read_input(input: Value) -> Result<State, Fault> {
    let blocks = match input {
        Value::String(_) => return Ok(State::Json(input)),
        Value::Object(_) => vec![input],
        Value::Array(blocks) if !blocks.is_empty() => blocks,
        _ => return Err(invalid("input", "must be a text or content blocks")),
    };
    if blocks
        .iter()
        .any(|b| !b.is_object() || !b["type"].is_string())
    {
        return Err(invalid("input", "must hold blocks with a type"));
    }
    let all_plain_text = blocks.iter().all(|b| {
        b["type"].as_str() == Some("text")
            && b["text"].is_string()
            && rest_of(b, &["type", "text"]).is_empty()
    });
    if all_plain_text {
        let text: String = blocks.iter().filter_map(text_of).collect();
        return Ok(State::Json(Value::String(text)));
    }
    let mut parts = Vec::with_capacity(blocks.len());
    for block in blocks {
        let part = match block["type"].as_str() {
            Some("text") => {
                let Some(text) = block["text"].as_str() else {
                    return Err(invalid("input", "has a text block with no text"));
                };
                if rest_of(&block, &["type", "text"]).is_empty() {
                    Part::Text(text.to_owned())
                } else {
                    Part::Native(Native::json::<Key>(block))
                }
            }
            Some(declared @ ("image" | "video" | "audio" | "document")) => {
                let data = match block["data"].as_str() {
                    Some(encoded) => Some(base64_bytes(encoded).ok_or_else(|| {
                        invalid("input", "has a media block with invalid base64 data")
                    })?),
                    None => None,
                };
                let has_data = block.get("data").is_some_and(|v| !v.is_null());
                let has_uri = block.get("uri").is_some_and(|v| !v.is_null());
                let uri = block["uri"].as_str();
                let mime = block["mime_type"]
                    .as_str()
                    .filter(|m| has_concrete_mime(m) && block_type(m) == declared);
                match (mime, data, has_data, uri, has_uri) {
                    (Some(mime), Some(bytes), true, _, false) => {
                        let mut media = Media::new(mime, MediaSource::Bytes(bytes.into()));
                        media.native =
                            Native::json::<Key>(rest_of(&block, &["type", "data", "mime_type"]));
                        Part::Media(media)
                    }
                    (Some(mime), _, false, Some(uri), true) => {
                        let mut media = Media::new(mime, MediaSource::Url(uri.to_owned()));
                        media.native =
                            Native::json::<Key>(rest_of(&block, &["type", "uri", "mime_type"]));
                        Part::Media(media)
                    }
                    _ => Part::Native(Native::json::<Key>(block)),
                }
            }
            _ => Part::Native(Native::json::<Key>(block)),
        };
        parts.push(part);
    }
    Ok(State::Parts(parts))
}

/// A client's request.
pub(crate) fn decode_request(raw: &[u8]) -> Result<Input, Fault> {
    let Ok(Value::Object(mut map)) = serde_json::from_slice(raw) else {
        return Err(invalid("body", "must be a JSON object"));
    };
    let evidence = map
        .remove("input")
        .ok_or_else(|| invalid("input", "is required"))?;
    let state = read_input(evidence)?;
    let Some(Value::Object(questions)) = map.remove("questions") else {
        return Err(invalid("questions", "must be an object of questions"));
    };
    if questions.is_empty() {
        return Err(invalid("questions", "must be an object of questions"));
    }
    let questions = questions.into_iter().map(|(id, q)| decode_question(id, q));
    let mut input = Input::new(state, questions.collect::<Result<Vec<_>, _>>()?);
    input.model = match map.remove("model") {
        Some(Value::String(model)) => Some(model),
        _ => return Err(invalid("model", "must be a string")),
    };
    input.native = Native::json::<Key>(map);
    Ok(input)
}

/// Question `id`, as `v` says it.
fn decode_question(id: String, v: Value) -> Result<Question, Fault> {
    let param = format!("questions.{id}");
    let Value::Object(mut q) = v else {
        return Err(invalid(&param, "must be an object"));
    };
    let is_native =
        (q.get("type").and_then(Value::as_str)).is_some_and(|kind| !KNOWN_TYPES.contains(&kind));
    if is_native {
        let ask = Ask::Native(Native::json::<Key>(q));
        return Ok(Question::new(id, ask));
    }
    let Some(instructions) = q.remove("instructions").filter(|v| !v.is_null()) else {
        return Err(invalid(&param, "has no instructions"));
    };
    let instructions = instructions_text(instructions)
        .ok_or_else(|| invalid(&param, "has instructions that are not text"))?;
    let criteria = q.remove("criteria").unwrap_or_default();
    let ask = match q.remove("type").as_ref().and_then(Value::as_str) {
        // The kind has no form for a noul's criteria; any sent ride as the format's own.
        Some("noul") => {
            if !criteria.is_null() {
                q.insert("criteria".into(), criteria);
            }
            Ask::Noul
        }
        Some("choice") => {
            let Value::Object(options) = criteria else {
                let what = "has criteria other than an object of options";
                return Err(invalid(&param, what));
            };
            let mut asked = Vec::with_capacity(options.len());
            for (name, about) in options {
                let about = match about {
                    Value::Null => None,
                    Value::String(text) => Some(text).filter(|t| !t.is_empty()).map(Value::from),
                    _ => return Err(invalid(&param, "has an option described by no text")),
                };
                asked.push((name, about));
            }
            Ask::Choice { options: asked }
        }
        Some("score") => match criteria {
            Value::Array(levels) if levels.iter().all(Value::is_string) => Ask::Score { levels },
            _ => return Err(invalid(&param, "has criteria other than a list of levels")),
        },
        _ => return Err(invalid(&param, "has no type")),
    };
    let mut question = Question::new(id, ask);
    question.instructions = Some(instructions);
    question.native = Native::json::<Key>(q);
    Ok(question)
}

/// The text of a block, if it is a text block.
fn text_of(block: &Value) -> Option<&str> {
    (block["type"] == "text")
        .then(|| block["text"].as_str())
        .flatten()
}

/// Question instructions, a text, a text block or a list of them, as one text.
fn instructions_text(instructions: Value) -> Option<Value> {
    match &instructions {
        Value::String(_) => Some(instructions),
        Value::Object(_) => text_of(&instructions).map(Value::from),
        Value::Array(blocks) if !blocks.is_empty() => (blocks.iter().map(text_of))
            .collect::<Option<String>>()
            .map(Value::from),
        _ => None,
    }
}

/// The evidence `state` as Google's `input`: text as is, other JSON as its
/// text, and multimodal parts as content blocks (joining all-text parts).
fn evidence_of(state: &State) -> Result<Value, Fault> {
    match state {
        State::Json(Value::String(text)) => Ok(Value::String(text.clone())),
        State::Json(other) => Ok(other.to_string().into()),
        State::Parts(parts) => {
            if parts.is_empty() {
                return Err(Fault::bad_request(format!(
                    "{GEMINI} cannot take empty evidence"
                )));
            }
            if parts.iter().all(|part| matches!(part, Part::Text(_))) {
                let text: String = parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect();
                return Ok(Value::String(text));
            }
            let mut blocks = Vec::with_capacity(parts.len());
            for part in parts {
                let block = match part {
                    Part::Text(text) => json!({"type": "text", "text": text}),
                    Part::Media(media) => {
                        let mime = media_type(&media.mime_type);
                        if !has_concrete_mime(&mime) {
                            return Err(Fault::bad_request(format!(
                                "{GEMINI} takes media only with a concrete mime type"
                            )));
                        }
                        let kind = block_type(&mime);
                        let mut v = Map::new();
                        v.insert("type".into(), kind.into());
                        match &media.source {
                            MediaSource::Bytes(bytes) => {
                                v.insert("data".into(), STANDARD.encode(bytes).into());
                            }
                            MediaSource::Url(uri) => {
                                v.insert("uri".into(), uri.clone().into());
                            }
                        }
                        v.insert("mime_type".into(), mime.into());
                        merge_missing(&mut v, media.native.fields::<Key>());
                        Value::Object(v)
                    }
                    Part::Native(native) => native.value::<Key>().cloned().ok_or_else(|| {
                        Fault::bad_request(format!(
                            "{GEMINI} cannot take evidence of another format"
                        ))
                    })?,
                    _ => {
                        return Err(Fault::bad_request(format!(
                            "{GEMINI} cannot take this evidence"
                        )));
                    }
                };
                blocks.push(block);
            }
            Ok(Value::Array(blocks))
        }
        _ => Err(Fault::bad_request(format!(
            "{GEMINI} cannot take this evidence"
        ))),
    }
}

/// The call of `input`.
fn encode_request(input: &Input) -> Result<Map<String, Value>, Fault> {
    let mut questions = Map::new();
    for q in &input.questions {
        if let Ask::Native(native) = &q.ask
            && let Some(question) = native.value::<Key>()
        {
            questions.insert(q.id.clone(), question.clone());
            continue;
        }
        let refused = |what: &str| {
            Fault::bad_request(format!("{GEMINI} cannot ask question '{}': {what}", q.id))
        };
        let (kind, criteria) = match &q.ask {
            Ask::Noul => ("noul", None),
            Ask::Choice { options } => {
                let options = options.iter().map(|(name, about)| {
                    let about = match about {
                        None => String::new(),
                        Some(Value::String(text)) => text.clone(),
                        Some(other) => other.to_string(),
                    };
                    (name.clone(), Value::from(about))
                });
                ("choice", Some(Value::Object(options.collect())))
            }
            Ask::Score { levels } => {
                let levels = levels.iter().map(|l| {
                    level_text(l)
                        .cloned()
                        .ok_or_else(|| refused("a level has no text"))
                });
                ("score", Some(levels.collect::<Result<Value, _>>()?))
            }
            // WARN: Gemini has no form for another format's question; it is
            // dropped and goes unanswered.
            _ => continue,
        };
        let Some(instructions) = q.instructions.clone() else {
            return Err(refused("it has no instructions"));
        };
        let instructions = instructions_text(instructions)
            .ok_or_else(|| refused("its instructions are not text"))?;
        let mut v = Map::new();
        v.insert("type".into(), kind.into());
        v.insert("instructions".into(), instructions);
        set(&mut v, "criteria", criteria);
        merge_missing(&mut v, q.native.fields::<Key>());
        questions.insert(q.id.clone(), v.into());
    }
    if questions.is_empty() && !input.questions.is_empty() {
        return Err(Fault::bad_request(format!(
            "{GEMINI} has no form for any question asked"
        )));
    }
    let mut v = Map::new();
    set(&mut v, "model", input.model.clone());
    v.insert("input".into(), evidence_of(&input.state)?);
    v.insert("questions".into(), questions.into());
    merge_missing(&mut v, input.native.fields::<Key>());
    Ok(v)
}

/// The contract of Google's decisions: its usage keys, and no `model` written.
const WIRE: Wire = Wire {
    input_tokens: "total_input_tokens",
    output_tokens: "total_output_tokens",
    model: false,
    total_tokens: true,
};

/// The events of a provider's whole answer.
fn decode_response(raw: Bytes, out: &mut Vec<Output>) -> Result<(), Fault> {
    let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
    // Blocked input comes with no answers.
    if let Some(reason) = v["prompt_feedback"]["block_reason"].as_str() {
        let said = v["prompt_feedback"]["block_reason_message"].as_str();
        let said = said.map_or_else(|| format!("the input was blocked: {reason}"), str::to_owned);
        return Err(Fault::bad_request(said));
    }
    read_response::<Key>(&v, &WIRE, GEMINI, out)
}

/// A whole response of `events` to a client that asked the questions `asked`.
fn encode_response(events: &[Output], asked: &Asked) -> Result<Bytes, Fault> {
    write_response::<Key>(events, &WIRE, |answer| answer_value(answer, asked))
}

/// An answer as Google writes it: its `confidence` and a score's `legend`
/// as the provider gave them, else as Google defines them, from the
/// probabilities and the levels the client asked.
fn answer_value(answer: &Answer, asked: &Asked) -> Result<Map<String, Value>, Fault> {
    let mut v = encode_answer::<Key>(answer)?;
    if !v.contains_key("confidence") {
        let confidence = match &answer.verdict {
            Verdict::Noul(p) => p.max(1.0 - p),
            Verdict::Choice { probabilities, .. } => {
                (probabilities.iter().map(|(_, p)| *p)).fold(0.0, f64::max)
            }
            Verdict::Score { probabilities, .. } => {
                probabilities.iter().copied().fold(0.0, f64::max)
            }
            _ => return Ok(v),
        };
        v.insert("confidence".into(), confidence.into());
    }
    add_legend(&mut v, answer, asked);
    Ok(v)
}

/// A refusal in Google's error schema, as `generateContent` writes it.
fn refusal(fault: &Fault, request: &http::Request<Bytes>, head: &mut ResponseHead) -> Bytes {
    GeminiGenerate.refusal(fault, request, head)
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::FaultKind;

    fn request() -> Value {
        json!({
            "model": "gemini-decision-1",
            "input": "The blue mug I ordered on Monday arrived cracked on Wednesday.",
            "questions": {
                "is_damaged": {"type": "noul", "instructions": "Did the item arrive damaged?", "criteria": {"true_description": "Broken"}},
                "dept": {"type": "choice", "instructions": "Which department?", "criteria": {"billing": "Payments", "shipping": "Delivery", "other": ""}},
                "sev": {"type": "score", "instructions": "How severe?", "criteria": ["Cosmetic", "Workaround", "Blocked"]},
            },
        })
    }

    /// A body Google answered the questions of [`request`] with.
    fn response() -> Value {
        json!({
            "answers": {
                "dept": {"confidence": 0.9070535064954768, "choice": "shipping", "probabilities": {"other": 0.08460778314934696, "billing": 0.008338710355176195, "shipping": 0.9070535064954768}, "type": "choice"},
                "sev": {"confidence": 0.7043774474250762, "score": 1.5987554347262594, "probabilities": {"0": 0.10562201269881678, "1": 0.19000053987610696, "2": 0.7043774474250762}, "legend": {"2": "Blocked", "0": "Cosmetic", "1": "Workaround"}, "type": "score"},
                "is_damaged": {"confidence": 0.99, "noul": 0.99, "type": "noul"},
            },
            "usage": {"total_tokens": 199, "total_input_tokens": 199, "input_tokens_by_modality": [{"modality": "text", "tokens": 199}], "total_output_tokens": 0},
        })
    }

    #[test]
    fn a_request_and_its_response_are_written_back_as_they_came() {
        let input = decode_request(request().to_string().as_bytes()).expect("input");
        assert_eq!(
            Value::Object(encode_request(&input).expect("call")),
            request()
        );
        let mut events = Vec::new();
        decode_response(Bytes::from(response().to_string()), &mut events).expect("events");
        assert!(events.contains(&Output::Usage(Usage::new(199, 0))));
        let body = request().to_string();
        let written = encode_response(&events, &Asked::new(body.as_bytes())).expect("body");
        let written: Value = serde_json::from_slice(&written).unwrap_or_default();
        assert_eq!(written, response());
        let mut extra = response();
        extra["answers"]["is_damaged"]["extra"] = json!(1);
        let mut events = Vec::new();
        decode_response(Bytes::from(extra.to_string()), &mut events).expect("events");
        let to_gemini = encode_response(&events, &Asked::new(body.as_bytes())).expect("body");
        let to_gemini: Value = serde_json::from_slice(&to_gemini).unwrap_or_default();
        assert_eq!(to_gemini["answers"]["is_damaged"]["extra"], 1);
        let to_decisions = crate::encode_response(&events, &Asked::new(b"{}")).expect("body");
        let to_decisions: Value = serde_json::from_slice(&to_decisions).unwrap_or_default();
        assert_eq!(to_decisions["answers"]["is_damaged"].get("extra"), None);
    }

    #[test]
    fn an_answer_of_another_format_is_written_with_the_confidence_and_legend_google_defines() {
        let mut answer = Answer::new(
            "sev",
            Verdict::Score {
                score: 1.5,
                probabilities: vec![0.1, 0.2, 0.7],
            },
        );
        let body = request().to_string();
        let asked = Asked::new(body.as_bytes());
        let written = answer_value(&answer, &asked).expect("answer");
        assert_eq!(written["confidence"], 0.7);
        assert_eq!(
            written["legend"],
            json!({"0": "Cosmetic", "1": "Workaround", "2": "Blocked"})
        );
        answer.verdict = Verdict::Noul(0.03);
        assert_eq!(
            answer_value(&answer, &asked).expect("answer")["confidence"],
            0.97
        );
    }

    #[test]
    fn media_evidence_is_decoded_into_state_parts_and_round_trips() {
        let mut raw = request();
        raw["input"] = json!([
            {"type": "text", "text": "Customer photo."},
            {"type": "image", "data": "aGk=", "mime_type": "image/png", "resolution": "low"},
            {"type": "video", "data": "AAAA", "mime_type": "video/mp4"},
            {"type": "video", "uri": "https://example.com/clip.mp4", "mime_type": "video/mp4"},
            {"type": "audio", "data": "aGk=", "mime_type": "audio/wav"},
            {"type": "document", "data": "aGk=", "mime_type": "application/pdf"},
            {"type": "custom_block", "foo": "bar"},
        ]);
        let input = decode_request(raw.to_string().as_bytes()).expect("input");
        assert!(
            GeminiDecisions::fields(&input.native)
                .get("input")
                .is_none()
        );
        assert_eq!(Value::Object(encode_request(&input).expect("call")), raw);
        assert!(crate::encode_request(&input).is_err_and(|f| f.is(FaultKind::Client)));
        let mut redacted = input.clone();
        if let State::Parts(ref mut parts) = redacted.state {
            parts[0] = Part::Text("[redacted]".into());
        }
        let rewritten = encode_request(&redacted).expect("call")["input"].clone();
        assert_eq!(rewritten[0], json!({"type": "text", "text": "[redacted]"}));
        assert_eq!(rewritten[1], raw["input"][1]);
        assert_eq!(rewritten[2], raw["input"][2]);
        let texts = json!([{"type": "text", "text": "a "}, {"type": "text", "text": "b"}]);
        assert_eq!(read_input(texts).expect("text"), State::from("a b"));
        // Invalid base64 in a media block is refused.
        let mut bad = request();
        bad["input"] = json!([{"type": "video", "data": "!!!", "mime_type": "video/mp4"}]);
        assert!(decode_request(bad.to_string().as_bytes()).is_err_and(|f| f.is(FaultKind::Client)));
        // Media block with extra text-only mismatch stays native and round-trips.
        let mut mismatched = request();
        mismatched["input"] = json!([{"type": "image", "data": "aGk=", "mime_type": "video/mp4"}]);
        let input = decode_request(mismatched.to_string().as_bytes()).expect("input");
        assert!(matches!(&input.state, State::Parts(parts) if matches!(parts[0], Part::Native(_))));
        assert_eq!(
            Value::Object(encode_request(&input).expect("call")),
            mismatched
        );
    }

    #[test]
    fn openai_decisions_media_translates_by_mime_type_and_refuses_missing_mime() {
        let mut question = Question::new("q", Ask::Noul);
        question.instructions = Some(json!("i"));
        let sent_from_openai = |raw_input: Value| {
            let body = json!({
                "model": "gemini-decision-2",
                "input": raw_input,
                "questions": [{"type": "predicate", "name": "q", "instructions": "i"}],
            });
            let input = openai::decode_request(body.to_string().as_bytes())?;
            encode_request(&input).map(|v| v["input"].clone())
        };
        let user = |parts: Value| json!([{"role": "user", "content": parts}]);
        let text = json!({"type": "input_text", "text": "hi"});
        assert_eq!(
            sent_from_openai(user(json!([text]))).expect("call"),
            json!("hi")
        );
        let image = |url: &str| json!({"type": "input_image", "image_url": url});
        let video = |url: &str| json!({"type": "input_video", "video_url": url});
        let file_data = |url: &str| json!({"type": "input_file", "file_data": url});
        let file_url = |url: &str, mime: Option<&str>| {
            let mut v = json!({"type": "input_file", "file_url": url});
            if let Some(m) = mime {
                v["mime_type"] = json!(m);
            }
            v
        };
        let state = json!([
            {"role": "user", "content": "a"},
            {"role": "user", "content": [
                text,
                image("data:image/png;base64,aGk="),
                file_data("data:video/mp4;base64,AAAA"),
                video("data:video/mp4;base64,AAAA"),
                image("data:video/mp4;base64,AAAA"),
                file_data("data:application/pdf;base64,aGk="),
                file_data("data:audio/wav;base64,aGk="),
            ]}
        ]);
        assert_eq!(
            sent_from_openai(state).expect("call"),
            json!([
                {"type": "text", "text": "a"},
                {"type": "text", "text": "\n"},
                {"type": "text", "text": "hi"},
                {"type": "image", "data": "aGk=", "mime_type": "image/png"},
                {"type": "video", "data": "AAAA", "mime_type": "video/mp4"},
                {"type": "video", "data": "AAAA", "mime_type": "video/mp4"},
                {"type": "video", "data": "AAAA", "mime_type": "video/mp4"},
                {"type": "document", "data": "aGk=", "mime_type": "application/pdf"},
                {"type": "audio", "data": "aGk=", "mime_type": "audio/wav"},
            ])
        );
        for mime in ["IMAGE/JPG", "image/jpg"] {
            let state = State::Parts(vec![Part::Media(Media::new(
                mime,
                MediaSource::Bytes(Bytes::from_static(b"hi")),
            ))]);
            assert_eq!(
                evidence_of(&state).expect("call")[0]["mime_type"],
                "image/jpeg"
            );
        }
        // Remote file_url with a concrete mime_type succeeds.
        assert_eq!(
            sent_from_openai(user(json!([file_url(
                "https://example.com/a.mp4",
                Some("video/mp4")
            )])))
            .expect("call"),
            json!([{"type": "video", "uri": "https://example.com/a.mp4", "mime_type": "video/mp4"}])
        );
        // Remote URLs without concrete mime_type are refused.
        assert!(
            sent_from_openai(user(json!([image("https://example.com/a.png")])))
                .is_err_and(|f| f.is(FaultKind::Client))
        );
        assert!(
            sent_from_openai(user(json!([video("https://example.com/a.mp4")])))
                .is_err_and(|f| f.is(FaultKind::Client))
        );
        assert!(
            sent_from_openai(user(json!([file_url("https://example.com/a.mp4", None)])))
                .is_err_and(|f| f.is(FaultKind::Client))
        );
        // Malformed data: URLs are refused.
        for bad in ["data:;base64,aGk=", "data:image/png;base64,"] {
            assert!(sent_from_openai(user(json!([image(bad)]))).is_err());
            assert!(sent_from_openai(user(json!([video(bad)]))).is_err());
            assert!(sent_from_openai(user(json!([file_data(bad)]))).is_err());
        }
        // Empty user message content is refused by Gemini.
        assert!(sent_from_openai(user(json!([]))).is_err());
        // Direct JSON state stays text.
        let json_input = Input::new(json!([]), vec![question.clone()]);
        assert_eq!(
            encode_request(&json_input).expect("call")["input"],
            json!("[]")
        );
        // Non-text question instructions are refused.
        let blocks = json!([{"type": "text", "text": "Is it "}, {"type": "text", "text": "spam?"}]);
        let asking = |i: Value| json!({"state": "s", "questions": {"q": {"type": "noul", "instructions": i}}});
        let input = crate::decode_request(asking(blocks).to_string().as_bytes()).expect("input");
        let sent = encode_request(&input).map(|v| v["questions"]["q"]["instructions"].clone());
        assert_eq!(sent.expect("call"), json!("Is it spam?"));
        let img = json!([{"type": "image", "data": "aGk="}]);
        let input = crate::decode_request(asking(img).to_string().as_bytes()).expect("input");
        assert!(encode_request(&input).is_err_and(|f| f.is(FaultKind::Client)));
    }

    #[test]
    fn a_malformed_question_or_a_block_by_google_is_refused() {
        let refused = |raw: Value| {
            decode_request(raw.to_string().as_bytes()).is_err_and(|f| f.is(FaultKind::Client))
        };
        let asking = |q: Value| json!({"model": "m", "input": "s", "questions": {"q": q}});
        assert!(refused(asking(
            json!({"type": "choice", "instructions": "i", "criteria": ["a"]})
        )));
        assert!(refused(asking(
            json!({"type": "score", "instructions": "i", "criteria": {}})
        )));
        assert!(refused(asking(json!({"type": "noul"}))));
        let blocks = json!([{"type": "text", "text": "a "}, {"type": "text", "text": "b"}]);
        let asked = asking(json!({"type": "noul", "instructions": blocks}));
        let input = decode_request(asked.to_string().as_bytes()).expect("input");
        assert_eq!(input.questions[0].instructions, Some(json!("a b")));
        let image = json!([{"type": "image", "data": "aGk="}]);
        assert!(refused(asking(
            json!({"type": "noul", "instructions": image})
        )));
        assert!(refused(
            json!({"model": "m", "input": "s", "questions": {}})
        ));
        let blocked = json!({"prompt_feedback": {"block_reason": "safety"}, "answers": {}});
        let blocked = decode_response(Bytes::from(blocked.to_string()), &mut Vec::new());
        assert!(blocked.is_err_and(|f| f.is(FaultKind::Client)));
    }
}
