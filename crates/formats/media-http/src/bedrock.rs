//! Amazon Bedrock's InvokeModel, over HTTP: provider formats of the
//! [`embedding`](respan_gateway_media::embedding) kind,
//! [`BedrockEmbeddings`], and the [`image`](respan_gateway_media::image)
//! kind, [`BedrockImages`]. A provider's base URL is its region's runtime,
//! `https://bedrock-runtime.{region}.amazonaws.com`, its key a Bedrock API key
//! as a bearer token.

mod images;

pub use images::BedrockImages;

use percent_encoding::percent_decode_str;
use respan_gateway_conversation::Usage;
use respan_gateway_conversation_http::fields::invalid;
use respan_gateway_core::{Connection, Fault, Format, Provider};
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::header::{CONTENT_TYPE, HeaderValue};
use respan_gateway_http::http::{self, request::Parts as RequestHead};
use respan_gateway_http::path::{escape, set_path};
use respan_gateway_http::{Connect, Decoder, Encoder, ProviderIo, Upstream, Whole};
use respan_gateway_media::embedding::{Embedding, Input, InputType, Item, Output, Start};
use serde_json::{Value, json};

use crate::edge::{bind_provider, float_vector, sends};
use std::sync::{Arc, OnceLock};

const NAME: &str = "bedrock-embeddings";
/// The header Bedrock counts a call's input tokens in.
const INPUT_TOKENS: &str = "x-amzn-bedrock-input-token-count";
/// What Cohere embeds every text as if the request says none: a stored
/// document.
const SEARCH_DOCUMENT: &str = "search_document";

/// Cohere's name of an input type.
fn cohere_type(input_type: InputType) -> &'static str {
    match input_type {
        InputType::Query => "search_query",
        InputType::Classification => "classification",
        InputType::Clustering => "clustering",
        _ => SEARCH_DOCUMENT,
    }
}

/// Amazon Bedrock's InvokeModel for embeddings, `POST /model/{model}/invoke`:
/// Cohere Embed (`cohere.embed-*`) and Amazon Titan Embeddings
/// (`amazon.titan-embed-text-*`, the texts of `amazon.titan-embed-image-v1`),
/// an inference profile's id (`us.cohere.embed-v4:0`) as it is.
///
/// Cohere embeds every text in one call, as a `search_document` unless the
/// request's `input_type` says another (`query` is a `search_query`); v4
/// takes `dimensions` as `output_dimension`. Titan has no input type, so
/// one is dropped. Titan embeds one text per call,
/// so a request of several is refused; v2 and Multimodal take `dimensions`.
/// Vectors are asked for as floats. Usage is the input tokens Bedrock
/// counts: Titan's `inputTextTokenCount`, else the
/// `x-amzn-bedrock-input-token-count` header.
///
/// Token ids, parts and a `dimensions` the model takes none of are refused,
/// 400, before the call; other fields of another format, such as an end
/// user's id, are dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BedrockEmbeddings;

impl BedrockEmbeddings {
    /// The format's name, `bedrock-embeddings`.
    pub const NAME: &'static str = NAME;

    /// Whether it embeds with `model`, a model's id or an inference
    /// profile's.
    pub fn embeds(model: &str) -> bool {
        Family::of(model).is_some()
    }
}

/// A model family Bedrock embeds with, as its id says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Cohere { v4: bool },
    TitanText { v2: bool },
    TitanMultimodal,
}

impl Family {
    fn of(model: &str) -> Option<Family> {
        let has = |name: &str| model.contains(name);
        Some(match () {
            _ if has("cohere.embed-v4") => Family::Cohere { v4: true },
            _ if has("cohere.embed-") => Family::Cohere { v4: false },
            _ if has("amazon.titan-embed-image-") => Family::TitanMultimodal,
            _ if has("amazon.titan-embed-text-v2") => Family::TitanText { v2: true },
            _ if has("amazon.titan-embed-text-v1") || has("amazon.titan-embed-g1-text") => {
                Family::TitanText { v2: false }
            }
            _ => return None,
        })
    }
}

/// A bearer key, over HTTP, beside its base URL.
impl Upstream for BedrockEmbeddings {
    fn name(&self) -> &str {
        NAME
    }

    fn provider(&self, name: String, connect: Connect) -> Provider {
        Provider::new(name, *self, move |x| connect(x))
    }
}

