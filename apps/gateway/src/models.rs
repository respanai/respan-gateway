//! `GET /v1/models`: every provider's models in one OpenAI-shaped list,
//! each named as a client asks for it: as it is if routing sends that name
//! to its provider, else as `provider/model`. `GET /v1beta/models` is the
//! same list in Gemini's shape, for Gemini SDKs; a request to `/v1/models`
//! with `anthropic-version` gets Anthropic's shape.

use parking_lot::Mutex;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime};

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use respan_gateway_core::Fault;
use respan_gateway_core::futures::future::join_all;
use respan_gateway_http::http::{HeaderMap, StatusCode};
use respan_gateway_http_faults::Status;
use respan_gateway_media_http::gemini::GeminiEmbeddings;
use serde_json::{Value, json};

use crate::auth;
use crate::compose::Plan;
use crate::formats::{first_of_each_kind, kind};
use crate::requests::rfc3339;
use respan_gateway_plugin_routing::{Ask, By, Routes};
use respan_gateway_vendors::{Model, VendorProvider};

/// How long a provider may take to list its models.
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long a merged list is reused.
const FRESH: Duration = Duration::from_secs(60);

/// One provider, which lists its models.
#[derive(Debug)]
struct Listing {
    provider: String,
    /// Where its models come from.
    source: VendorProvider,
    /// A format of each kind it serves.
    kinds: Vec<(&'static str, String)>,
    /// The models the config declares of it, laid over its list's.
    declared: Vec<Model>,
}

/// Why a provider gave no list, and the status it answered with, if any.
struct Refusal {
    status: Option<u16>,
    why: String,
}

/// How a provider answered a call made with its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    Reachable,
    /// It refused the key, answering with this status.
    Unauthorized(u16),
    /// It did not answer, or not with a list; why.
    Unreachable(String),
}

/// A provider's [`Reach`] and how long it took to answer.
#[derive(Debug, Clone)]
pub struct Probe {
    pub provider: String,
    pub reach: Reach,
    pub took: Duration,
}

#[derive(Debug)]
pub struct Models {
    listings: Vec<Listing>,
    routes: Arc<Routes>,
    gemini_embeddings: bool,
    cached: Mutex<Option<(Instant, Value)>>,
    /// Whether every provider has answered its first listing, or failed to.
    listed: tokio::sync::watch::Sender<bool>,
}

impl Models {
    pub fn new(plan: &Plan) -> Self {
        let listings = plan.upstreams.iter().map(|u| Listing {
            provider: u.name.clone(),
            source: u.provider.clone(),
            kinds: first_of_each_kind(u.entries.iter().map(|e| (e.kind, e.format.clone()))),
            declared: u.models.clone(),
        });
        Self {
            listings: listings.collect(),
            routes: plan.routes.clone(),
            gemini_embeddings: plan.serves(GeminiEmbeddings::NAME),
            cached: Mutex::default(),
            listed: tokio::sync::watch::channel(false).0,
        }
    }

    /// Becomes `true` once every provider has answered its first listing, or
    /// failed to: the catalog then holds what their lists say, such as the
    /// prices calls are charged at.
    pub fn listed(&self) -> tokio::sync::watch::Receiver<bool> {
        self.listed.subscribe()
    }

