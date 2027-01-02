//! OpenAI's decisions contract, [`OpenAiDecisions`]: evidence as `input`,
//! questions and their answers as ordered lists.

use super::*;
use respan_gateway_conversation_http::fields::media_url;
use respan_gateway_http::native::Json;
use std::borrow::Cow;

const OPENAI: &str = "openai-decisions";
/// The most questions a request asks.
const MAX_QUESTIONS: usize = 400;

type Key = crate::Own<OpenAiDecisions>;

/// OpenAI's decisions contract, as Azure serves it: a client's
/// `POST` to its path (`/v1/decisions` unless [`OpenAiDecisions::serving`]
/// says another), and a provider called at `/decisions`.
///
/// A request is `{"model", "input", "questions": [..]}`: `input` the
/// evidence, a text or user messages of `input_text`, `input_image`,
/// `input_video` and `input_file` parts, decoded into the kind's `state`;
/// each question `{"type", "name", "instructions"}`, a `predicate`, a
/// `choice` of `choices` (each a string or boolean `value` and a
/// `description`), or a `score` of `levels`. A question's id is its `name`, or its position for one unnamed or named as
/// one before it, and a provider is sent each question named for its id.
/// A response is `{"model", "answers": [..], "usage"}`, an answer per
/// question, in order, echoing its name: a predicate's `probability`, a
/// choice's `choice` and `probabilities`, a score's `score` and
/// `probabilities` by level, or a `refusal`. An answer is read against the
/// question it answers, and written to a client from the client's own
/// request, so its names and levels are as it asked them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAiDecisions {
    path: Cow<'static, str>,
}

impl Default for OpenAiDecisions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl OpenAiDecisions {
    /// Its clients served at `/v1/decisions`.
    pub const DEFAULT: Self = Self {
        path: Cow::Borrowed("/v1/decisions"),
    };

    /// The format's name, `openai-decisions`.
    pub const NAME: &'static str = OPENAI;

    /// Its clients served at a path ending in `path`, as when another format
    /// has `/v1/decisions`.
    pub fn serving(path: impl Into<String>) -> Self {
        Self {
            path: Cow::Owned(path.into()),
        }
    }

    /// An answer as this contract writes it, its name and its score's
    /// labels as `question`, as a client asked it, says them.
    pub fn answer_value(answer: &Answer, question: &Value) -> Result<Value, Fault> {
        let mut v = answer.native.fields::<Key>().clone();
        v.insert("type".into(), verdict_type(&answer.verdict)?.into());
        if let Some(name) = question.get("name") {
            v.insert("name".into(), name.clone());
        }
        match &answer.verdict {
            Verdict::Noul(p) => _ = v.insert("probability".into(), (*p).into()),
            Verdict::Choice {
                choice,
                probabilities,
            } => {
                let choices = &question["choices"];
                // WARN: a choice is typed as the first option of its name, so
                // of `true` and `"true"` both asked, `"true"` is `true`.
                v.insert("choice".into(), typed(choice, None, choices));
                let by_value = in_asked_order(probabilities, choices).into_iter().map(
                    |(at, (c, p))| json!({ "value": typed(c, at, choices), "probability": p }),
                );
                v.insert("probabilities".into(), by_value.collect());
            }
            Verdict::Score {
                score,
                probabilities,
            } => {
                v.insert("score".into(), (*score).into());
                let levels = question["levels"].as_array();
                if question["type"] == "score" && probabilities.len() != levels.map_or(0, Vec::len)
                {
                    return Err(Fault::upstream(
                        "the provider's score does not match the question's level count",
                    ));
                }
                let by_level = probabilities.iter().enumerate().map(|(i, p)| {
                    let label = levels.and_then(|l| l.get(i)).map(|l| l["label"].clone());
                    json!({ "label": label.unwrap_or_default(), "value": i, "probability": p })
                });
                v.insert("probabilities".into(), by_level.collect());
            }
            _ => {}
        }
        let confidence = answer.confidence.or_else(|| match &answer.verdict {
            Verdict::Choice { probabilities, .. } => {
                Some(probabilities.iter().map(|(_, p)| *p).fold(0.0, f64::max))
            }
            Verdict::Score { probabilities, .. } => {
                Some(probabilities.iter().copied().fold(0.0, f64::max))
            }
            _ => None,
        });
        set(&mut v, "confidence", confidence);
        Ok(Value::Object(v))
    }
}

impl Format<ClientIo, Input, Output> for OpenAiDecisions {
    fn name(&self) -> &str {
        OPENAI
    }

    fn matches(&self, io: &ClientIo) -> bool {
        let request = io.request();
        request.method() == Method::POST && path_ends_with(request.uri(), &self.path)
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        serve(io, refusal, decode_request, |events, request| {
            // An answer is written as the client asked its question.
            let asked = serde_json::from_slice::<Value>(request).unwrap_or_default();
            encode_response(events, &asked["questions"])
        })
    }
}