impl Format<ProviderIo, Output, Input> for BedrockEmbeddings {
    fn name(&self) -> &str {
        NAME
    }

    fn bind(&self, io: ProviderIo) -> Result<Connection<Output, Input>, Fault> {
        // How many vectors the call asks for: one a text.
        let asked = Arc::new(OnceLock::new());
        let seen = Arc::clone(&asked);
        Ok(bind_provider(
            io,
            NAME,
            move |head, input: &Input| {
                _ = seen.set(input.items.len());
                post(head, input)
            },
            move |head, call| {
                let tokens = head.headers.get(INPUT_TOKENS).and_then(|v| v.to_str().ok());
                let tokens = tokens.and_then(|n| n.parse::<u64>().ok());
                Some(read_response(
                    model_of(call.uri()),
                    tokens,
                    asked.get().copied(),
                ))
            },
        ))
    }
}

/// The call of `input`: its model's InvokeModel, in its family's JSON.
fn post(head: &mut RequestHead, input: &Input) -> Result<Box<dyn Encoder<Input>>, Fault> {
    let model = input.model.as_deref().filter(|m| !m.is_empty());
    let model = model.ok_or_else(|| invalid("model", "is needed by Bedrock"))?;
    let family = Family::of(model).ok_or_else(|| {
        invalid(
            "model",
            "is not a Bedrock embedding model (Cohere Embed or Titan)",
        )
    })?;
    let texts = (input.items.iter())
        .map(|item| match item {
            Item::Text(text) => Ok(text.as_str()),
            _ => Err(invalid("input", "must be texts for Bedrock")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let no_dimensions = || invalid("dimensions", "is not taken by this model");
    let dimensions = input.dimensions;
    let body = match family {
        Family::Cohere { v4 } => {
            let mut v = json!({
                "texts": texts,
                "input_type": input.input_type.map_or(SEARCH_DOCUMENT, cohere_type),
                "embedding_types": ["float"],
            });
            match (dimensions, v4) {
                (None, _) => {}
                (Some(n), true) => v["output_dimension"] = n.into(),
                (Some(_), false) => return Err(no_dimensions()),
            }
            v
        }
        _ if texts.len() != 1 => {
            return Err(invalid(
                "input",
                "must be one text: Titan embeds one per call",
            ));
        }
        Family::TitanText { v2 } => match (dimensions, v2) {
            (None, _) => json!({ "inputText": texts[0] }),
            (Some(n), true) => json!({ "inputText": texts[0], "dimensions": n }),
            (Some(_), false) => return Err(no_dimensions()),
        },
        Family::TitanMultimodal => match dimensions {
            None => json!({ "inputText": texts[0] }),
            Some(n) => json!({ "inputText": texts[0],
                               "embeddingConfig": { "outputEmbeddingLength": n } }),
        },
    };
    set_path(head, &format!("/model/{}/invoke", escape(model)))?;
    let json = HeaderValue::from_static("application/json");
    head.headers.insert(CONTENT_TYPE, json);
    let body = serde_json::to_vec(&body).map_err(|e| Fault::internal(e.to_string()))?;
    Ok(sends(body.into()))
}

/// The model a call at `uri`, `/model/{model}/invoke`, is of.
fn model_of(uri: &http::Uri) -> Option<String> {
    let model = uri.path().strip_suffix("/invoke")?.rsplit('/').next()?;
    Some(percent_decode_str(model).decode_utf8_lossy().into_owned())
}

/// The decoder of an answer to a call of `model` for `asked` vectors, if
/// known, its input tokens as the header counts them.
fn read_response(
    model: Option<String>,
    tokens: Option<u64>,
    asked: Option<usize>,
) -> Box<dyn Decoder<Output>> {
    Box::new(Whole::new(move |raw: Bytes, out: &mut Vec<Output>| {
        let v: Value = serde_json::from_slice(&raw)
            .map_err(|_| Fault::upstream("Bedrock's answer is not JSON"))?;
        // Cohere's vectors by type, or bare; Titan's one.
        let embeddings = &v["embeddings"];
        let vectors: Vec<&Value> = match (&embeddings["float"], &v["embedding"]) {
            (Value::Array(all), _) => all.iter().collect(),
            (_, one @ Value::Array(_)) => vec![one],
            _ => embeddings.as_array().into_iter().flatten().collect(),
        };
        if vectors.is_empty() {
            return Err(Fault::upstream("Bedrock's answer holds no vector"));
        }
        if let Some(asked) = asked.filter(|&asked| asked != vectors.len()) {
            let held = vectors.len();
            let what = format!("Bedrock's answer holds {held} vectors for {asked} texts");
            return Err(Fault::upstream(what));
        }
        out.push(Output::Start(Start::new(model.clone())));
        let mut dimensions = None;
        for (at, vector) in vectors.into_iter().enumerate() {
            let vector = float_vector(vector)?;
            if vector.len() != *dimensions.get_or_insert(vector.len()) {
                return Err(Fault::upstream(
                    "Bedrock returned vectors of different dimensions",
                ));
            }
            out.push(Output::Embedding(Embedding::new(at as u32, vector)));
        }
        let counted = v["inputTextTokenCount"].as_u64().or(tokens);
        out.extend(counted.map(|n| Output::Usage(Usage::new(n, 0))));
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_core::{FaultKind, Native};

    fn call(
        model: &str,
        items: &[&str],
        f: impl FnOnce(&mut Input),
    ) -> Result<(String, Value), Fault> {
        let mut input = Input::new(
            items
                .iter()
                .map(|t| Item::Text((*t).into()))
                .collect::<Vec<_>>(),
        );
        input.model = Some(model.into());
        f(&mut input);
        let mut head = http::Request::new(()).into_parts().0;
        let mut encoder = post(&mut head, &input)?;
        let mut body = Vec::new();
        encoder.encode(&input, &mut body)?;
        Ok((
            head.uri.path().to_owned(),
            serde_json::from_slice(&body[0]).expect("JSON"),
        ))
    }

    #[test]
    fn cohere_embeds_every_text_in_one_call() {
        let (path, body) = call("us.cohere.embed-v4:0", &["a", "b"], |i| {
            i.dimensions = Some(256);
        })
        .expect("a call");
        assert_eq!(path, "/model/us.cohere.embed-v4%3A0/invoke");
        assert_eq!(
            body,
            json!({ "texts": ["a", "b"], "input_type": SEARCH_DOCUMENT,
                    "embedding_types": ["float"], "output_dimension": 256 })
        );
        let (_, body) = call("cohere.embed-english-v3", &["a"], |_| {}).expect("a call");
        assert_eq!(body["input_type"], SEARCH_DOCUMENT);
        let (_, body) = call("cohere.embed-english-v3", &["a"], |i| {
            i.input_type = Some(InputType::Query);
        })
        .expect("a call");
        assert_eq!(body["input_type"], "search_query");
        assert!(
            call("cohere.embed-english-v3", &["a"], |i| i.dimensions =
                Some(8))
            .is_err()
        );
    }

    #[test]
    fn titan_embeds_one_text_and_refuses_more() {
        let (_, body) = call("amazon.titan-embed-text-v2:0", &["a"], |i| {
            i.dimensions = Some(512)
        })
        .expect("a call");
        assert_eq!(body, json!({ "inputText": "a", "dimensions": 512 }));
        let (_, body) = call("amazon.titan-embed-image-v1", &["a"], |i| {
            i.dimensions = Some(384)
        })
        .expect("a call");
        assert_eq!(
            body["embeddingConfig"],
            json!({ "outputEmbeddingLength": 384 })
        );
        let refused = call("amazon.titan-embed-text-v2:0", &["a", "b"], |_| {});
        assert!(refused.is_err_and(|f| f.message().contains("one text")));
        assert!(
            call("amazon.titan-embed-text-v1", &["a"], |i| i.dimensions =
                Some(8))
            .is_err()
        );
    }

    #[test]
    fn what_bedrock_has_no_field_for_is_refused() {
        assert!(call("amazon.nova-micro-v1:0", &["a"], |_| {}).is_err());
        let parts = |i: &mut Input| i.items = vec![Item::Native(Native::new(json!([{}])))];
        assert!(call("cohere.embed-v4:0", &["a"], parts).is_err());
        let foreign = call("cohere.embed-v4:0", &["a"], |i| {
            i.native = Native::new(json!({"seed": 1}));
        });
        assert!(foreign.is_ok());
    }

    fn read(model: &str, tokens: Option<u64>, answer: Value) -> Vec<Output> {
        let mut decoder = read_response(Some(model.into()), tokens, None);
        let mut out = Vec::new();
        decoder
            .decode(answer.to_string().into(), &mut out)
            .expect("read");
        decoder.end(Ok(()), &mut out).expect("ended");
        out
    }

    #[test]
    fn an_empty_cohere_vector_is_a_provider_fault() {
        let mut decoder = read_response(Some("cohere.embed-v4:0".into()), None, Some(1));
        let mut out = Vec::new();
        let answer = json!({"embeddings":{"float":[[]]},"texts":["a"]});
        let fault = decoder
            .decode(answer.to_string().into(), &mut out)
            .and_then(|()| decoder.end(Ok(()), &mut out))
            .expect_err("empty vector");
        assert!(fault.is(FaultKind::Provider));
        assert!(fault.message().contains("non-empty array"));
    }

    #[test]
    fn inconsistent_dimensions() {
        let mut decoder = read_response(Some("cohere.embed-v4:0".into()), None, Some(2));
        let mut out = Vec::new();
        let answer = json!({"embeddings":{"float":[[1,2],[3]]},"texts":["a","b"]});
        let result = decoder
            .decode(answer.to_string().into(), &mut out)
            .and_then(|()| decoder.end(Ok(()), &mut out));
        assert!(result.is_err_and(|f| f.is(FaultKind::Provider)), "{out:?}");
    }

    #[test]
    fn an_answer_of_another_count_of_vectors_than_texts_is_refused() {
        let mut decoder = read_response(Some("cohere.embed-v4:0".into()), None, Some(2));
        let mut out = Vec::new();
        let answer = json!({ "embeddings": { "float": [[0.5]] }, "texts": ["a", "b"] });
        let read = decoder
            .decode(answer.to_string().into(), &mut out)
            .and_then(|()| decoder.end(Ok(()), &mut out));
        assert!(read.is_err_and(|f| f.message().contains("1 vectors for 2 texts")));
    }

    #[test]
    fn an_answer_is_its_vectors_and_the_tokens_bedrock_counts() {
        let cohere = read(
            "cohere.embed-v4:0",
            Some(7),
            json!({ "id": "x",
            "embeddings": { "float": [[0.5, 1.0], [2.0, 0.25]] }, "texts": ["a", "b"] }),
        );
        assert_eq!(
            cohere,
            [
                Output::Start(Start::new(Some("cohere.embed-v4:0".into()))),
                Output::Embedding(Embedding::new(0, vec![0.5, 1.0])),
                Output::Embedding(Embedding::new(1, vec![2.0, 0.25])),
                Output::Usage(Usage::new(7, 0)),
            ]
        );
        let titan = read(
            "amazon.titan-embed-text-v2:0",
            Some(9),
            json!({ "embedding": [0.5], "inputTextTokenCount": 3 }),
        );
        assert_eq!(
            titan[1..],
            [
                Output::Embedding(Embedding::new(0, vec![0.5])),
                Output::Usage(Usage::new(3, 0))
            ]
        );
        let uri: http::Uri = "/model/us.cohere.embed-v4%3A0/invoke"
            .parse()
            .expect("a path");
        assert_eq!(model_of(&uri).as_deref(), Some("us.cohere.embed-v4:0"));
    }

    #[test]
    fn json_vectors_outside_f32_range_are_refused() {
        let decode = |model: &str, answer: Value| -> Result<Vec<Output>, Fault> {
            let mut decoder = read_response(Some(model.into()), None, None);
            let mut out = Vec::new();
            decoder.decode(answer.to_string().into(), &mut out)?;
            decoder.end(Ok(()), &mut out)?;
            Ok(out)
        };
        for number in [1e100, -1e100] {
            let cohere = decode(
                "cohere.embed-v4:0",
                json!({ "embeddings": { "float": [[number]] } }),
            );
            assert!(cohere.is_err_and(|f| f.is(FaultKind::Provider)), "{number}");
            let titan = decode(
                "amazon.titan-embed-text-v2:0",
                json!({ "embedding": [number] }),
            );
            assert!(titan.is_err_and(|f| f.is(FaultKind::Provider)), "{number}");
        }
        let finite = [
            f32::MIN,
            f32::MAX,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            0.0,
        ];
        let events = decode(
            "amazon.titan-embed-text-v2:0",
            json!({ "embedding": crate::edge::floats(&finite) }),
        )
        .expect("finite vector");
        assert_eq!(
            events[1],
            Output::Embedding(Embedding::new(0, finite.to_vec()))
        );
    }
}