    /// Lists every provider's models now and every `every` after, while
    /// anything but this task holds `models`, so routes that pick by price
    /// or capability know them before a client lists.
    pub fn refresh(models: &Arc<Self>, every: Duration) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let models: Weak<Self> = Arc::downgrade(models);
        runtime.spawn(async move {
            loop {
                let Some(held) = models.upgrade() else { return };
                let _ = held.collect().await;
                held.listed.send_replace(true);
                drop(held);
                tokio::time::sleep(every).await;
            }
        });
    }

    /// The merged list, fetched again once a minute old; not kept while a
    /// provider fails to list. `Err` says why, when every provider failed.
    pub async fn list(&self) -> Result<Value, String> {
        let fresh = |at: &Instant| at.elapsed() < FRESH;
        if let Some((_, list)) = self.lock().as_ref().filter(|(at, _)| fresh(at)) {
            return Ok(list.clone());
        }
        let (data, failed) = self.collect().await;
        if data.is_empty() && !failed.is_empty() {
            return Err(format!(
                "no provider listed its models: {}",
                failed.join("; ")
            ));
        }
        let list = json!({ "object": "list", "data": data });
        if failed.is_empty() {
            *self.lock() = Some((Instant::now(), list.clone()));
        }
        Ok(list)
    }

    /// Every provider's models now, and why each provider that did not
    /// list is missing.
    pub async fn collect(&self) -> (Vec<Value>, Vec<String>) {
        let fetched = join_all(self.listings.iter().map(|l| self.fetch(l))).await;
        let (listed, failed): (Vec<_>, Vec<_>) = fetched.into_iter().partition(Result::is_ok);
        let failed = failed.into_iter().filter_map(Result::err).collect();
        let listed = listed.into_iter().flatten().flatten();
        (self.routes().chain(listed).collect(), failed)
    }

    /// The routes named for one model, as models a client may ask for:
    /// owned by `routes`, of the kind their first candidate's model is.
    fn routes(&self) -> impl Iterator<Item = Value> + '_ {
        let rules = self.routes.rules().iter().filter(|r| !r.is_glob());
        rules.map(|rule| {
            let first = rule.to.first().and_then(|c| c.model_for(Some(&rule.name)));
            let kind = kind_of(first.as_deref().unwrap_or(&rule.name));
            let to: Vec<String> = rule.to.iter().map(ToString::to_string).collect();
            let mut card = json!({
                "id": rule.name,
                "object": "model",
                "owned_by": "routes",
                "kind": kind,
                "route": { "pick": rule.pick.name(), "to": to },
            });
            let mut input_modalities = None;
            for target in &rule.to {
                let model = target
                    .model_for(Some(&rule.name))
                    .and_then(|id| self.routes.catalog().get(&target.provider, &id));
                // Clients may reach any target. An unknown card provides no
                // evidence that a modality works across the whole route.
                let target_modalities = model
                    .as_ref()
                    .map(|model| model.input_modalities.as_slice())
                    .unwrap_or_default();
                input_modalities
                    .get_or_insert_with(|| target_modalities.to_vec())
                    .retain(|modality| target_modalities.contains(modality));
            }
            // Chat clients read these fields independently of the catalog kind.
            // Advertise only when Chat Completions selects this exact rule.
            if let Some(modalities) = input_modalities
                && !modalities.is_empty()
                && rule.clients.is_empty()
                && rule.kinds.is_empty()
                && self.routes.plan(&Ask {
                    kind: kind::CHAT,
                    format: "openai-chat",
                    model: Some(&rule.name),
                    client: None,
                    tools: true,
                }).is_some_and(|plan| matches!(plan.by, By::Rule(selected) if Arc::ptr_eq(&selected, rule)))
            {
                card["input_modalities"] = json!(modalities);
            }
            card
        })
    }

    fn lock(&self) -> parking_lot::MutexGuard<'_, Option<(Instant, Value)>> {
        self.cached.lock()
    }

    /// One provider's models, or why it gave none; `None` if it lists none.
    async fn get(&self, listing: &Listing) -> Option<Result<Vec<Model>, Refusal>> {
        let listed = tokio::time::timeout(TIMEOUT, listing.source.models()).await;
        let refused = |fault: Fault| match fault.get::<Status>() {
            Some(Status(status)) => Refusal {
                status: Some(status.as_u16()),
                why: format!("answered {}", status.as_u16()),
            },
            None => Refusal {
                status: None,
                why: fault.message().to_owned(),
            },
        };
        match listed {
            Ok(listed) => Some(listed?.map_err(refused)),
            Err(_) => Some(Err(Refusal {
                status: None,
                why: format!("no answer within {}s", TIMEOUT.as_secs()),
            })),
        }
    }

    /// One call to each provider that lists its models, with its key: how
    /// each answered and how long it took. A provider that lists nothing
    /// is not called.
    pub async fn probe(&self) -> Vec<Probe> {
        let probes = join_all(self.listings.iter().map(|l| self.probe_one(l))).await;
        probes.into_iter().flatten().collect()
    }

    async fn probe_one(&self, listing: &Listing) -> Option<Probe> {
        let started = Instant::now();
        let reach = match self.get(listing).await? {
            Ok(_) => Reach::Reachable,
            Err(Refusal {
                status: Some(s @ (401 | 403)),
                ..
            }) => Reach::Unauthorized(s),
            Err(Refusal { why, .. }) => Reach::Unreachable(why),
        };
        Some(Probe {
            provider: listing.provider.clone(),
            reach,
            took: started.elapsed(),
        })
    }

    /// One provider's models, or why it did not say.
    async fn fetch(&self, listing: &Listing) -> Result<Vec<Value>, String> {
        // The list's models, each of the kind the list says, else its name,
        // with the config's declaration laid over it; then the models it
        // declares that the list does not name.
        // A session-only provider can have declarations without an HTTP list.
        let mut cards = self
            .get(listing)
            .await
            .transpose()
            .map_err(|r| format!("{}: {}", listing.provider, r.why))?
            .unwrap_or_default();
        for card in &mut cards {
            card.provider.clone_from(&listing.provider);
            card.kind
                .get_or_insert_with(|| kind_of(&card.id).to_owned());
            if let Some(declared) = listing.declared.iter().find(|d| d.id == card.id) {
                card.overlay(declared);
            }
        }
        let unlisted = (listing.declared.iter()).filter(|d| !cards.iter().any(|c| c.id == d.id));
        cards.extend(unlisted.cloned().collect::<Vec<_>>());
        self.routes
            .catalog()
            .set(&listing.provider, cards.iter().cloned());
        let models = cards
            .iter()
            .filter_map(|card| {
                let kind = card.kind.as_deref().unwrap_or_else(|| kind_of(&card.id));
                let (kind, format) = listing.kinds.iter().find(|(k, _)| *k == kind)?;
                let mut model = serde_json::to_value(card).ok()?;
                model["id"] = self.public_id(listing, kind, format, &card.id)?.into();
                model["object"] = "model".into();
                Some(model)
            })
            .collect();
        Ok(models)
    }

    fn public_id(
        &self,
        listing: &Listing,
        kind: &'static str,
        format: &str,
        id: &str,
    ) -> Option<String> {
        let is_route = |id: &str| {
            self.routes
                .rules()
                .iter()
                .any(|r| !r.is_glob() && r.name == id)
        };
        // An exact route has its own card, even when it sends the same
        // model to this provider. Keep its id for the route.
        let route = self.routes.route(kind, format, Some(id));
        match route {
            Some(route)
                if !is_route(id)
                    && route.provider == listing.provider
                    && route.model.as_deref() == Some(id) =>
            {
                Some(id.to_owned())
            }
            _ => {
                let qualified = format!("{}/{id}", listing.provider);
                // An exact route overrides even a qualified provider/model
                // request, so there is no separate public model in that case.
                (!is_route(&qualified)).then_some(qualified)
            }
        }
    }
}