/// Its spec's: a bearer key, over HTTP, beside its base URL.
impl Upstream for OpenAiDecisions {
    fn name(&self) -> &str {
        OPENAI
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, self.clone(), move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for OpenAiDecisions {
    fn name(&self) -> &str {
        OPENAI
    }

    /// A call: a `POST` of the whole request to `/decisions`, its answer
    /// read against the questions it sent.
    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        call(io, OPENAI, encode_request, |sent| {
            let sent = serde_json::from_slice::<Value>(sent.body()).unwrap_or_default();
            let asked = sent["questions"].as_array().cloned().unwrap_or_default();
            Box::new(Whole::new(move |raw: Bytes, out: &mut Vec<Output>| {
                decode_response(&raw, &asked, out)
            }))
        })
    }
}

/// A choice's value, a string or a boolean, as the kind's string.
fn choice_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Choice `value` as `choices` type it: as the one at `at`, else the first,
/// of its name there; a string if none is.
fn typed(value: &str, at: Option<usize>, choices: &Value) -> Value {
    let choices = choices.as_array().map(Vec::as_slice).unwrap_or_default();
    let named = |c: &&Value| choice_of(&c["value"]).is_some_and(|v| v == value);
    let at = at.and_then(|i| choices.get(i)).filter(named);
    at.or_else(|| choices.iter().find(named))
        .map_or_else(|| value.into(), |c| c["value"].clone())
}

/// `probabilities` in the order of `choices`, as this format reads them
/// back (a provider of another format may answer in its own), each with the
/// position of its choice: the first of its name not yet taken. One of no
/// choice asked keeps its place after them.
fn in_asked_order<'a>(
    probabilities: &'a [(String, f64)],
    choices: &Value,
) -> Vec<(Option<usize>, &'a (String, f64))> {
    let choices = choices.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut taken = vec![false; choices.len()];
    let mut ordered: Vec<_> = probabilities
        .iter()
        .map(|entry| {
            let at = choices.iter().enumerate().position(|(i, c)| {
                !taken[i] && choice_of(&c["value"]).is_some_and(|v| v == entry.0)
            });
            if let Some(i) = at {
                taken[i] = true;
            }
            (at, entry)
        })
        .collect();
    ordered.sort_by_key(|(at, _)| at.unwrap_or(usize::MAX));
    ordered
}

/// The type of an answer of `verdict`.
fn verdict_type(verdict: &Verdict) -> Result<&'static str, Fault> {
    Ok(match verdict {
        Verdict::Noul(_) => "predicate",
        Verdict::Choice { .. } => "choice",
        Verdict::Score { .. } => "score",
        _ => return Err(Fault::new(format!("{OPENAI} cannot write this answer"))),
    })
}

/// The ids of `questions`: each one's name, or its position for one
/// unnamed or named as one before it.
fn ids(questions: &[Value]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::with_capacity(questions.len());
    for (i, q) in questions.iter().enumerate() {
        let name = q["name"].as_str().filter(|n| !ids.iter().any(|id| id == n));
        let mut id = name.map_or_else(|| i.to_string(), str::to_owned);
        while ids.contains(&id) {
            id.push('_');
        }
        ids.push(id);
    }
    ids
}

/// Reads OpenAI decisions evidence into the kind's [`State`]: a text stays
/// [`State::Json`]; user messages of `input_text`, `input_image`, `input_video`
/// and `input_file` parts become [`State::Parts`].
fn read_input(v: Value) -> Result<State, Fault> {
    if matches!(v, Value::String(_)) {
        return Ok(State::Json(v));
    }
    let Value::Array(messages) = v else {
        let what = "must be a text or user messages of text, image, video or file parts";
        return Err(invalid("input", what));
    };
    let mut parts = Vec::new();
    for message in messages {
        if message["role"] != "user" || !message.get("type").is_none_or(|t| t == "message") {
            let what = "must be a text or user messages of text, image, video or file parts";
            return Err(invalid("input", what));
        }
        let msg_parts = match &message["content"] {
            Value::String(text) => vec![Part::Text(text.clone())],
            Value::Array(items) => items.iter().map(read_part).collect::<Result<Vec<_>, _>>()?,
            _ => {
                let what = "must be a text or user messages of text, image, video or file parts";
                return Err(invalid("input", what));
            }
        };
        if !parts.is_empty() && !msg_parts.is_empty() {
            parts.push(Part::Text("\n".into()));
        }
        parts.extend(msg_parts);
    }
    Ok(State::Parts(parts))
}

