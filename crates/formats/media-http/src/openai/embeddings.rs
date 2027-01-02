//! OpenAI Embeddings: `POST /embeddings` (JSON), answered whole in JSON.

use super::{
    Fields, Form, as_usage_extras, b64, bind_client, bind_provider, invalid, json_bytes,
    merge_missing, missing, post_to, rest_of, sends, sent_fields, set, take_count, take_string,
    unb64, unreadable, whole_json,
};
use crate::edge::floats;
use respan_gateway_conversation::{Media, MediaSource, Usage};
use respan_gateway_conversation_http::fields::{data_url, media_url};
use respan_gateway_core::{Connection, Fault, Format, Native, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::{self, Method, request::Parts as RequestHead};
use respan_gateway_http::path::path_ends_with;
use respan_gateway_http::{All, ClientIo, Decoder, Encoder, ProviderIo, Whole, native::Json};
use respan_gateway_http::{Connect, Upstream};
use respan_gateway_media::embedding::{
    Embedding, Input, InputType, Item, Modality, Output, Part, Parts, Start,
};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

const NAME: &str = "openai-embeddings";

type Key = crate::Own<OpenAiEmbeddings>;
const EMBEDDINGS: &str = "/embeddings";

/// OpenAI Embeddings, as OpenAI or a compatible vendor serves it: a `POST`
/// to a path ending in `/embeddings`.
///
/// The input is a text, a list of texts, a list of token ids, a list of
/// those, or a list of objects of `content`, each a list of parts (`text`,
/// `image_url`, `input_audio`, `input_video`, `input_file`), read as an
/// [`Item::Parts`] of texts and media, one vector each, and written back
/// as it was read; any other list is relayed as written. Parts of another
/// format are written as `{"content": [..]}`, or as a text if they are one.
///
/// A request's `input_type` of `query`, `document`, `classification` or
/// `clustering`, as compatible vendors take it, is the kind's; any other
/// stays native.
///
/// A usage's `prompt_tokens_details` are the input tokens of each
/// [`Modality`], as `text_tokens`, `image_tokens`, `audio_tokens`,
/// `video_tokens` and `file_tokens`. A vector is decoded from a list of
/// numbers or from base64 (little-endian `f32`s), refusing non-finite
/// components rather than writing them as JSON nulls, whichever the
/// provider answers, and written as the client's `encoding_format` asks,
/// `float` unless it says `base64`. The field is relayed to the provider
/// as the client wrote it.
///
/// An answer holds one vector for each item asked, each at its own
/// `index`, in any order; a list relayed as written gets one or more. An
/// answer with another count, an index twice or one past the inputs is a
/// provider fault: a caller would pair its vectors with the wrong inputs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenAiEmbeddings;

impl OpenAiEmbeddings {
    /// The format's name, `openai-embeddings`.
    pub const NAME: &'static str = NAME;
}

impl Format<ClientIo, Input, Output> for OpenAiEmbeddings {
    fn name(&self) -> &str {
        NAME
    }

    fn matches(&self, io: &ClientIo) -> bool {
        let request = io.request();
        request.method() == Method::POST && path_ends_with(request.uri(), EMBEDDINGS)
    }

    fn bind(&self, io: ClientIo) -> Result<Connection<Input, Output>, Fault> {
        Ok(bind_client(io, decode_request, response_encoder))
    }
}

/// Its spec's: a bearer key, over HTTP, beside its base URL.
impl Upstream for OpenAiEmbeddings {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for OpenAiEmbeddings {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        // How many vectors the call asks for, from the input it was made of.
        let owned = io.owns("provider");
        let asked = Arc::new(OnceLock::new());
        let seen = Arc::clone(&asked);
        Ok(bind_provider(
            io,
            NAME,
            move |head, input: &Input| {
                _ = seen.set(vectors_for(&input.items));
                post(head, input, owned)
            },
            move |_, _| Some(read_response(asked.get().copied().flatten())),
        ))
    }
}

/// A client's request.
fn decode_request(_: &RequestHead, form: &Form) -> Result<Input, Fault> {
    let Fields { mut map, files } = form.fields()?;
    if let Some((name, _)) = files.first() {
        return Err(invalid(name, "is not a file this endpoint takes"));
    }
    let items = map.remove("input").ok_or_else(|| missing("input"))?;
    let mut input = Input::new(read_items(&items)?);
    input.model = take_string(&mut map, "model")?;
    input.dimensions = take_count(&mut map, "dimensions")?;
    let named = map.get("input_type").and_then(Value::as_str);
    input.input_type = named.and_then(InputType::named);
    if input.input_type.is_some() {
        map.remove("input_type");
    }
    input.native = Native::json::<Key>(map);
    Ok(input)
}

/// The items of a request's `input`: its texts, or its parts
/// ([`parts_items`]), else, as token ids or another list, the format's own,
/// as it came; a list of token lists is one each.
fn read_items(v: &Value) -> Result<Vec<Item>, Fault> {
    let items = match v {
        Value::String(text) => vec![Item::Text(text.clone())],
        Value::Array(all) if all.iter().all(Value::is_string) => all
            .iter()
            .filter_map(Value::as_str)
            .map(|text| Item::Text(text.to_owned()))
            .collect(),
        Value::Array(all) if all.iter().all(Value::is_array) => all
            .iter()
            .map(|ids| Item::Native(Native::json::<Key>(ids.clone())))
            .collect(),
        Value::Array(all) => {
            parts_items(all).unwrap_or_else(|| vec![Item::Native(Native::json::<Key>(v.clone()))])
        }
        _ => return Err(invalid("input", "must be a string or an array")),
    };
    match items.is_empty() {
        true => Err(invalid("input", "must not be empty")),
        false => Ok(items),
    }
}

/// The items of a list of objects of `content`, each a list of parts, as
/// it was written. `None` if any of the list is of another form.
fn parts_items(all: &[Value]) -> Option<Vec<Item>> {
    let item = |v: &Value| {
        let list = v["content"].as_array().filter(|list| !list.is_empty())?;
        let mut item = Parts::new(list.iter().map(part).collect::<Option<Vec<_>>>()?);
        item.native = Native::json::<Key>(v.clone());
        Some(Item::Parts(item))
    };
    all.iter().map(item).collect()
}

/// A client's part: a text, or media by a `data:` URL, an `https` URL, or
/// base64 of the `format` it names. An image at a URL is of any type.
fn part(p: &Value) -> Option<Part> {
    let kind = p["type"].as_str()?;
    let (family, key) = match kind {
        "text" => return Some(Part::Text(p["text"].as_str()?.to_owned())),
        "image_url" => ("image", "url"),
        "input_audio" => ("audio", "data"),
        "input_video" => ("video", "data"),
        "input_file" => ("application", "data"),
        _ => return None,
    };
    let source = p[kind][key].as_str()?;
    let named = || Some(format!("{family}/{}", p[kind]["format"].as_str()?));
    let (mime, source) = match data_url(source).ok()? {
        Some((mime, bytes)) => (mime, MediaSource::Bytes(bytes.into())),
        None if kind == "image_url" => ("image/*".to_owned(), MediaSource::Url(source.into())),
        None if source.starts_with("https://") => (named()?, MediaSource::Url(source.into())),
        None => (named()?, MediaSource::Bytes(unb64(source)?)),
    };
    Some(Part::Media(Media::new(mime, source)))
}

/// A part of another format, as a part of its media type.
fn part_json(part: &Part) -> Result<Value, Fault> {
    let media = match part {
        Part::Text(text) => return Ok(json!({ "type": "text", "text": text })),
        Part::Media(media) => media,
        _ => return Err(Fault::bad_request("an input has a part of no form here")),
    };
    let url = media_url(media);
    let (family, format) = media.mime_type.split_once('/').unwrap_or_default();
    let kind = match family {
        "image" => return Ok(json!({ "type": "image_url", "image_url": { "url": url } })),
        "audio" => "input_audio",
        "video" => "input_video",
        _ => "input_file",
    };
    let mut data = json!({ "data": url });
    // A type of any, as a file with none has, names no format.
    if !matches!(format, "" | "*") {
        data["format"] = format.into();
    }
    Ok(json!({ "type": kind, kind: data }))
}

/// The text of an item that is one: a text, or parts of another format that
/// are one text.
fn text_of(item: &Item) -> Option<&str> {
    match item {
        Item::Text(text) => Some(text),
        Item::Parts(p) if p.native.value::<Key>().is_none() => match &p.parts[..] {
            [Part::Text(text)] => Some(text),
            _ => None,
        },
        _ => None,
    }
}

/// The call of `input`, in JSON.
fn post(
    head: &mut RequestHead,
    input: &Input,
    owned: bool,
) -> Result<Box<dyn Encoder<Input>>, Fault> {
    post_to(head, EMBEDDINGS, "application/json")?;
    Ok(sends(json_bytes(&fields(input, owned)?)?))
}

/// The fields of a call of `input`: its typed fields, then its native ones.
fn fields(input: &Input, owned: bool) -> Result<Map<String, Value>, Fault> {
    let mut v = Map::new();
    set(&mut v, "model", input.model.clone());
    v.insert("input".into(), items_json(&input.items)?);
    set(&mut v, "dimensions", input.dimensions);
    set(&mut v, "input_type", input.input_type.map(InputType::name));
    merge_missing(&mut v, &sent_fields(input.native.fields::<Key>(), owned));
    Ok(v)
}

/// The `input` of items: one as it is, several as a list of one kind; with
/// parts among them, a list of objects of `content`.
fn items_json(items: &[Item]) -> Result<Value, Fault> {
    let parts = |item: &Item| matches!(item, Item::Parts(_)) && text_of(item).is_none();
    if items.iter().any(parts) {
        let written = |item: &Item| match item {
            Item::Text(text) => Ok(json!({ "content": [{ "type": "text", "text": text }] })),
            Item::Parts(p) => match p.native.value::<Key>() {
                Some(written) => Ok(written.clone()),
                None => {
                    let parts = p.parts.iter().map(part_json);
                    Ok(json!({ "content": parts.collect::<Result<Vec<_>, _>>()? }))
                }
            },
            _ => Err(Fault::bad_request("an input cannot mix parts with tokens")),
        };
        let all = items.iter().map(written).collect::<Result<Vec<_>, _>>()?;
        return Ok(all.into());
    }
    let item = |item: &Item| match (text_of(item), item) {
        (Some(text), _) => Value::from(text),
        // WARN: another format's item has no form here; it is sent as null.
        (None, Item::Native(n)) => n.value::<Key>().cloned().unwrap_or_default(),
        (None, _) => Value::Null,
    };
    if let [only] = items {
        return Ok(item(only));
    }
    let texts = |pair: &[Item]| text_of(&pair[0]).is_some() == text_of(&pair[1]).is_some();
    match items.windows(2).all(texts) {
        true => Ok(items.iter().map(item).collect::<Vec<_>>().into()),
        false => Err(Fault::bad_request(
            "an input cannot mix texts with tokens or parts",
        )),
    }
}

/// How many vectors an answer to `items` holds: one for each, unless one
/// is a list relayed as written, which the model answers with one or more.
fn vectors_for(items: &[Item]) -> Option<usize> {
    let counted = |item: &Item| match item {
        Item::Native(n) => n
            .value::<Key>()
            .and_then(Value::as_array)
            .is_some_and(|ids| ids.iter().all(Value::is_number)),
        _ => true,
    };
    items.iter().all(counted).then_some(items.len())
}

/// The decoder of a provider's answer: one JSON body, which holds `asked`
/// vectors if that is known.
fn read_response(asked: Option<usize>) -> Box<dyn Decoder<Output>> {
    Box::new(Whole::new(move |raw: Bytes, out: &mut Vec<Output>| {
        decode_whole(raw, asked, out)
    }))
}

/// The events of a whole JSON response, which holds `asked` vectors, each
/// at its own index among them, if that is known, else at least one.
fn decode_whole(raw: Bytes, asked: Option<usize>, out: &mut Vec<Output>) -> Result<(), Fault> {
    let v = whole_json(NAME, raw, |v| v["data"].is_array())?;
    let held = v["data"].as_array().map_or(0, Vec::len);
    match asked {
        Some(asked) if asked != held => {
            let what = format!("holds a vector count of {held} for an input count of {asked}");
            return Err(unreadable(NAME, &what));
        }
        None if held == 0 => return Err(unreadable(NAME, "holds no vectors")),
        _ => {}
    }
    let mut indexes = HashSet::new();
    let mut dimensions = None;
    let mut start = Start::new(v["model"].as_str().map(Into::into));
    start.native = Native::json::<Key>(rest_of(&v, &["object", "data", "model", "usage"]));
    let mut embeddings = Vec::with_capacity(held);
    for (at, item) in v["data"].as_array().into_iter().flatten().enumerate() {
        let index = match &item["index"] {
            Value::Null => {
                u32::try_from(at).map_err(|_| unreadable(NAME, "holds too many vectors"))?
            }
            i => i
                .as_u64()
                .and_then(|i| u32::try_from(i).ok())
                .ok_or_else(|| unreadable(NAME, "holds an index that is no count"))?,
        };
        if asked.is_some_and(|asked| index as usize >= asked) {
            let what = format!("holds index {index} past the inputs");
            return Err(unreadable(NAME, &what));
        }
        if !indexes.insert(index) {
            return Err(unreadable(NAME, &format!("holds index {index} twice")));
        }
        let vector = vector_of(&item["embedding"])?;
        if vector.len() != *dimensions.get_or_insert(vector.len()) {
            return Err(unreadable(NAME, "holds vectors of different dimensions"));
        }
        let mut embedding = Embedding::new(index, vector);
        embedding.native = Native::json::<Key>(rest_of(item, &["object", "index", "embedding"]));
        embeddings.push(embedding);
    }
    out.push(Output::Start(start));
    out.extend(embeddings.into_iter().map(Output::Embedding));
    if v["usage"].is_object() {
        let count = |key: &str| match &v["usage"][key] {
            Value::Null => Ok(0),
            n => n.as_u64().ok_or_else(|| {
                Fault::upstream(format!("a usage count is not a whole number: {n}"))
            }),
        };
        out.push(Output::Usage(Usage::new(count("prompt_tokens")?, 0)));
        let mut extras = rest_of(&v["usage"], &["prompt_tokens", "total_tokens"]);
        if let Some(Value::Object(details)) = extras.get_mut(DETAILS) {
            for (name, modality) in MODALITIES {
                if let Some(n) = details.get(name).and_then(Value::as_u64) {
                    details.remove(name);
                    out.push(Output::InputTokens(modality, n));
                }
            }
            if details.is_empty() {
                extras.remove(DETAILS);
            }
        }
        out.extend(super::usage_extras::<Key>(extras).map(Output::Native));
    }
    Ok(())
}

/// A vector, as a list of numbers or as base64 of little-endian `f32`s.
fn vector_of(v: &Value) -> Result<Vec<f32>, Fault> {
    let vector: Vec<f32> = match v {
        Value::Array(numbers) => numbers
            .iter()
            .map(|n| n.as_f64().map(|n| n as f32))
            .collect::<Option<_>>()
            .ok_or_else(|| unreadable(NAME, "holds a vector of other than numbers")),
        Value::String(text) => unb64(text)
            .filter(|bytes| bytes.len() % 4 == 0)
            .map(|bytes| {
                let (floats, _) = bytes.as_chunks::<4>();
                floats.iter().map(|f| f32::from_le_bytes(*f)).collect()
            })
            .ok_or_else(|| unreadable(NAME, "holds a vector not in base64 of `f32`s")),
        _ => Err(unreadable(NAME, "holds an item with no vector")),
    }?;
    if vector.is_empty() {
        return Err(unreadable(NAME, "holds an empty vector"));
    }
    if vector.iter().any(|number| !number.is_finite()) {
        return Err(unreadable(NAME, "holds a vector with non-finite numbers"));
    }
    Ok(vector)
}

/// The encoder of a response to a client's `request`, with the vectors
/// encoded as it asked.
fn response_encoder(
    _request: &http::Request<Bytes>,
    asked: &Map<String, Value>,
    head: &mut http::response::Parts,
) -> Box<dyn Encoder<Output>> {
    super::content_type(head, "application/json");
    let base64 = asked.get("encoding_format").and_then(Value::as_str) == Some("base64");
    Box::new(All::new(move |events: &[Output]| {
        encode_whole(events, base64)
    }))
}

/// A vector as the client asked: as base64 of little-endian `f32`s, or as
/// a list of numbers.
fn vector_json(vector: &[f32], base64: bool) -> Value {
    if base64 {
        let bytes: Vec<u8> = vector.iter().flat_map(|f| f.to_le_bytes()).collect();
        return b64(&bytes).into();
    }
    floats(vector)
}

/// A usage's input tokens by modality.
const DETAILS: &str = "prompt_tokens_details";

/// The modalities a usage's `prompt_tokens_details` count, by its names.
const MODALITIES: [(&str, Modality); 5] = [
    ("text_tokens", Modality::Text),
    ("image_tokens", Modality::Image),
    ("audio_tokens", Modality::Audio),
    ("video_tokens", Modality::Video),
    ("file_tokens", Modality::Document),
];

/// A whole response of `events`.
fn encode_whole(events: &[Output], base64: bool) -> Result<Bytes, Fault> {
    let (mut start, mut data, mut usage, mut extras) = (None, Vec::new(), None, Map::new());
    let mut details = Map::new();
    for event in events {
        match event {
            Output::Start(s) => start = Some(s),
            Output::Embedding(e) => {
                let mut item = Map::new();
                item.insert("object".into(), "embedding".into());
                item.insert("index".into(), e.index.into());
                item.insert("embedding".into(), vector_json(&e.vector, base64));
                merge_missing(&mut item, e.native.fields::<Key>());
                data.push(Value::Object(item));
            }
            Output::Usage(u) => *usage.get_or_insert_with(Usage::default) += u,
            Output::InputTokens(modality, n) => {
                // A modality the details have no name for is left out.
                if let Some((name, _)) = MODALITIES.iter().find(|(_, m)| m == modality) {
                    let seen = details.get(*name).and_then(Value::as_u64).unwrap_or(0);
                    details.insert((*name).into(), seen.saturating_add(*n).into());
                }
            }
            // A body has no place for another event.
            Output::Native(n) => {
                if let Some(more) = n.value::<Key>().and_then(as_usage_extras) {
                    merge_missing(&mut extras, more);
                }
            }
            _ => {}
        }
    }
    let mut body = Map::new();
    body.insert("object".into(), "list".into());
    body.insert("data".into(), data.into());
    set(&mut body, "model", start.and_then(|s| s.model.clone()));
    if let Some(usage) = usage {
        let mut u = Map::new();
        u.insert("prompt_tokens".into(), usage.input_tokens.into());
        u.insert(
            "total_tokens".into(),
            usage
                .input_tokens
                .saturating_add(usage.output_tokens)
                .into(),
        );
        if !details.is_empty() {
            u.insert(DETAILS.into(), details.into());
        }
        merge_missing(&mut u, &extras);
        body.insert("usage".into(), u.into());
    }
    if let Some(start) = start {
        merge_missing(&mut body, start.native.fields::<Key>());
    }
    json_bytes(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::FaultKind;
    use serde_json::json;

    fn items(input: Value) -> Result<Vec<Item>, Fault> {
        read_items(&input)
    }

    fn request(body: Value) -> Input {
        let head = http::Request::post(EMBEDDINGS).body(()).unwrap_or_default();
        let (head, raw) = (head.into_parts().0, Bytes::from(body.to_string()));
        let form = Form {
            headers: &head.headers,
            raw: &raw,
            original: None,
        };
        decode_request(&head, &form).expect("a request")
    }

    #[test]
    fn a_known_input_type_is_the_kinds_and_another_stays_native() {
        let input = request(json!({"input": "a", "input_type": "query"}));
        assert_eq!(input.input_type, Some(InputType::Query));
        assert!(input.native.fields::<Key>().is_empty());
        assert_eq!(
            fields(&input, false).expect("fields")["input_type"],
            "query"
        );
        let input = request(json!({"input": "a", "input_type": "search_query"}));
        assert_eq!(input.input_type, None);
        assert_eq!(input.native.fields::<Key>()["input_type"], "search_query");
    }

    #[test]
    fn every_form_of_input_is_read_and_written_back() {
        let text = |t: &str| Item::Text(t.to_owned());
        let native = |v: &Value| vec![Item::Native(Native::json::<Key>(v.clone()))];
        let (tokens, lists) = (json!([1, 2]), json!([[1], [2, 3]]));
        let parts = json!([{"type": "image", "url": "u"}]);
        let cases = [
            (json!("a"), vec![text("a")], json!("a")),
            (json!(["a"]), vec![text("a")], json!("a")),
            (
                json!(["a", "b"]),
                vec![text("a"), text("b")],
                json!(["a", "b"]),
            ),
            (tokens.clone(), native(&tokens), tokens),
            (
                lists.clone(),
                [json!([1]), json!([2, 3])]
                    .iter()
                    .flat_map(native)
                    .collect(),
                lists,
            ),
            (parts.clone(), native(&parts), parts),
        ];
        for (asked, read, written) in cases {
            let read_back = items(asked.clone()).expect("items");
            // Its natives say what they hold as they are written back.
            assert_eq!(format!("{read_back:?}"), format!("{read:?}"), "{asked}");
            assert_eq!(items_json(&read_back).expect("input"), written);
        }
    }

    #[test]
    fn an_input_of_no_items_or_odd_ones_is_refused() {
        for asked in [json!([]), json!(7)] {
            let refused = items(asked.clone());
            assert!(refused.is_err_and(|f| f.is(FaultKind::Client)), "{asked}");
        }
        let mixed = [
            Item::Text("a".into()),
            Item::Native(Native::json::<Key>(json!([1]))),
        ];
        assert!(items_json(&mixed).is_err());
    }

    #[test]
    fn a_vector_is_read_and_written_in_either_encoding() {
        let vector = [0.1, -2.5, 1e-7, 3.0];
        let floats = vector_json(&vector, false);
        assert_eq!(floats, json!([0.1, -2.5, 1e-7, 3.0]));
        let base64 = vector_json(&vector, true);
        assert_eq!(vector_of(&floats).expect("floats"), vector);
        assert_eq!(vector_of(&base64).expect("base64"), vector);
        assert!(vector_of(&json!("AAA=")).is_err());
    }

    /// The events of `answer` to a call of `input`, as the format reads it.
    fn answered(input: Value, answer: Value) -> Result<Vec<Output>, Fault> {
        let asked = vectors_for(&items(input)?);
        let mut decoder = read_response(asked);
        let mut events = Vec::new();
        decoder.decode(Bytes::from(answer.to_string()), &mut events)?;
        decoder.end(Ok(()), &mut events)?;
        Ok(events)
    }

    #[test]
    fn empty_vectors_in_either_encoding_are_refused() {
        for embedding in [json!([]), json!("")] {
            let answer = json!({"data": [{"index": 0, "embedding": embedding}]});
            let mut out = Vec::new();
            let result = decode_whole(Bytes::from(answer.to_string()), Some(1), &mut out);
            assert!(
                result.is_err_and(|f| f.is(FaultKind::Provider)),
                "{embedding}"
            );
            assert!(out.is_empty());
        }
    }

    #[test]
    fn a_batch_with_inconsistent_vector_dimensions_is_refused() {
        let input = json!(["a", "b"]);
        for first in [false, true] {
            for second in [false, true] {
                let batch = |vector: &[f32]| {
                    json!({"data": [
                        {"index": 0, "embedding": vector_json(&[1.0, 2.0], first)},
                        {"index": 1, "embedding": vector_json(vector, second)}
                    ]})
                };
                answered(input.clone(), batch(&[3.0, 4.0])).expect("equal dimensions");
                let mut out = Vec::new();
                let result =
                    decode_whole(Bytes::from(batch(&[3.0]).to_string()), Some(2), &mut out);
                assert!(result.is_err_and(|f| f.is(FaultKind::Provider)));
                assert!(out.is_empty());
            }
        }
    }

    fn vectors(indexes: &[Value]) -> Value {
        let data: Vec<_> = indexes
            .iter()
            .map(|index| json!({"index": index, "embedding": [1.5]}))
            .collect();
        json!({"data": data})
    }

    #[test]
    fn an_answer_that_cannot_be_paired_with_its_inputs_is_refused() {
        let cases = [
            (json!(["a", "b"]), vectors(&[json!(0)])),
            (json!(["a", "b"]), vectors(&[json!(0), json!(1), json!(2)])),
            (json!("a"), vectors(&[])),
            (json!([[1], [2]]), vectors(&[json!(0), json!(0)])),
            (json!(["a", "b"]), vectors(&[json!(0), json!(2)])),
            (json!(["a", "b"]), vectors(&[json!(1), Value::Null])),
            (json!(["a"]), vectors(&[json!(-1)])),
            (json!([{"type": "image"}]), vectors(&[])),
            (json!([{"type": "image"}]), vectors(&[json!(3), json!(3)])),
        ];
        for (input, answer) in cases {
            let refused = answered(input.clone(), answer.clone());
            assert!(
                refused.is_err_and(|f| f.is(FaultKind::Provider)),
                "{input} {answer}"
            );
        }
    }

    #[test]
    fn an_answer_in_any_order_or_of_several_vectors_for_parts_is_read() {
        let indexes = |events: Vec<Output>| -> Vec<u32> {
            let embedding = |e: Output| match e {
                Output::Embedding(e) => Some(e.index),
                _ => None,
            };
            events.into_iter().filter_map(embedding).collect()
        };
        let swapped = answered(json!(["a", "b"]), vectors(&[json!(1), json!(0)]));
        assert_eq!(indexes(swapped.expect("events")), [1, 0]);
        let unindexed = answered(json!(["a", "b"]), vectors(&[Value::Null, Value::Null]));
        assert_eq!(indexes(unindexed.expect("events")), [0, 1]);
        let parts = json!([{"type": "text", "text": "a"}, {"type": "image", "url": "u"}]);
        let each = answered(parts, vectors(&[json!(0), json!(1)]));
        assert_eq!(indexes(each.expect("events")), [0, 1]);
    }

    #[test]
    fn non_finite_base64_vectors_are_refused_before_json_conversion() {
        for number in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let raw = json!({"data": [{"index": 0,
                "embedding": b64(&number.to_le_bytes())}]});
            let result = decode_whole(Bytes::from(raw.to_string()), None, &mut Vec::new());
            assert!(result.is_err_and(|f| f.is(FaultKind::Provider)), "{number}");
        }
    }

    #[test]
    fn json_vectors_outside_f32_range_are_refused() {
        for number in [1e100, -1e100] {
            let raw = json!({"data": [{"index": 0, "embedding": [number]}]});
            let result = decode_whole(Bytes::from(raw.to_string()), None, &mut Vec::new());
            assert!(result.is_err_and(|f| f.is(FaultKind::Provider)), "{number}");
        }
    }

    #[test]
    fn finite_f32_boundary_values_survive_either_encoding() {
        let vector = [
            f32::MIN,
            f32::MAX,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            0.0,
        ];
        for base64 in [false, true] {
            let raw = json!({"data": [{"index": 0,
                "embedding": vector_json(&vector, base64)}]});
            let mut events = Vec::new();
            decode_whole(Bytes::from(raw.to_string()), None, &mut events).expect("finite vector");
            let encoded = encode_whole(&events, base64).expect("JSON response");
            let response: Value = serde_json::from_slice(&encoded).expect("JSON");
            assert_eq!(
                vector_of(&response["data"][0]["embedding"]).expect("vector"),
                vector
            );
        }
    }

    #[test]
    fn a_response_is_written_with_its_usage_and_extras() {
        let raw = json!({
            "object": "list",
            "model": "m",
            "data": [{"object": "embedding", "index": 0, "embedding": [1.5], "x": 1}],
            "usage": {"prompt_tokens": 3, "total_tokens": 3, "y": {"z": 1}},
            "w": true,
        });
        let mut events = Vec::new();
        decode_whole(Bytes::from(raw.to_string()), Some(1), &mut events).expect("events");
        assert!(events.contains(&Output::Usage(Usage::new(3, 0))));
        let written = encode_whole(&events, false).expect("a body");
        let written: Value = serde_json::from_slice(&written).unwrap_or_default();
        assert_eq!(written, raw);
    }

    #[test]
    fn parts_are_read_as_media_written_back_and_counted_by_modality() {
        let asked = json!([{ "content": [
            { "type": "text", "text": "a" },
            { "type": "input_video",
              "input_video": { "data": "data:video/mp4;base64,AAAA", "format": "mp4" } },
        ] }]);
        let read = items(asked.clone()).expect("items");
        let [Item::Parts(item)] = &read[..] else {
            panic!("not one item of parts: {read:?}");
        };
        assert!(matches!(&item.parts[1], Part::Media(m) if m.mime_type == "video/mp4"));
        assert_eq!(items_json(&read).expect("input"), asked);
        let bare = json!([{ "type": "text", "text": "a" }]);
        let read = items(bare.clone()).expect("items");
        assert_eq!(items_json(&read).expect("input"), bare);
        let raw = json!({
            "object": "list",
            "data": [],
            "usage": { "prompt_tokens": 1059, "total_tokens": 1059, "prompt_tokens_details":
                { "video_tokens": 1056, "text_tokens": 3, "cached_tokens": 1 } },
        });
        let mut events = Vec::new();
        decode_whole(Bytes::from(raw.to_string()), Some(0), &mut events).expect("events");
        assert!(events.contains(&Output::InputTokens(Modality::Video, 1056)));
        let written = encode_whole(&events, false).expect("a body");
        let written: Value = serde_json::from_slice(&written).unwrap_or_default();
        assert_eq!(written, raw);
    }
}