/// What a model does, by its name as vendors spell them; chat unless the
/// name says otherwise.
pub(crate) fn kind_of(id: &str) -> &'static str {
    let id = id.to_ascii_lowercase();
    let name = id.rsplit('/').next().unwrap_or_default();
    let name = name.split_once(':').map_or(name, |(name, _)| name);
    let has = |words: &[&str]| words.iter().any(|w| id.contains(w));
    match () {
        _ if has(&["embed"]) || name == "bge-m3" => kind::EMBEDDING,
        _ if has(&[
            "dall-e",
            "gpt-image",
            "imagen",
            "-image",
            "nano-banana",
            "flux",
        ]) =>
        {
            kind::IMAGE
        }
        // Before transcription: a realtime transcriber is a session.
        _ if has(&["realtime", "-live", "live-", "native-audio"]) => kind::REALTIME,
        _ if has(&["whisper", "transcribe"]) => kind::TRANSCRIPTION,
        _ if has(&["tts"]) => kind::SPEECH,
        _ if has(&["sora", "veo", "gemini-omni"]) => kind::VIDEO,
        _ if has(&[
            "jev",
            "clef",
            "span-02",
            "subq-snap",
            "decision",
            "systemone",
        ]) =>
        {
            kind::DECISION
        }
        _ => kind::CHAT,
    }
}