/// Reads one user message content part.
fn read_part(p: &Value) -> Result<Part, Fault> {
    match p["type"].as_str() {
        Some("input_text") => {
            let Some(text) = p["text"].as_str() else {
                return Err(invalid("input", "has an `input_text` part with no text"));
            };
            Ok(Part::Text(text.to_owned()))
        }
        Some("input_image") => {
            if p.get("file_id").is_some() {
                return Err(invalid(
                    "input",
                    "does not support `file_id` on `input_image`",
                ));
            }
            let Some(url) = p["image_url"].as_str() else {
                return Err(invalid(
                    "input",
                    "has an `input_image` part with no `image_url`",
                ));
            };
            let (mime, source) = match parse_data_url(url, "input")? {
                Some((mime, bytes)) => (mime, MediaSource::Bytes(bytes.into())),
                None => ("image/*".to_owned(), MediaSource::Url(url.to_owned())),
            };
            let mut media = Media::new(mime, source);
            media.native = Native::json::<Key>(rest_of(p, &["type", "image_url"]));
            Ok(Part::Media(media))
        }
        Some("input_video") => {
            if p.get("file_id").is_some() {
                return Err(invalid(
                    "input",
                    "does not support `file_id` on `input_video`",
                ));
            }
            let Some(url) = p["video_url"].as_str() else {
                return Err(invalid(
                    "input",
                    "has an `input_video` part with no `video_url`",
                ));
            };
            let (mime, source) = match parse_data_url(url, "input")? {
                Some((mime, bytes)) => (mime, MediaSource::Bytes(bytes.into())),
                None => ("video/*".to_owned(), MediaSource::Url(url.to_owned())),
            };
            let mut media = Media::new(mime, source);
            media.native = Native::json::<Key>(rest_of(p, &["type", "video_url"]));
            Ok(Part::Media(media))
        }
        Some("input_file") => {
            if p.get("file_id").is_some() {
                return Err(invalid(
                    "input",
                    "does not support `file_id` on `input_file`",
                ));
            }
            let (mime, source) = match (p["file_data"].as_str(), p["file_url"].as_str()) {
                (Some(file_data), None) => {
                    let Some((mime, bytes)) = parse_data_url(file_data, "input")? else {
                        return Err(invalid(
                            "input",
                            "has an `input_file` whose `file_data` is not a `data:` URL",
                        ));
                    };
                    (mime, MediaSource::Bytes(bytes.into()))
                }
                (None, Some(file_url)) => {
                    let mime = p["mime_type"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("application/octet-stream");
                    (mime.to_owned(), MediaSource::Url(file_url.to_owned()))
                }
                _ => {
                    return Err(invalid(
                        "input",
                        "has an `input_file` without `file_data` or `file_url`",
                    ));
                }
            };
            let mut media = Media::new(mime, source);
            media.name = p["filename"].as_str().map(str::to_owned);
            media.native = Native::json::<Key>(rest_of(
                p,
                &["type", "file_data", "file_url", "filename", "mime_type"],
            ));
            Ok(Part::Media(media))
        }
        _ => {
            let what = "must be a text or user messages of text, image, video or file parts";
            Err(invalid("input", what))
        }
    }
}

/// Encodes `state` as OpenAI decisions `input`: text as is, other JSON as its
/// text, and multimodal parts as one user message (refusing non-image media).
fn evidence_of(state: &State) -> Result<Value, Fault> {
    match state {
        State::Json(Value::String(text)) => Ok(Value::String(text.clone())),
        State::Json(other) => Ok(other.to_string().into()),
        State::Parts(parts) => {
            let mut content = Vec::with_capacity(parts.len());
            for part in parts {
                match part {
                    Part::Text(text) => content.push(json!({"type": "input_text", "text": text})),
                    Part::Media(media) => {
                        let is_image = media
                            .mime_type
                            .split('/')
                            .next()
                            .is_some_and(|major| major.eq_ignore_ascii_case("image"));
                        if !is_image {
                            return Err(Fault::bad_request(format!(
                                "{OPENAI} cannot take {} evidence",
                                media.mime_type
                            )));
                        }
                        let mut v = Map::new();
                        v.insert("type".into(), "input_image".into());
                        v.insert("image_url".into(), media_url(media).into());
                        merge_missing(&mut v, media.native.fields::<Key>());
                        content.push(Value::Object(v));
                    }
                    Part::Native(_) => {
                        return Err(Fault::bad_request(format!(
                            "{OPENAI} cannot take evidence of another format"
                        )));
                    }
                    _ => {
                        return Err(Fault::bad_request(format!(
                            "{OPENAI} cannot take this evidence"
                        )));
                    }
                }
            }
            Ok(json!([{"role": "user", "content": content}]))
        }
        _ => Err(Fault::bad_request(format!(
            "{OPENAI} cannot take this evidence"
        ))),
    }
}

/// A client's request.
pub(crate) fn decode_request(raw: &[u8]) -> Result<Input, Fault> {
    let Ok(Value::Object(mut map)) = serde_json::from_slice(raw) else {
        return Err(invalid("body", "must be a JSON object"));
    };
    if map.get("stream").is_some_and(|s| s != &Value::Bool(false)) {
        return Err(invalid("stream", "is not supported"));
    }
    map.remove("stream");
    let raw_input = map
        .remove("input")
        .ok_or_else(|| invalid("input", "is required"))?;
    let state = read_input(raw_input)?;
    let Some(Value::Array(asked)) = map.remove("questions") else {
        return Err(invalid("questions", "must be a list of questions"));
    };
    if asked.is_empty() || asked.len() > MAX_QUESTIONS {
        let what = format!("must hold 1 to {MAX_QUESTIONS} questions");
        return Err(invalid("questions", &what));
    }
    let questions = ids(&asked).into_iter().zip(asked);
    let questions = questions.map(|(id, q)| decode_question(id, q));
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
    let Value::Object(mut q) = v else {
        return Err(invalid("questions", "must hold objects"));
    };
    let param = |field: &str| format!("questions.{id}.{field}");
    match q.remove("name") {
        None | Some(Value::Null | Value::String(_)) => {}
        Some(_) => return Err(invalid(&param("name"), "must be a string or null")),
    }
    let instructions = q.remove("instructions").unwrap_or_default();
    if !(instructions.is_string() || instructions.is_array()) {
        return Err(invalid(&param("instructions"), "must be a text or parts"));
    }
    let ask = match q.remove("type").as_ref().and_then(Value::as_str) {
        Some("predicate") => Ask::Noul,
        Some("choice") => {
            let Some(Value::Array(choices)) = q.remove("choices") else {
                return Err(invalid(&param("choices"), "must be a list"));
            };
            let mut options = Vec::new();
            for (i, c) in choices.iter().enumerate() {
                let value = choice_of(&c["value"]).ok_or_else(|| {
                    invalid(&param("choices"), "must hold string or boolean values")
                })?;
                if choices[..i].iter().any(|d| d["value"] == c["value"]) {
                    return Err(invalid(&param("choices"), "must hold unique values"));
                }
                let about = c.get("description").filter(|d| !d.is_null()).cloned();
                if about.as_ref().is_some_and(|d| !d.is_string()) {
                    return Err(invalid(&param("choices"), "must hold text descriptions"));
                }
                options.push((value, about));
            }
            if !(2..=255).contains(&options.len()) {
                return Err(invalid(&param("choices"), "must hold 2 to 255 choices"));
            }
            // The kind's choices are strings; a boolean's type stays as this format's own.
            if choices.iter().any(|c| c["value"].is_boolean()) {
                q.insert("choices".into(), choices.into());
            }
            Ask::Choice { options }
        }
        Some("score") => match q.remove("levels") {
            Some(Value::Array(levels)) if levels.iter().all(|l| l["label"].is_string()) => {
                Ask::Score { levels }
            }
            _ => {
                return Err(invalid(
                    &param("levels"),
                    "must be a list of labeled levels",
                ));
            }
        },
        _ => {
            let what = "must be predicate, choice or score";
            return Err(invalid(&param("type"), what));
        }
    };
    let mut question = Question::new(id, ask);
    question.instructions = Some(instructions);
    question.native = Native::json::<Key>(q);
    Ok(question)
}

/// The call of `input`: its state as the evidence, as JSON text if it is
/// none, as of a client of another format; each question named for its id.
fn encode_request(input: &Input) -> Result<Map<String, Value>, Fault> {
    let state = evidence_of(&input.state)?;
    let mut questions = Vec::with_capacity(input.questions.len());
    for q in &input.questions {
        let mut v = Map::new();
        let refused = |what: &str| {
            Fault::bad_request(format!("{OPENAI} cannot ask question '{}': {what}", q.id))
        };
        match &q.ask {
            Ask::Noul => _ = v.insert("type".into(), "predicate".into()),
            Ask::Choice { options } => {
                v.insert("type".into(), "choice".into());
                let typed_as = q
                    .native
                    .fields::<Key>()
                    .clone()
                    .remove("choices")
                    .unwrap_or_default();
                let choices = options.iter().enumerate().map(|(i, (value, about))| {
                    let mut c = Map::new();
                    c.insert("value".into(), typed(value, Some(i), &typed_as));
                    let about = about.as_ref().map(|a| match a {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    });
                    set(&mut c, "description", about);
                    Value::Object(c)
                });
                v.insert("choices".into(), choices.collect());
            }
            Ask::Score { levels } => {
                v.insert("type".into(), "score".into());
                let levels = levels.iter().map(|l| match l {
                    Value::String(label) => Ok(json!({ "label": label })),
                    l if l["label"].is_string() => Ok(l.clone()),
                    _ => Err(refused("a level has no label")),
                });
                v.insert("levels".into(), levels.collect::<Result<_, _>>()?);
            }
            // WARN: openai-decisions has no form for another format's
            // question; it is dropped and goes unanswered.
            _ => continue,
        }
        v.insert("name".into(), q.id.clone().into());
        v.insert(
            "instructions".into(),
            q.instructions.clone().unwrap_or_else(|| "".into()),
        );
        merge_missing(&mut v, q.native.fields::<Key>());
        questions.push(Value::Object(v));
    }
    if questions.is_empty() && !input.questions.is_empty() {
        return Err(Fault::bad_request(format!(
            "{OPENAI} has no form for any question asked"
        )));
    }
    let mut v = Map::new();
    set(&mut v, "model", input.model.clone());
    v.insert("input".into(), state);
    v.insert("questions".into(), questions.into());
    merge_missing(&mut v, input.native.fields::<Key>());
    Ok(v)
}

/// A probability: a number from 0 to 1.
fn probability(v: &Value) -> Option<f64> {
    v.as_f64().filter(|p| (0.0..=1.0).contains(p))
}

/// The events of a provider's whole answer to the questions `asked`, each
/// answer the question's at its position, of its type or a refusal (this
/// format's own), and naming it as it was sent; another is the provider's
/// fault.
fn decode_response(raw: &[u8], asked: &[Value], out: &mut Vec<Output>) -> Result<(), Fault> {
    let bad = |what: &str| Fault::upstream(format!("the provider's {OPENAI} response {what}"));
    let v: Value = serde_json::from_slice(raw).map_err(|_| bad("is not JSON"))?;
    let answers = v["answers"]
        .as_array()
        .ok_or_else(|| bad("has no answers"))?;
    if answers.len() != asked.len() {
        return Err(bad("does not answer each question once"));
    }
    let mut start = Start::new(v["model"].as_str().map(Into::into));
    start.native = Native::json::<Key>(rest_of(&v, &["model", "answers", "usage"]));
    out.push(Output::Start(start));
    for (a, q) in answers.iter().zip(asked) {
        let id = q["name"].as_str().unwrap_or_default();
        if a["name"] != q["name"] {
            return Err(bad(&format!("answers '{id}' out of turn")));
        }
        let ty = a["type"].as_str().unwrap_or_default();
        if ty != "refusal" && q["type"] != ty {
            return Err(bad(&format!("answers '{id}' as another type")));
        }
        let unreadable = || bad(&format!("answers '{id}' unreadably"));
        let p = |v: &Value| probability(&v["probability"]).ok_or_else(unreadable);
        let entries = || a["probabilities"].as_array().ok_or_else(unreadable);
        let (verdict, taken): (_, &[&str]) = match ty {
            "refusal" => {
                out.push(Output::Native(Native::json::<Key>(a.clone())));
                continue;
            }
            "predicate" => (Verdict::Noul(p(a)?), &["probability"]),
            "choice" => {
                let values = q["choices"].as_array().into_iter().flatten();
                let values: Vec<_> = values.filter_map(|c| choice_of(&c["value"])).collect();
                let probabilities = entries()?
                    .iter()
                    .map(|e| Ok((choice_of(&e["value"]).ok_or_else(unreadable)?, p(e)?)))
                    .collect::<Result<Vec<_>, Fault>>()?;
                let choice = choice_of(&a["choice"]).filter(|c| values.contains(c));
                let in_order = probabilities.iter().map(|(v, _)| v).eq(&values);
                let choice = choice.filter(|_| in_order).ok_or_else(unreadable)?;
                let verdict = Verdict::Choice {
                    choice,
                    probabilities,
                };
                (verdict, &["choice", "probabilities"])
            }
            "score" => {
                let levels = q["levels"].as_array().map_or(0, Vec::len);
                let probabilities = entries()?.iter().map(p).collect::<Result<Vec<_>, _>>()?;
                let score = a["score"]
                    .as_f64()
                    .filter(|_| probabilities.len() == levels);
                let score = score.ok_or_else(unreadable)?;
                let verdict = Verdict::Score {
                    score,
                    probabilities,
                };
                (verdict, &["score", "probabilities"])
            }
            _ => return Err(bad(&format!("answers '{id}' as no type it has"))),
        };
        let mut answer = Answer::new(id, verdict);
        answer.confidence = match ty {
            "choice" | "score" => Some(probability(&a["confidence"]).ok_or_else(unreadable)?),
            _ => None,
        };
        let taken = [&["type", "name", "confidence"], taken].concat();
        answer.native = Native::json::<Key>(rest_of(a, &taken));
        out.push(Output::Answer(answer));
    }
    if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
        let count = |n: &Value| match n {
            Value::Null => Ok(0),
            n => n.as_u64().ok_or_else(|| bad("counts usage unreadably")),
        };
        let mut usage = Usage::new(count(&u["input_tokens"])?, count(&u["output_tokens"])?);
        usage.cached_input_tokens = count(&u["input_tokens_details"]["cached_tokens"])?;
        let written = &u["input_tokens_details"]["cache_write_tokens"];
        usage.cache_write_input_tokens = count(written)?;
        usage.reasoning_tokens = count(&u["output_tokens_details"]["reasoning_tokens"])?;
        out.push(Output::Usage(usage));
    }
    Ok(())
}