/// `GET /v1/models`: the merged list in OpenAI's shape, or in Anthropic's
/// for a request that carries `anthropic-version`, as Anthropic's SDKs send.
pub async fn list(State(models): State<Arc<Models>>, headers: HeaderMap) -> Response {
    let anthropic = headers.contains_key("anthropic-version");
    match (models.list().await, anthropic) {
        (Ok(list), false) => Json(list).into_response(),
        (Ok(list), true) => Json(anthropic_list(&list)).into_response(),
        (Err(why), false) => auth::error(StatusCode::BAD_GATEWAY, "upstream_error", &why),
        (Err(why), true) => {
            let error = json!({"type": "error", "error": {"type": "api_error", "message": why}});
            (StatusCode::BAD_GATEWAY, Json(error)).into_response()
        }
    }
}

/// The chat models of an OpenAI-shaped `list` as Anthropic lists them, in
/// one page.
fn anthropic_list(list: &Value) -> Value {
    let models = list["data"].as_array().into_iter().flatten();
    let data: Vec<Value> = models
        .filter(|m| m["kind"] == "chat")
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            let created = m["created"].as_u64().unwrap_or_default();
            let created = SystemTime::UNIX_EPOCH + Duration::from_secs(created);
            let mut model = json!({
                "type": "model",
                "id": id,
                "display_name": m["display_name"].as_str().unwrap_or(id),
                "created_at": rfc3339(created),
            });
            if let Some(n) = m["context_window"].as_u64() {
                model["max_input_tokens"] = n.into();
            }
            if let Some(n) = m["max_output_tokens"].as_u64() {
                model["max_tokens"] = n.into();
            }
            Some(model)
        })
        .collect();
    json!({
        "first_id": data.first().map(|m| &m["id"]),
        "last_id": data.last().map(|m| &m["id"]),
        "has_more": false,
        "data": data,
    })
}

/// A Gemini-shaped error body.
fn gemini_error(status: StatusCode, name: &str, message: &str) -> Response {
    let body = json!({"error": {"code": status.as_u16(), "message": message, "status": name}});
    (status, Json(body)).into_response()
}

/// The chat models as Gemini lists them, plus embedding models when
/// the gateway serves the native Gemini embedding format.
fn gemini_models(list: &Value, embeddings: bool) -> Vec<Value> {
    let models = list["data"].as_array().into_iter().flatten();
    models
        .filter_map(|m| {
            let methods: &[&str] = match m["kind"].as_str() {
                Some(kind::CHAT) => &["generateContent", "streamGenerateContent"],
                Some(kind::EMBEDDING) if embeddings => &["embedContent"],
                _ => return None,
            };
            let id = m["id"].as_str()?;
            let mut model = json!({
                "name": format!("models/{id}"),
                "baseModelId": id,
                "displayName": m["display_name"].as_str().unwrap_or(id),
                "supportedGenerationMethods": methods,
            });
            let fields = [
                ("description", "description"),
                ("context_window", "inputTokenLimit"),
                ("max_output_tokens", "outputTokenLimit"),
            ];
            for (from, to) in fields {
                if !m[from].is_null() {
                    model[to] = m[from].clone();
                }
            }
            Some(model)
        })
        .collect()
}

/// `GET /v1beta/models`: the merged list in Gemini's shape.
pub async fn list_gemini(State(models): State<Arc<Models>>) -> Response {
    match models.list().await {
        Ok(list) => Json(json!({ "models": gemini_models(&list, models.gemini_embeddings) }))
            .into_response(),
        Err(why) => gemini_error(StatusCode::BAD_GATEWAY, "UNAVAILABLE", &why),
    }
}

/// `GET /v1beta/models/{model}`, or `.../models/models/{model}`: one of the
/// merged list.
pub async fn get_gemini(State(models): State<Arc<Models>>, Path(model): Path<String>) -> Response {
    let list = match models.list().await {
        Ok(list) => list,
        Err(why) => return gemini_error(StatusCode::BAD_GATEWAY, "UNAVAILABLE", &why),
    };
    let wanted = format!("models/{model}");
    match gemini_models(&list, models.gemini_embeddings)
        .into_iter()
        .find(|m| m["name"] == wanted)
    {
        Some(found) => Json(found).into_response(),
        None => gemini_error(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            &format!("{wanted} is not found"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_plugin_routing::{Candidate, Rule};
    use respan_gateway_sdk::Modality::{Audio, Image};

    #[test]
    fn a_route_lists_only_input_modalities_shared_by_all_targets() {
        let routes = Routes::new()
            .provider("primary", vec![chat_format("primary")])
            .provider("backup", vec![chat_format("backup")])
            .rule(Rule::new(
                "vision",
                vec![
                    Candidate::parse("primary/model"),
                    Candidate::parse("backup/model"),
                ],
            ));
        let models = models_for_routes(Arc::new(routes));
        let set = |provider, input_modalities| {
            let mut model = Model::new("model");
            model.input_modalities = input_modalities;
            models.routes.catalog().set(provider, [model]);
        };

        set("primary", vec![Image, Audio]);
        assert!(
            models
                .routes()
                .next()
                .expect("route card")
                .get("input_modalities")
                .is_none()
        );

        set("backup", vec![Image]);
        assert_eq!(
            models.routes().next().expect("route card")["input_modalities"],
            json!(["image"])
        );

        set("backup", vec![]);
        assert!(
            models
                .routes()
                .next()
                .expect("route card")
                .get("input_modalities")
                .is_none()
        );
    }

    fn models_for_routes(routes: Arc<Routes>) -> Models {
        Models {
            listings: Vec::new(),
            routes,
            gemini_embeddings: false,
            cached: Mutex::default(),
            listed: tokio::sync::watch::channel(false).0,
        }
    }

    fn chat_format(provider: &str) -> respan_gateway_plugin_routing::Speaks {
        respan_gateway_plugin_routing::Speaks {
            format: "openai-chat".to_owned(),
            kind: "chat",
            internal: provider.to_owned(),
        }
    }

    #[test]
    fn an_image_named_chat_model_lists_its_image_input() {
        use respan_gateway_sdk::Modality::Image;

        let id = "example-flash-image";
        let routes = Arc::new(
            Routes::new()
                .provider("chat", vec![chat_format("chat-only")])
                .rule(Rule::new(id, vec![Candidate::parse("chat/{model}")])),
        );
        let mut model = Model::new(id);
        model.reads(Image);
        routes.catalog().set("chat", [model]);
        let models = models_for_routes(routes);
        let card = models.routes().next().expect("route card");
        assert_eq!(card["kind"], "image");
        assert_eq!(card["input_modalities"], json!(["image"]));
    }

    #[test]
    fn the_shared_catalog_omits_image_input_when_only_the_images_api_uses_the_rule() {
        use respan_gateway_sdk::Modality::Image;

        let id = "native-image";
        let routes = Arc::new(
            Routes::new()
                .provider(
                    "native",
                    vec![respan_gateway_plugin_routing::Speaks {
                        format: "openai-images".to_owned(),
                        kind: kind::IMAGE,
                        internal: "native-images".to_owned(),
                    }],
                )
                .provider("text", vec![chat_format("text-chat")])
                .rule(Rule::new(id, vec![Candidate::parse("native/{model}")])),
        );
        let mut model = Model::new(id);
        model.reads(Image);
        routes.catalog().set("native", [model]);
        assert_eq!(
            routes
                .route(kind::IMAGE, "openai-images", Some(id))
                .expect("image route")
                .provider,
            "native",
        );
        assert_eq!(
            routes
                .route(kind::CHAT, "openai-chat", Some(id))
                .expect("chat route")
                .provider,
            "text",
        );
        let models = models_for_routes(routes);
        let card = models.routes().next().expect("route card");
        assert_eq!(card["kind"], "image");
        assert!(card.get("input_modalities").is_none());
    }

    #[test]
    fn the_shared_catalog_omits_image_input_when_a_route_can_be_bypassed() {
        use respan_gateway_sdk::Modality::Image;

        for restricted in [true, false] {
            let mut vision = Rule::new("vision", vec![Candidate::parse("image/model")]);
            let mut routes = Routes::new().provider("text", vec![chat_format("text")]);
            if restricted {
                vision.clients = vec!["allowed".to_owned()];
                routes = routes.provider("image", vec![chat_format("image")]);
            }
            let routes = Arc::new(
                routes
                    .rule(vision)
                    .rule(Rule::new("*", vec![Candidate::parse("text/model")])),
            );
            let mut model = Model::new("model");
            model.reads(Image);
            routes.catalog().set("image", [model]);
            let ask = Ask {
                kind: "chat",
                format: "openai-chat",
                model: Some("vision"),
                client: Some("another"),
                tools: true,
            };
            assert_eq!(
                routes.plan(&ask).expect("planned route").to[0].provider,
                "text"
            );
            let models = models_for_routes(routes);
            assert!(
                models
                    .routes()
                    .next()
                    .expect("route card")
                    .get("input_modalities")
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn an_exact_route_and_its_provider_model_have_distinct_public_ids() {
        use axum::{Router, body::Body, routing::get};
        use respan_gateway_http::{http::Request, http_body_util::BodyExt};
        use tower::ServiceExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("local provider listener");
        let addr = listener.local_addr().expect("local provider address");
        let upstream = Router::new().route(
            "/v1/models",
            get(|| async {
                Json(json!({"object": "list", "data": [
                    {"id": "gpt-local", "object": "model", "owned_by": "test"},
                    {"id": "gpt-other", "object": "model", "owned_by": "test"}
                ]}))
            }),
        );
        tokio::spawn(async move {
            axum::serve(listener, upstream)
                .await
                .expect("local provider");
        });
        for (extra_route, owner) in [
            ("", "local"),
            (
                "[routes.\"local/gpt-local\"]\nto = \"local/gpt-other\"\n",
                "routes",
            ),
        ] {
            let config = crate::Config::parse(&format!(
                r#"
formats = ["openai-chat"]
[providers.local]
formats = ["openai-chat"]
base_url = "http://{addr}/v1"
key = "test"
[routes.gpt-local]
to = "local"
{extra_route}[plugins.routing]
listings = false
"#
            ))
            .expect("gateway config");
            let app = crate::App::new(config).expect("gateway");
            let req = Request::builder()
                .uri("/v1/models")
                .header("host", "localhost")
                .body(Body::empty())
                .expect("model request");
            let response = app.router().oneshot(req).await.expect("model response");
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("response body")
                .to_bytes();
            let data: Value = serde_json::from_slice(&bytes).expect("response JSON");
            let models = data["data"].as_array().expect("models");
            let ids: Vec<_> = models
                .iter()
                .map(|m| m["id"].as_str().expect("model id"))
                .collect();
            assert_eq!(ids, ["gpt-local", "local/gpt-local", "gpt-other"], "{data}");
            assert_eq!(models[0]["owned_by"], "routes");
            assert_eq!(models[1]["owned_by"], owner);
        }
    }

    #[tokio::test]
    async fn gemini_model_endpoints_discover_native_embeddings_when_served() {
        use axum::{Router, body::Body, routing::get};
        use respan_gateway_http::{http::Request, http_body_util::BodyExt};
        use tower::ServiceExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("local provider listener");
        let addr = listener.local_addr().expect("local provider address");
        let upstream = Router::new().route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "object": "list",
                    "data": [{"id": "local-embedding", "object": "model", "owned_by": "test"}],
                }))
            }),
        );
        tokio::spawn(async move {
            axum::serve(listener, upstream)
                .await
                .expect("local provider");
        });

        for (format, listed) in [("gemini-embeddings", true), ("openai-embeddings", false)] {
            let config = crate::Config::parse(&format!(
                r#"
formats = ["{format}"]

[providers.local]
formats = ["openai-embeddings"]
base_url = "http://{addr}/v1"
key = "test"

[plugins.routing]
listings = false
"#,
            ))
            .expect("embedding gateway config");
            let app = crate::App::new(config).expect("embedding gateway");
            let request = async |path: &str| {
                let req = Request::builder()
                    .uri(path)
                    .header("host", "localhost")
                    .body(Body::empty())
                    .expect("model request");
                let response = app.router().oneshot(req).await.expect("model response");
                let status = response.status();
                let bytes = response
                    .into_body()
                    .collect()
                    .await
                    .expect("response body")
                    .to_bytes();
                let data = serde_json::from_slice::<Value>(&bytes).expect("response JSON");
                (status, data)
            };

            let (status, list) = request("/v1beta/models").await;
            assert_eq!(status, StatusCode::OK, "{list}");
            let (status, model) = request("/v1beta/models/local-embedding").await;
            if listed {
                assert_eq!(
                    list["models"][0]["name"], "models/local-embedding",
                    "{list}"
                );
                assert_eq!(status, StatusCode::OK, "{model}");
                assert_eq!(model, list["models"][0]);
                assert_eq!(model["supportedGenerationMethods"], json!(["embedContent"]));
            } else {
                assert_eq!(list["models"], json!([]));
                assert_eq!(status, StatusCode::NOT_FOUND, "{model}");
            }
        }
    }

    #[tokio::test]
    async fn a_declared_realtime_model_is_listed_without_an_http_api() {
        let config = crate::config::Config::parse(
            r#"
formats = ["openai-realtime"]

[providers.voice]
formats = ["openai-realtime"]
base_url = "wss://voice.example/v1"

[models."voice/production-voice"]
kind = "realtime"
display_name = "Realtime Voice"

[plugins.routing]
listings = false
"#,
        )
        .expect("a realtime configuration");
        let app = crate::App::new(config).expect("a realtime gateway");
        let (models, failures) = app.models().await;

        assert!(failures.is_empty());
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "production-voice");
        assert_eq!(models[0]["owned_by"], "voice");
        assert_eq!(models[0]["kind"], "realtime");
        assert_eq!(models[0]["display_name"], "Realtime Voice");
    }

    #[test]
    fn bge_m3_is_an_embedding_model_with_or_without_a_namespace_and_tag() {
        for id in [
            "bge-m3",
            "BAAI/bge-m3",
            "bge-m3:latest",
            "example/bge-m3:q8_0",
        ] {
            assert_eq!(kind_of(id), kind::EMBEDDING, "{id}");
        }
        assert_eq!(kind_of("BAAI/bge-reranker-v2-m3"), kind::CHAT);
    }

    #[test]
    fn a_models_kind_is_read_from_its_name() {
        let kind = kind_of;
        assert_eq!(kind("gpt-4o-mini"), "chat");
        assert_eq!(kind("gpt-image-1"), "image");
        assert_eq!(kind("imagen-4.0-generate-001"), "image");
        assert_eq!(kind("gemini-3.1-flash-image"), "image");
        assert_eq!(kind("nano-banana-pro-preview"), "image");
        assert_eq!(kind("whisper-large-v3"), "transcription");
        assert_eq!(kind("gpt-4o-mini-transcribe"), "transcription");
        assert_eq!(kind("gpt-4o-mini-tts"), "speech");
        assert_eq!(kind("sora-2"), "video");
        assert_eq!(kind("veo-3.0-generate-001"), "video");
        assert_eq!(kind("gemini-omni-1.1-flash"), "video");
        assert_eq!(kind("omni-moderation-latest"), "chat");
        assert_eq!(kind("gpt-realtime"), "realtime");
        assert_eq!(kind("voxtral-mini-transcribe-realtime-2602"), "realtime");
        assert_eq!(kind("gemini-live-2.5-flash-preview"), "realtime");
        assert_eq!(kind("gemini-2.0-flash-live-001"), "realtime");
        assert_eq!(
            kind("gemini-2.5-flash-native-audio-preview-09-2025"),
            "realtime"
        );
        assert_eq!(kind("gemini-2.5-flash"), "chat");
        assert_eq!(kind("text-embedding-3-small"), "embedding");
        assert_eq!(kind("gemini-embedding-001"), "embedding");
        assert_eq!(kind("jev-latest"), "decision");
        assert_eq!(kind("span-02"), "decision");
        assert_eq!(kind("subq-snap-1.3"), "decision");
        assert_eq!(kind("subq-savant-1.4"), "chat");
        assert_eq!(kind("gpt-6-luna-decisions"), "decision");
    }
}