/// A whole response of `events` to a client that asked the questions
/// `asked`: an answer to each, in its order.
fn encode_response(events: &[Output], asked: &Value) -> Result<Bytes, Fault> {
    let asked = asked.as_array().map(Vec::as_slice).unwrap_or_default();
    let (mut body, mut usage) = (Map::new(), None);
    let (mut answers, mut refusals): (Vec<&Answer>, Vec<&Value>) = (Vec::new(), Vec::new());
    for event in events {
        match event {
            Output::Start(start) => {
                set(&mut body, "model", start.model.clone());
                merge_missing(&mut body, start.native.fields::<Key>());
            }
            Output::Answer(answer) => answers.push(answer),
            Output::Usage(u) => *usage.get_or_insert_with(Usage::default) += *u,
            Output::Native(n) => refusals.extend(n.value::<Key>()),
            _ => {}
        }
    }
    let mut written = Vec::with_capacity(asked.len());
    for (id, q) in ids(asked).iter().zip(asked) {
        if let Some(answer) = answers.iter().find(|a| &a.id == id) {
            let value = OpenAiDecisions::answer_value(answer, q)?;
            if value["type"] != q["type"] {
                return Err(Fault::upstream(format!(
                    "the provider answers '{id}' as another type"
                )));
            }
            written.push(value);
        } else if let Some(Value::Object(refusal)) = refusals.iter().find(|r| r["name"] == **id) {
            // A refusal names the question as it was sent, by its id.
            let mut v = refusal.clone();
            v.shift_remove("name");
            if let Some(name) = q.get("name") {
                v.insert("name".into(), name.clone());
            }
            written.push(Value::Object(v));
        } else {
            return Err(Fault::upstream(format!(
                "the provider did not answer '{id}'"
            )));
        }
    }
    body.insert("answers".into(), written.into());
    if let Some(u) = usage {
        let v = json!({
            "input_tokens": u.input_tokens,
            "input_tokens_details": {
                "cached_tokens": u.cached_input_tokens,
                "cache_write_tokens": u.cache_write_input_tokens,
            },
            "output_tokens": u.output_tokens,
            "output_tokens_details": { "reasoning_tokens": u.reasoning_tokens },
            "total_tokens": u.input_tokens + u.output_tokens,
        });
        body.insert("usage".into(), v);
    }
    to_bytes(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::FaultKind;

    fn events_of(raw: &Value, asked: &[Value]) -> Result<Vec<Output>, Fault> {
        let mut events = Vec::new();
        decode_response(raw.to_string().as_bytes(), asked, &mut events)?;
        Ok(events)
    }

    #[test]
    fn a_choice_is_answered_in_the_order_the_client_asked() {
        // An openai-decisions client asks billing, shipping, other; a provider
        // of another format answers its probabilities in its own order.
        let asked = json!({"type": "choice", "name": "dept", "instructions": "Which?",
            "choices": [{"value": "billing"}, {"value": "shipping"}, {"value": "other"}]});
        let verdict = Verdict::Choice {
            choice: "shipping".into(),
            probabilities: vec![
                ("other".into(), 0.08),
                ("billing".into(), 0.02),
                ("shipping".into(), 0.9),
            ],
        };
        let mut answer = Answer::new("dept", verdict);
        answer.confidence = Some(0.9);
        let written = OpenAiDecisions::answer_value(&answer, &asked).expect("written");
        let order: Vec<_> = written["probabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| p["value"].clone())
            .collect();
        assert_eq!(order, [json!("billing"), json!("shipping"), json!("other")]);
        // So this format's own reader takes it back.
        let reread = events_of(&json!({"answers": [written.clone()]}), &[asked]);
        assert!(reread.is_ok(), "{written}: {reread:?}");
    }

    #[test]
    fn missing_confidence_is_derived_for_choice_and_score_answers() {
        let choice = Verdict::Choice {
            choice: "yes".into(),
            probabilities: vec![("no".into(), 0.2), ("yes".into(), 0.8)],
        };
        let score = Verdict::Score {
            score: 0.7,
            probabilities: vec![0.3, 0.7],
        };
        for (verdict, asked, confidence) in [
            (
                choice,
                json!({"type": "choice", "name": "test", "choices": [{"value": "no"}, {"value": "yes"}]}),
                0.8,
            ),
            (
                score,
                json!({"type": "score", "name": "test", "levels": [{"label": "low"}, {"label": "high"}]}),
                0.7,
            ),
        ] {
            let mut answer = Answer::new("test", verdict);
            let written = OpenAiDecisions::answer_value(&answer, &asked).expect("written");
            assert_eq!(written["confidence"], confidence);
            assert!(
                events_of(&json!({"answers": [written]}), std::slice::from_ref(&asked)).is_ok()
            );

            answer.confidence = Some(0.0);
            let written = OpenAiDecisions::answer_value(&answer, &asked).expect("written");
            assert_eq!(written["confidence"], 0.0);
        }
    }

    #[test]
    fn image_media_from_another_format_is_translated_and_non_image_is_refused() {
        let img = Media::new("image/png", MediaSource::Bytes(b"hi".to_vec().into()));
        let input = Input::new(
            vec![Part::Text("look".into()), Part::Media(img)],
            vec![Question::new("q", Ask::Noul)],
        );
        let call = encode_request(&input).expect("call");
        assert_eq!(
            call["input"],
            json!([{"role": "user", "content": [
                {"type": "input_text", "text": "look"},
                {"type": "input_image", "image_url": "data:image/png;base64,aGk="},
            ]}])
        );
        for mime in ["video/mp4", "audio/wav", "application/pdf"] {
            let media = Media::new(mime, MediaSource::Bytes(b"hi".to_vec().into()));
            let input = Input::new(
                vec![Part::Media(media)],
                vec![Question::new("q", Ask::Noul)],
            );
            assert!(
                encode_request(&input).is_err_and(|f| f.is(FaultKind::Client)),
                "{mime}"
            );
        }
        // An OpenAI client sending video parts is refused by an OpenAI provider.
        for part in [
            json!({"type": "input_file", "file_data": "data:video/mp4;base64,AAAA"}),
            json!({"type": "input_video", "video_url": "data:video/mp4;base64,AAAA"}),
            json!({"type": "input_image", "image_url": "data:video/mp4;base64,AAAA"}),
        ] {
            let raw = json!({
                "model": "gpt-6-luna",
                "input": [{"role": "user", "content": [part]}],
                "questions": [{"type": "predicate", "name": "q", "instructions": "a"}],
            });
            let input = decode_request(raw.to_string().as_bytes()).expect("input");
            assert!(encode_request(&input).is_err_and(|f| f.is(FaultKind::Client)));
        }
        // A Gemini client's image translates to OpenAI; video is refused.
        let gemini_img = json!({
            "model": "gpt-6-luna",
            "input": [{"type": "image", "data": "aGk=", "mime_type": "image/png"}],
            "questions": {"q": {"type": "noul", "instructions": "a"}},
        });
        let input = gemini::decode_request(gemini_img.to_string().as_bytes()).expect("input");
        assert_eq!(
            encode_request(&input).expect("call")["input"],
            json!([{"role": "user", "content": [
                {"type": "input_image", "image_url": "data:image/png;base64,aGk="}
            ]}])
        );
        let gemini_vid = json!({
            "model": "gpt-6-luna",
            "input": [{"type": "video", "data": "AAAA", "mime_type": "video/mp4"}],
            "questions": {"q": {"type": "noul", "instructions": "a"}},
        });
        let input = gemini::decode_request(gemini_vid.to_string().as_bytes()).expect("input");
        assert!(encode_request(&input).is_err_and(|f| f.is(FaultKind::Client)));
    }

    #[test]
    fn a_question_of_another_formats_own_type_is_dropped() {
        for own in [
            json!({"type": "date", "instructions": "When?"}),
            json!({"type": "number"}),
        ] {
            let ask = Ask::Native(Native::json::<super::super::Key>(own));
            let foreign = Question::new("q", ask);
            let input = Input::new(json!("s"), vec![foreign.clone()]);
            assert!(encode_request(&input).is_err_and(|f| f.is(FaultKind::Client)));
            let kept = Question::new("p", Ask::Noul);
            let input = Input::new(json!("s"), vec![foreign, kept]);
            let sent = encode_request(&input).expect("call");
            assert_eq!(
                sent["questions"],
                json!([{"type": "predicate", "name": "p", "instructions": ""}])
            );
        }
    }

    #[test]
    fn a_request_is_read_and_written_back() {
        let raw = json!({
            "model": "deployment",
            "input": [{"role": "user", "content": [
                {"type": "input_text", "text": "hello"},
                {"type": "input_image", "image_url": "https://example.com/a.png"},
            ]}],
            "questions": [
                {"type": "predicate", "name": "damaged", "instructions": "a"},
                {"type": "choice", "name": "refund", "instructions": "b",
                 "choices": [{"value": true}, {"value": "true", "description": "the string"}]},
                {"type": "score", "name": "severity", "instructions": "c",
                 "levels": [{"label": "low"}, {"label": "high"}]},
            ],
        });
        let input = decode_request(raw.to_string().as_bytes()).expect("input");
        assert_eq!(input.questions[0].id, "damaged");
        // The kind's choices are strings; their types stay as the format's own.
        assert!(
            matches!(&input.questions[1].ask, Ask::Choice { options } if options.iter().all(|(v, _)| v == "true"))
        );
        assert_eq!(Value::Object(encode_request(&input).expect("call")), raw);
    }

    #[test]
    fn a_cross_format_score_must_match_the_number_of_asked_levels() {
        let asked = json!([
            {"type": "score", "name": "urgency", "levels": [{"label": "low"}, {"label": "high"}]}
        ]);
        for probabilities in [json!({"0": 1.0}), json!({"0": 0.1, "1": 0.2, "2": 0.7})] {
            let upstream = json!({"answers": {
                "urgency": {"type": "score", "score": 0.8, "confidence": 0.7,
                            "probabilities": probabilities}
            }});
            let mut events = Vec::new();
            super::super::decode_response(Bytes::from(upstream.to_string()), &mut events)
                .expect("provider response");
            let fault = encode_response(&events, &asked).expect_err("wrong level count");
            assert_eq!(fault.kind(), respan_gateway_core::FaultKind::Provider);
        }
    }

    #[test]
    fn a_question_unnamed_or_named_twice_is_known_by_its_position() {
        let asked = [
            json!({"name": "same"}),
            json!({"name": "same"}),
            json!({}),
            json!({"name": "2"}),
        ];
        assert_eq!(ids(&asked), ["same", "1", "2", "3"]);
        // A position another question is named for is told apart.
        assert_eq!(ids(&[json!({"name": "1"}), json!({})]), ["1", "1_"]);
    }

    #[test]
    fn a_request_of_another_format_is_asked_by_its_ids() {
        // As a client of `decisions` asks it: state as JSON, keyed questions.
        let raw = json!({
            "model": "deployment",
            "state": {"subject": "Refund"},
            "questions": {
                "tone": {"type": "choice", "criteria": {"angry": null, "calm": {"x": 1}}},
                "urgency": {"type": "score", "criteria": ["Low", {"label": "High"}]},
                "spam": {"type": "noul", "criteria": {"true": "Unsolicited"}},
            },
        });
        let input = super::super::decode_request(raw.to_string().as_bytes()).expect("input");
        let call = Value::Object(encode_request(&input).expect("call"));
        assert_eq!(
            call,
            json!({
                "model": "deployment",
                "input": "{\"subject\":\"Refund\"}",
                "questions": [
                    {"type": "choice", "choices": [{"value": "angry"}, {"value": "calm", "description": "{\"x\":1}"}],
                     "name": "tone", "instructions": ""},
                    {"type": "score", "levels": [{"label": "Low"}, {"label": "High"}],
                     "name": "urgency", "instructions": ""},
                    {"type": "predicate", "name": "spam", "instructions": ""},
                ],
            })
        );
        let answers = json!({"model": "deployment", "answers": [
            {"type": "choice", "name": "tone", "choice": "calm", "confidence": 0.7,
             "probabilities": [{"value": "angry", "probability": 0.3}, {"value": "calm", "probability": 0.7}]},
            {"type": "score", "name": "urgency", "score": 0.9, "confidence": 0.9,
             "probabilities": [{"label": "Low", "value": 0, "probability": 0.1}, {"label": "High", "value": 1, "probability": 0.9}]},
            {"type": "refusal", "name": "spam"},
        ]});
        let asked = call["questions"].as_array().cloned().unwrap_or_default();
        let events = events_of(&answers, &asked).expect("events");
        let written = super::super::encode_response(&events, &Asked::new(b"{}")).expect("body");
        let written: Value = serde_json::from_slice(&written).unwrap_or_default();
        assert_eq!(written["answers"]["tone"]["choice"], "calm");
        assert_eq!(
            written["answers"]["urgency"]["probabilities"],
            json!({"0": 0.1, "1": 0.9})
        );
        assert!(written["answers"].get("spam").is_none(), "{written}");
    }

    #[test]
    fn a_client_is_answered_by_a_provider_of_another_format() {
        let asked = json!([
            {"type": "predicate", "name": "spam", "instructions": "Is it spam?"},
            {"type": "score", "instructions": "Urgency?", "levels": [{"label": "low"}, {"label": "high"}]},
            {"type": "choice", "name": "refund", "instructions": "", "choices": [{"value": true}, {"value": false}]},
        ]);
        let raw = json!({"model": "jev-latest", "input": "Charged twice", "questions": asked});
        let input = decode_request(raw.to_string().as_bytes()).expect("input");
        let call = Value::Object(super::super::encode_request(&input).expect("call"));
        assert_eq!(
            call["questions"]["1"]["criteria"],
            json!([{"label": "low"}, {"label": "high"}])
        );
        assert_eq!(
            call["questions"]["refund"]["criteria"],
            json!({"true": null, "false": null})
        );
        let answers = json!({"model": "jev-1", "answers": {
            "spam": {"type": "noul", "noul": 0.9},
            "1": {"type": "score", "score": 1.0, "probabilities": {"0": 0.4, "1": 0.6},
                  "legend": {"0": {"label": "low"}, "1": {"label": "high"}}},
            "refund": {"type": "choice", "choice": "true", "confidence": 0.8, "probabilities": {"true": 0.8, "false": 0.2}},
        }});
        let mut events = Vec::new();
        super::super::decode_response(Bytes::from(answers.to_string()), &mut events)
            .expect("events");
        let written = encode_response(&events, &asked).expect("body");
        let written: Value = serde_json::from_slice(&written).unwrap_or_default();
        assert_eq!(
            written["answers"],
            json!([
                {"type": "predicate", "name": "spam", "probability": 0.9},
                {"type": "score", "score": 1.0, "confidence": 0.6, "probabilities": [
                    {"label": "low", "value": 0, "probability": 0.4}, {"label": "high", "value": 1, "probability": 0.6}]},
                {"type": "choice", "name": "refund", "choice": true, "confidence": 0.8, "probabilities": [
                    {"value": true, "probability": 0.8}, {"value": false, "probability": 0.2}]},
            ])
        );
    }

    #[test]
    fn a_cross_format_answer_must_match_the_question_type() {
        let asked = json!([
            {"type": "predicate", "name": "spam", "instructions": "Is it spam?"}
        ]);
        let upstream = json!({"answers": {
            "spam": {"type": "score", "score": 1.0, "confidence": 0.8,
                     "probabilities": {"0": 0.2, "1": 0.8}}
        }});
        let mut events = Vec::new();
        super::super::decode_response(Bytes::from(upstream.to_string()), &mut events)
            .expect("provider response");
        let err = encode_response(&events, &asked).expect_err("wrong answer type");
        assert!(err.to_string().contains("answers 'spam' as another type"));
    }

    #[test]
    fn a_response_is_written_as_the_client_asked() {
        let asked = json!([
            {"type": "predicate", "instructions": "a"},
            {"type": "choice", "name": "x", "instructions": "b", "choices": [{"value": true}, {"value": "true"}]},
            {"type": "score", "name": null, "instructions": "c", "levels": [{"label": "low"}, {"label": "high"}]},
        ]);
        let input = json!({"model": "m", "input": "hi", "questions": asked});
        let input = decode_request(input.to_string().as_bytes()).expect("input");
        let call = encode_request(&input).expect("call");
        let sent = call["questions"].as_array().cloned().unwrap_or_default();
        let raw = json!({"model": "m", "request_id": "r", "answers": [
            {"type": "refusal", "name": "0", "reason": "no"},
            {"type": "choice", "name": "x", "choice": true, "confidence": 0.8,
             "probabilities": [{"value": true, "probability": 0.8}, {"value": "true", "probability": 0.2}]},
            {"type": "score", "name": "2", "score": 0.8, "confidence": 0.9,
             "probabilities": [{"label": "low", "value": 0, "probability": 0.2}, {"label": "high", "value": 1, "probability": 0.8}]},
        ], "usage": {"input_tokens": 3, "output_tokens": 0, "input_tokens_details": {"cached_tokens": 1}}});
        let events = events_of(&raw, &sent).expect("events");
        let written = encode_response(&events, &asked).expect("body");
        let written: Value = serde_json::from_slice(&written).unwrap_or_default();
        assert_eq!(
            written,
            json!({"model": "m", "request_id": "r", "answers": [
                {"type": "refusal", "reason": "no"},
                {"type": "choice", "name": "x", "choice": true, "confidence": 0.8,
                 "probabilities": [{"value": true, "probability": 0.8}, {"value": "true", "probability": 0.2}]},
                {"type": "score", "name": null, "score": 0.8, "confidence": 0.9,
                 "probabilities": [{"label": "low", "value": 0, "probability": 0.2}, {"label": "high", "value": 1, "probability": 0.8}]},
            ], "usage": {"input_tokens": 3, "output_tokens": 0, "total_tokens": 3,
                 "input_tokens_details": {"cached_tokens": 1, "cache_write_tokens": 0},
                 "output_tokens_details": {"reasoning_tokens": 0}}})
        );
    }

    #[test]
    fn an_answer_out_of_turn_of_another_type_or_unreadable_is_the_providers_fault() {
        let asked = [
            json!({"type": "predicate", "name": "first"}),
            json!({"type": "predicate", "name": "second"}),
        ];
        let answer =
            |name: &str, ty: &str, p: f64| json!({"type": ty, "name": name, "probability": p});
        for answers in [
            json!([answer("first", "predicate", 0.5)]),
            json!([
                answer("second", "predicate", 0.5),
                answer("first", "predicate", 0.5)
            ]),
            json!([
                answer("first", "score", 0.5),
                answer("second", "predicate", 0.5)
            ]),
            json!([
                answer("first", "predicate", 1.5),
                answer("second", "predicate", 0.5)
            ]),
        ] {
            let refused = events_of(&json!({"model": "m", "answers": answers}), &asked);
            assert!(refused.is_err_and(|f| f.is(FaultKind::Provider)));
        }
    }

    #[test]
    fn a_request_unlike_the_contract_is_refused() {
        let refused = |raw: Value| {
            decode_request(raw.to_string().as_bytes()).is_err_and(|f| f.is(FaultKind::Client))
        };
        let predicate = json!({"type": "predicate", "instructions": "a"});
        assert!(refused(json!({"model": "m", "questions": [predicate]})));
        assert!(refused(
            json!({"model": "m", "input": "x", "questions": []})
        ));
        assert!(refused(
            json!({"model": "m", "input": "x", "stream": true, "questions": [predicate]})
        ));
        assert!(refused(
            json!({"model": "m", "input": [{"role": "user", "content": [
            {"type": "input_image", "file_id": "f"}]}], "questions": [predicate]})
        ));
        assert!(refused(
            json!({"model": "m", "input": [{"role": "user", "content": [
            {"type": "input_video", "file_id": "f"}]}], "questions": [predicate]})
        ));
        assert!(refused(
            json!({"model": "m", "input": [{"role": "user", "content": [
            {"type": "input_file", "file_id": "f"}]}], "questions": [predicate]})
        ));
        assert!(refused(
            json!({"model": "m", "input": [{"role": "user", "content": [
            {"type": "input_file", "file_data": "https://example.com/a.mp4"}]}], "questions": [predicate]})
        ));
        assert!(refused(
            json!({"model": "m", "input": [{"role": "user", "content": [
            {"type": "input_image", "image_url": "data:;base64,aGk="}]}], "questions": [predicate]})
        ));
        assert!(refused(json!({"model": "m", "input": "x", "questions": [
            {"type": "choice", "instructions": "a", "choices": [{"value": "a"}, {"value": "a"}]}]})));
        assert!(refused(json!({"model": "m", "input": "x", "questions": [
            {"type": "score", "instructions": "a", "levels": ["low"]}]})));
    }

    #[test]
    fn another_formats_fields_are_dropped() {
        let mut input = Input::new("x", vec![]);
        input.native = Native::json::<super::super::Key>(json!({"extra": true}));
        let written = encode_request(&input).expect("written");
        assert!(!written.contains_key("extra"), "{written:?}");
    }
}
