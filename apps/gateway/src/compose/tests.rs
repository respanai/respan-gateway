use mockllm::{Answer, FakeAnthropic, FakeGemini, FakeOpenAi};
use respan_gateway_http::Body;
use respan_gateway_http::bytes::Bytes;
use respan_gateway_http::http::{self, StatusCode};
use respan_gateway_http::http_body_util::BodyExt;

use super::*;
use crate::App;

mod gemini_wire;

/// Hand `req` to `gateway` as an HTTP server does: whole.
async fn serve(
    gateway: &Gateway,
    req: http::Request<Body>,
) -> (
    http::Response<Body>,
    futures::future::BoxFuture<'static, Result<(), Fault>>,
) {
    respan_gateway_http::handle(gateway, req, 32 << 20).await
}

fn post(path: &str, body: impl Into<Bytes>) -> http::Request<Body> {
    let mut req = http::Request::new(Body::full(body));
    *req.method_mut() = http::Method::POST;
    *req.uri_mut() = path.parse().unwrap_or_else(|e| panic!("path {path}: {e}"));
    req
}

async fn read_whole(
    resp: http::Response<Body>,
) -> (StatusCode, http::HeaderMap, Result<Bytes, Fault>) {
    let (parts, body) = resp.into_parts();
    let body = BodyExt::collect(body).await.map(|b| b.to_bytes());
    (parts.status, parts.headers, body)
}

/// The gateway of `text`, its plugins included.
fn resolve(text: &str) -> Result<Gateway, String> {
    Config::parse(text)
        .and_then(|mut config| {
            // A provider sees only the calls a test makes.
            config.plugins.routing.listings.get_or_insert(false);
            App::new(config)
        })
        .map(|app| app.gateway().clone())
        .map_err(|e| e.to_string())
}

/// Build the actual HTTP configuration against two strict local providers.
async fn local(text: &str) -> (Gateway, FakeOpenAi, FakeOpenAi) {
    let a = FakeOpenAi::start().await;
    let b = FakeOpenAi::start().await;
    a.answer(Answer::text("a"));
    b.answer(Answer::text("b"));
    let text = text
        .replace("https://a.test/v1", &a.base_url())
        .replace("https://b.test/v1", &b.base_url());
    let gateway = resolve(&text).unwrap_or_else(|e| panic!("gateway: {e}"));
    (gateway, a, b)
}

const TWO: &str = "providers = { a = { formats = \"openai-chat\", base_url = \"https://a.test/v1\", auth = { type = \"bearer\", key = \"sk-test\" } }, b = { formats = \"openai-chat\", base_url = \"https://b.test/v1\", auth = { type = \"bearer\", key = \"sk-test\" } } }\nformats = [\"openai-chat\"]\n";

async fn request(gateway: &Gateway, model: &str) {
    let body = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let (response, _) = serve(gateway, post("/v1/chat/completions", body.to_string())).await;
    let (status, _, body) = read_whole(response).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(body.is_ok(), "{body:?}");
    gateway.idle().await;
}

/// The model each request to `mock` asked for.
fn models_asked(mock: &FakeOpenAi) -> Vec<String> {
    let model = |r: &mockllm::Request| r.object()?.get("model")?.as_str().map(str::to_owned);
    mock.requests().iter().filter_map(model).collect()
}

#[tokio::test]
async fn the_first_listed_glob_a_model_matches_wins() {
    let text =
        format!("{TWO}[routes.\"claude*\"]\nto = \"a\"\n[routes.\"claude-3*\"]\nto = \"b\"\n");
    let (gateway, a, b) = local(&text).await;
    request(&gateway, "claude-3-x").await;
    assert_eq!(a.requests().len(), 1);
    assert_eq!(a.requests()[0].path, "/v1/chat/completions");
    assert!(b.requests().is_empty());
}

#[tokio::test]
async fn the_default_target_answers_what_no_router_targets() {
    let text = format!(
        "{TWO}plugins = {{ routing = {{ default = \"b\" }} }}\n[routes.\"claude*\"]\nto = \"a\"\n"
    );
    let (gateway, a, b) = local(&text).await;
    request(&gateway, "gpt-x").await;
    assert!(a.requests().is_empty());
    assert_eq!(b.requests().len(), 1);
    assert_eq!(b.requests()[0].path, "/v1/chat/completions");
}

#[tokio::test]
async fn without_a_target_the_first_provider_of_the_kind_answers() {
    let (gateway, a, b) = local(TWO).await;
    request(&gateway, "llama").await;
    assert_eq!(a.requests().len(), 1);
    assert!(b.requests().is_empty());
}

#[tokio::test]
async fn a_provider_prefix_picks_the_provider_and_is_not_sent() {
    let (gateway, a, b) = local(TWO).await;
    request(&gateway, "b/gpt-4.1-mini").await;
    assert!(a.requests().is_empty());
    assert_eq!(models_asked(&b), ["gpt-4.1-mini"]);
}

#[tokio::test]
async fn a_vendor_routes_its_models_with_its_key() {
    let openai = FakeOpenAi::start().await;
    let anthropic = FakeAnthropic::start().await;
    openai.answer(Answer::text("hi"));
    anthropic.answer(Answer::text("hi"));
    let text = format!(
        "providers = {{ openai = {{ vendor = \"openai\", base_url = \"{}\", key = \"sk-openai\" }}, anthropic = {{ vendor = \"anthropic\", base_url = \"{}\", key = \"sk-ant\" }} }}\n",
        openai.base_url(),
        anthropic.base_url()
    );
    let gateway = resolve(&text).unwrap_or_else(|e| panic!("gateway: {e}"));
    request(&gateway, "anthropic/claude-sonnet-4-5").await;
    request(&gateway, "openai/gpt-4.1-mini").await;
    assert_eq!(anthropic.requests().len(), 1);
    assert_eq!(anthropic.requests()[0].header("x-api-key"), Some("sk-ant"));
    assert_eq!(openai.requests().len(), 1);
    let auth = openai.requests()[0]
        .header("authorization")
        .map(str::to_owned);
    assert_eq!(auth.as_deref(), Some("Bearer sk-openai"));
}

#[tokio::test]
async fn several_chat_choices_are_supported_only_on_chat_completions() {
    let openai = FakeOpenAi::start().await;
    let anthropic = FakeAnthropic::start().await;
    let text = format!(
        "providers = {{ openai = {{ vendor = \"openai\", base_url = \"{}\", key = \"sk-openai\" }}, anthropic = {{ vendor = \"anthropic\", base_url = \"{}\", key = \"sk-ant\" }} }}\n",
        openai.base_url(),
        anthropic.base_url()
    );
    let gateway = resolve(&text).unwrap_or_else(|e| panic!("gateway: {e}"));
    for (model, n) in [
        ("anthropic/claude-sonnet-4-5", "2"),
        ("anthropic/claude-sonnet-4-5", "2.0"),
        ("anthropic/claude-sonnet-4-5", "2e0"),
    ] {
        let body = format!(
            r#"{{"model":"{model}","messages":[{{"role":"user","content":"hi"}}],"n":{n}}}"#
        );
        let (response, _) = serve(&gateway, post("/v1/chat/completions", body)).await;
        let (status, _, body) = read_whole(response).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{model}, n={n}: {body:?}");
        let body = body.expect("error body");
        let error: serde_json::Value = serde_json::from_slice(&body).expect("OpenAI error");
        assert_eq!(
            error["error"]["message"],
            "several choices (n > 1) cannot be represented"
        );
    }
    gateway.idle().await;
    assert!(openai.requests().is_empty());
    assert!(anthropic.requests().is_empty());

    anthropic.answer(Answer::text("hi"));
    let one = r#"{"model":"anthropic/claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}],"n":1}"#;
    let (response, _) = serve(&gateway, post("/v1/chat/completions", one)).await;
    let (status, _, body) = read_whole(response).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    gateway.idle().await;
    assert_eq!(anthropic.requests().len(), 1);
    assert!(
        anthropic.requests()[0]
            .object()
            .expect("request JSON")
            .get("n")
            .is_none()
    );

    for stream in [false, true] {
        openai.answer(Answer::text("hi"));
        let request = serde_json::json!({"model":"openai/gpt-4.1-mini","messages":[{"role":"user","content":"hi"}],"n":2,"stream":stream});
        let (response, _) =
            serve(&gateway, post("/v1/chat/completions", request.to_string())).await;
        let (status, _, body) = read_whole(response).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        let body = body.expect("response body");
        let text = std::str::from_utf8(&body).expect("UTF-8");
        let events: Vec<serde_json::Value> = if stream {
            assert!(text.contains("data: [DONE]"));
            text.lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        } else {
            vec![serde_json::from_str(text).expect("OpenAI response")]
        };
        let indices: std::collections::BTreeSet<_> = events
            .iter()
            .flat_map(|event| event["choices"].as_array().into_iter().flatten())
            .filter_map(|choice| choice["index"].as_u64())
            .collect();
        assert_eq!(indices, [0, 1].into());
    }
    gateway.idle().await;
    for request in openai.requests() {
        assert_eq!(request.object().expect("request JSON")["n"], 2);
    }
}

#[tokio::test]
async fn the_example_config_routes_by_model_both_ways() {
    let openai = FakeOpenAi::start().await;
    let anthropic = FakeAnthropic::start().await;
    openai.answer(Answer::text("hi"));
    anthropic.answer(Answer::text("hi"));
    // Its vendors, at the fakes.
    let mut config: toml::Value =
        toml::from_str(include_str!("../../../../gateway.example.toml")).expect("example");
    for (vendor, base_url) in [
        ("openai", openai.base_url()),
        ("anthropic", anthropic.base_url()),
    ] {
        config["providers"]
            .as_table_mut()
            .expect("providers")
            .insert(
                vendor.into(),
                toml::Value::Table(toml::map::Map::from_iter([
                    ("vendor".into(), toml::Value::String(vendor.into())),
                    ("base_url".into(), toml::Value::String(base_url)),
                    ("key".into(), toml::Value::String("sk".into())),
                ])),
            );
    }
    // Its tool servers and tool plugins, which this does not exercise.
    let table = config.as_table_mut().expect("example");
    table.remove("tools");
    table.remove("plugins");
    let text = toml::to_string(&config).expect("example");
    let gateway = resolve(&text).unwrap_or_else(|e| panic!("gateway: {e}"));

    let openai_client =
        r#"{"model":"anthropic/claude-x","messages":[{"role":"user","content":"hi"}]}"#;
    let anthropic_client =
        r#"{"model":"openai/gpt-x","max_tokens":10,"messages":[{"role":"user","content":"hi"}]}"#;
    let to_claude = serve(&gateway, post("/v1/chat/completions", openai_client));
    let (_, _, to_claude) = read_whole(to_claude.await.0).await;
    let to_gpt = serve(&gateway, post("/v1/messages", anthropic_client));
    let (_, _, to_gpt) = read_whole(to_gpt.await.0).await;

    gateway.idle().await;
    assert_eq!(anthropic.requests().len(), 1);
    assert_eq!(anthropic.requests()[0].path, "/v1/messages");
    assert_eq!(openai.requests().len(), 1);
    assert_eq!(openai.requests()[0].path, "/v1/chat/completions");
    let json = |b: Result<respan_gateway_http::bytes::Bytes, Fault>| {
        b.ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(serde_json::Value::Null)
    };
    let to_claude = json(to_claude);
    let to_gpt = json(to_gpt);
    assert_eq!(to_claude["object"], "chat.completion", "{to_claude}");
    assert_eq!(to_gpt["type"], "message", "{to_gpt}");
}

/// The plan of `text`.
fn plan(text: &str) -> Result<Plan, String> {
    let config = Config::parse(text).map_err(|e| e.to_string())?;
    let formats = crate::formats::formats();
    let composed = compose(
        &config,
        &formats,
        1 << 20,
        Default::default(),
        &Default::default(),
    );
    composed
        .map(|(_, plan)| plan)
        .map_err(|e| e.message().to_owned())
}

#[test]
fn a_vendor_is_every_format_it_speaks() {
    let plan = plan(
        "providers = { openai = { vendor = \"openai\", key = \"sk\" }, gemini = { vendor = \"gemini\", key = \"AIza\", formats = { gemini-generate = \"http://g.test/v1beta\", openai-chat = \"http://g.test/v1beta/openai\", gemini-live = \"http://g.test\", openai-images = \"http://g.test/v1beta/openai\", gemini-omni = \"http://g.test/v1beta\", openai-embeddings = \"http://g.test/v1beta/openai\" } } }\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let entries = |i: usize| -> Vec<(String, String, String)> {
        let entries = plan.upstreams[i].entries.iter();
        let entry = |e: &Entry| (e.format.clone(), e.internal.clone(), e.base_url.clone());
        entries.map(entry).collect()
    };
    let entry = |f: &str, i: &str, b: &str| (f.to_owned(), i.to_owned(), b.to_owned());
    assert_eq!(
        entries(0),
        [
            entry("openai-chat", "openai", "https://api.openai.com/v1"),
            entry(
                "openai-responses",
                "openai:openai-responses",
                "https://api.openai.com/v1"
            ),
            entry(
                "openai-realtime",
                "openai:openai-realtime",
                "wss://api.openai.com/v1"
            ),
            entry(
                "openai-live",
                "openai:openai-live",
                "wss://api.openai.com/v1"
            ),
            entry(
                "openai-images",
                "openai:openai-images",
                "https://api.openai.com/v1"
            ),
            entry(
                "openai-transcriptions",
                "openai:openai-transcriptions",
                "https://api.openai.com/v1"
            ),
            entry(
                "openai-speech",
                "openai:openai-speech",
                "https://api.openai.com/v1"
            ),
            entry(
                "openai-embeddings",
                "openai:openai-embeddings",
                "https://api.openai.com/v1"
            ),
            entry(
                "openai-decisions",
                "openai:openai-decisions",
                "https://api.openai.com/v1"
            ),
        ]
    );
    assert_eq!(
        entries(1),
        [
            entry("gemini-generate", "gemini", "http://g.test/v1beta"),
            entry(
                "openai-chat",
                "gemini:openai-chat",
                "http://g.test/v1beta/openai"
            ),
            entry("gemini-live", "gemini:gemini-live", "ws://g.test"),
            entry(
                "openai-images",
                "gemini:openai-images",
                "http://g.test/v1beta/openai"
            ),
            entry("gemini-omni", "gemini:gemini-omni", "http://g.test/v1beta"),
            entry(
                "openai-embeddings",
                "gemini:openai-embeddings",
                "http://g.test/v1beta/openai"
            ),
        ]
    );
    let header = |i: usize, e: usize, name: &str| {
        let parts = plan.upstreams[i].provider.parts().unwrap_or_default();
        let auth = parts.get(e).map(|p| p.headers.clone()).unwrap_or_default();
        auth.get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    assert_eq!(header(1, 0, "x-goog-api-key").as_deref(), Some("AIza"));
    assert_eq!(
        header(1, 1, "authorization").as_deref(),
        Some("Bearer AIza")
    );
    assert_eq!(header(1, 4, "x-goog-api-key").as_deref(), Some("AIza"));
    assert!(plan.upstreams.iter().all(|u| u.own_key));
    // Served by default: the chat formats, each chat, media, realtime and
    // decision client format.
    assert_eq!(
        plan.serve,
        [
            "openai-chat",
            "anthropic-messages",
            "openai-responses",
            "openai-realtime",
            "openai-live",
            "openai-images",
            "openai-transcriptions",
            "openai-speech",
            "openai-videos",
            "openai-embeddings",
            "gemini-generate",
            "gemini-embeddings",
            "gemini-images",
            "gemini-live",
            "gemini-live-interactions",
            "mistral-realtime",
            "meta-realtime",
            "phonic-sts",
            "gemini-omni",
            "decisions",
            "openai-decisions",
            "gemini-decisions"
        ]
    );
}

#[test]
fn a_list_of_formats_shares_one_base_url_and_key() {
    let plan = plan(
        "providers = { both = { formats = [\"anthropic-messages\", \"passthrough\"], base_url = \"https://x.test/\", key = \"k\" } }\nformats = [\"anthropic-messages\", \"passthrough\"]\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let both = &plan.upstreams[0];
    let internal: Vec<&str> = both.entries.iter().map(|e| e.internal.as_str()).collect();
    assert_eq!(internal, ["both", "both:passthrough"]);
    let parts = both.provider.parts().unwrap_or_default();
    let x_api_key = parts[0].headers.get("x-api-key");
    assert_eq!(x_api_key.and_then(|v| v.to_str().ok()), Some("k"));
    assert!(parts[1].headers.contains_key("authorization"));
    assert_eq!(both.entries[1].base_url, "https://x.test");
}

/// Vendors share `openai-chat`: each takes its key as its own vendor says,
/// and a provider of no vendor as OpenAI's does.
#[test]
fn a_key_goes_where_its_own_vendor_takes_it() {
    let keys = plan(
        "providers = { az = { vendor = \"azure\", base_url = \"https://r.test/openai/v1\", key = \"a\" }, oa = { vendor = \"openai\", key = \"o\" }, plain = { formats = \"openai-chat\", base_url = \"https://p.test/v1\", key = \"p\" } }\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let auth = |i: usize, name: &str| {
        let parts = keys.upstreams[i].provider.parts().unwrap_or_default();
        let auth = parts.first().map(|p| p.headers.clone()).unwrap_or_default();
        auth.get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    assert_eq!(auth(0, "authorization").as_deref(), Some("Bearer a"));
    assert_eq!(auth(1, "authorization").as_deref(), Some("Bearer o"));
    assert_eq!(auth(2, "authorization").as_deref(), Some("Bearer p"));
    // A vendor's dialect is no format of its own.
    let dialect = plan(
        "providers = { g = { formats = \"groq-chat\", base_url = \"https://g.test\", key = \"k\" } }\n",
    );
    assert!(dialect.is_err_and(|e: String| e.contains("unknown format 'groq-chat'")));
}

#[test]
fn a_bad_provider_is_an_error() {
    let cases = [
        ("p = {  }", "provider 'p': needs a `vendor` or `formats`"),
        (
            "p = { formats = \"openai-chat\" }",
            "provider 'p': format openai-chat needs a `base_url`",
        ),
        (
            "p = { formats = { openai-chat = \"http://x\" }, base_url = \"http://y\" }",
            "provider 'p': give each format its base URL in `formats`, or one `base_url`, not both",
        ),
        (
            "p = { vendor = \"gemini\", key = \"k\", formats = [\"gemini-generate\", \"openai-chat\"], base_url = \"http://g.test\" }",
            "provider 'p': its formats are at different URLs, so one `base_url` cannot say where each is; give each its own:\nformats = {\n  \"gemini-generate\" = \"https://generativelanguage.googleapis.com/v1beta\",\n  \"openai-chat\" = \"https://generativelanguage.googleapis.com/v1beta/openai\",\n}",
        ),
        (
            "p = { vendor = \"openai\", key = \"k\", auth = { type = \"bearer\", key = \"k\" } }",
            "provider 'p': set `key` or `auth`, not both",
        ),
        (
            "p = { vendor = \"groq\", key = \"env:RESPAN_TEST_UNSET\" }",
            "provider 'p': environment variable RESPAN_TEST_UNSET is not set",
        ),
        (
            "p = { formats = [\"openai-chat\", \"openai-chat\"], base_url = \"http://x\" }",
            "provider 'p': lists a format twice",
        ),
        (
            "p = { vendor = \"cloudflare\", key = \"k\" }",
            "provider 'p': environment variable CLOUDFLARE_ACCOUNT_ID is not set; the base URL of openai-chat needs it, or give it one",
        ),
    ];
    for (provider, expected) in cases {
        let text = format!("providers = {{ {provider} }}");
        assert_eq!(plan(&text).err().as_deref(), Some(expected), "{text}");
    }
    let unknown = plan("providers = { p = { vendor = \"nope\" } }").err();
    let said = "provider 'p': unknown vendor 'nope'; vendors: [";
    assert!(unknown.is_some_and(|e| e.starts_with(said)));
}

#[test]
fn client_keys_are_literal_or_from_the_environment_and_named() {
    let unset = plan("client_keys = [\"literal\", \"env:RESPAN_TEST_UNSET\"]\n");
    let said = "client_keys: environment variable RESPAN_TEST_UNSET is not set";
    assert_eq!(unset.err().as_deref(), Some(said));
    let one = "providers = { p = { formats = \"openai-chat\", base_url = \"http://x.test\" } }\n";
    let set =
        plan(&format!("{one}client_keys = [\"one\", \"two\"]\n")).unwrap_or_else(|e| panic!("{e}"));
    let names = |p: &Plan| {
        p.keys
            .iter()
            .map(|c| (c.name.clone(), c.key.clone()))
            .collect::<Vec<_>>()
    };
    let pair = |n: &str, k: &str| (n.to_owned(), k.to_owned());
    assert_eq!(names(&set), [pair("key-1", "one"), pair("key-2", "two")]);
    let named = "client_keys = [\"plain\", { name = \"app\", key = \"secret\" }, { name = \"ci\", key = \"env:RESPAN_TEST_UNSET\" }]\n";
    let said = "client_keys: environment variable RESPAN_TEST_UNSET is not set";
    assert_eq!(
        plan(&format!("{one}\n{named}")).err().as_deref(),
        Some(said)
    );
    let named = "client_keys = [\"plain\", { name = \"app\", key = \"secret\" }]\n";
    let set = plan(&format!("{one}\n{named}")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(names(&set), [pair("key-1", "plain"), pair("app", "secret")]);
    for (keys, said) in [
        (
            "[{ name = \"a\", key = \"x\" }, { name = \"a\", key = \"y\" }]",
            "client_keys: the name 'a' is used twice",
        ),
        (
            "[{ name = \" \", key = \"x\" }]",
            "client_keys: a name is empty",
        ),
    ] {
        let got = plan(&format!("{one}\nclient_keys = {keys}")).err();
        assert_eq!(got.as_deref(), Some(said), "{keys}");
    }
}

#[test]
fn two_providers_of_passthrough_are_an_error() {
    let text = "providers = { a = { formats = \"passthrough\", base_url = \"https://a.test\" }, b = { formats = \"passthrough\", base_url = \"https://b.test\" } }\nformats = [\"passthrough\"]\n";
    assert_eq!(
        plan(text).err().as_deref(),
        Some("formats: passthrough needs exactly one provider of that format; a, b all speak it")
    );
    // A realtime session goes to any provider of the kind.
    let text = "providers = { openai = { vendor = \"openai\", key = \"k\" }, realtime = { formats = \"openai-realtime\", base_url = \"wss://x.test/v1\" } }\nformats = [\"openai-realtime\", \"gemini-live\"]\n";
    assert!(plan(text).is_ok());
}

#[test]
fn bearer_auth_is_a_sensitive_header() {
    let auth = Auth::Bearer { key: "sk".into() };
    let headers = auth_headers("p", &auth).unwrap_or_default();
    let value = headers.get(AUTHORIZATION);
    assert_eq!(value.and_then(|v| v.to_str().ok()), Some("Bearer sk"));
    assert!(value.is_some_and(HeaderValue::is_sensitive));
}

#[test]
fn a_missing_environment_variable_is_an_error() {
    let text = "providers = { p = { formats = \"openai-chat\", base_url = \"http://x\", auth = { type = \"bearer\", key = \"env:RESPAN_TEST_UNSET\" } } }\nformats = []\n";
    assert_eq!(
        resolve(text).err().as_deref(),
        Some("provider 'p': environment variable RESPAN_TEST_UNSET is not set")
    );
}

#[test]
fn a_bad_base_url_or_auth_header_is_an_error() {
    let provider = |p: &str| {
        format!("providers = {{ p = {{ formats = \"openai-chat\", {p} }} }}\nformats = []")
    };
    let url = provider("base_url = \"https://k:s@x.test\"");
    let said = resolve(&url).err().unwrap_or_default();
    assert!(said.starts_with("provider 'p': bad base URL"), "{said}");
    assert!(!said.contains("k:s"), "{said}");
    let host = provider(
        "base_url = \"https://x.test\", auth = { type = \"header\", name = \"host\", key = \"k\" }",
    );
    assert_eq!(
        resolve(&host).err().as_deref(),
        Some("provider 'p': header 'host' is the connection's")
    );
}

#[test]
fn a_bad_plugin_or_default_is_an_error() {
    let router = "default = \"a\"";
    let cases = [
        (
            "[routes.c]\nto = \"nope\"\n".to_owned(),
            "routes: c: to: unknown provider 'nope'; providers: [a, b]",
        ),
        (
            "plugins = { routing = { default = \"nope\" } }\n".to_owned(),
            "plugins: routing: default: unknown provider 'nope'; providers: [a, b]",
        ),
    ];
    for (text, expected) in cases {
        let text = format!("{TWO}{text}");
        assert_eq!(resolve(&text).err().as_deref(), Some(expected), "{text}");
    }
    let named = format!("{TWO}plugins = {{ routing = {{ name = \"x\", {router} }} }}");
    let said = resolve(&named).err().unwrap_or_default();
    assert!(said.contains("unknown field `name`"), "{said}");
}

#[test]
fn a_session_provider_is_websocket_and_its_clients_go_to_it_alone() {
    let realtime =
        "realtime = { formats = \"openai-realtime\", base_url = \"wss://api.openai.com/v1\" }";
    // Its base, given as the vendor's SDKs take it, in its scheme.
    let lone = "providers = { p = { formats = \"gemini-live\", base_url = \"https://x.test\" } }\nformats = []\n";
    assert!(resolve(lone).is_ok(), "{:?}", resolve(lone).err());
    let cases = [
        (
            "providers = { p = { formats = \"openai-chat\", base_url = \"http://x.test\" } }\nformats = [\"passthrough\"]\n"
                .to_owned(),
            "formats: passthrough needs exactly one provider of that format",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(resolve(&text).err().as_deref(), Some(expected), "{text}");
    }
    let both = format!("providers = {{ {realtime} }}\nformats = [\"openai-realtime\"]");
    assert!(resolve(&both).is_ok());
    // A route applies to every kind its provider serves.
    let routed = format!("{both}\n[routes.\"gpt*\"]\nto = \"realtime\"\n");
    assert!(resolve(&routed).is_ok());
}

#[tokio::test]
async fn a_route_applies_to_every_kind_its_provider_serves() {
    let text = "providers = { chat = { formats = \"openai-chat\", base_url = \"https://a.test/v1\", key = \"k\" }, asr = { formats = \"openai-transcriptions\", base_url = \"https://b.test/v1\", key = \"k\" } }\nformats = [\"openai-chat\", \"openai-transcriptions\"]\n[routes.\"voice*\"]\nto = \"asr\"\n[routes.\"voice-chat*\"]\nto = \"chat\"\n";
    let plan = plan(text).unwrap_or_else(|e| panic!("{e}"));
    let route = |kind, format, model| {
        plan.routes
            .route(kind, format, Some(model))
            .map(|r| r.provider)
    };
    // The glob reaches the provider of each kind that serves it; a kind
    // the provider does not serve falls through to the next route.
    let transcription = route(kind::TRANSCRIPTION, "openai-transcriptions", "voice-1");
    assert_eq!(transcription.as_deref(), Some("asr"));
    let chat = route(kind::CHAT, "openai-chat", "voice-1");
    assert_eq!(chat.as_deref(), Some("chat"));
}

#[tokio::test]
async fn chat_only_providers_serve_responses_and_gemini_clients_by_default() {
    for explicit in [false, true] {
        let provider = FakeOpenAi::start().await;
        let formats = if explicit {
            "formats = [\"openai-chat\"]\n"
        } else {
            ""
        };
        let config = format!(
            "{formats}providers = {{ local = {{ formats = \"openai-chat\", base_url = \"{}\", key = \"sk-test\" }} }}\n",
            provider.base_url()
        );
        let gateway = resolve(&config).unwrap_or_else(|e| panic!("gateway: {e}"));
        for (path, body, text) in [
            (
                "/v1/responses",
                r#"{"model":"llama","input":"hi"}"#,
                "/output/0/content/0/text",
            ),
            (
                "/v1beta/models/llama:generateContent",
                r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                "/candidates/0/content/parts/0/text",
            ),
        ] {
            provider.answer(Answer::text("hello"));
            let (response, _) = serve(&gateway, post(path, body)).await;
            let (status, _, body) = read_whole(response).await;
            let expected = if explicit {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            };
            assert_eq!(
                status, expected,
                "{path}, explicit formats: {explicit}: {body:?}"
            );
            if !explicit {
                let body: serde_json::Value =
                    serde_json::from_slice(&body.expect("response body")).expect("JSON");
                assert_eq!(body.pointer(text).and_then(|v| v.as_str()), Some("hello"));
            }
        }
        gateway.idle().await;
        assert_eq!(provider.requests().len(), if explicit { 0 } else { 2 });
        for request in provider.requests() {
            assert_eq!(request.path, "/v1/chat/completions");
            assert_eq!(request.object().expect("JSON")["model"], "llama");
            assert_eq!(
                request.object().expect("JSON")["messages"][0]["content"],
                "hi"
            );
        }
    }
}

#[tokio::test]
async fn responses_are_served_by_default_natively_where_a_provider_speaks_them() {
    let text = "providers = { a = { formats = [\"openai-chat\", \"openai-responses\"], base_url = \"https://a.test/v1\", auth = { type = \"bearer\", key = \"sk-test\" } }, b = { formats = \"openai-chat\", base_url = \"https://b.test/v1\", auth = { type = \"bearer\", key = \"sk-test\" } } }\n[routes.\"gpt*\"]\nto = \"a\"\n[routes.\"llama*\"]\nto = \"b\"\n";
    let (gateway, a, b) = local(text).await;
    let send = |path: &'static str, body: serde_json::Value| {
        let gateway = gateway.clone();
        async move {
            let (response, _) = serve(&gateway, post(path, body.to_string())).await;
            let (status, _, body) = read_whole(response).await;
            gateway.idle().await;
            (status, body.unwrap_or_default())
        }
    };
    // A provider that speaks Responses gets the client's own format.
    let responses = |model: &str| serde_json::json!({ "model": model, "input": "hi" });
    let (status, body) = send("/v1/responses", responses("gpt-4o-mini")).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(a.requests()[0].path, "/v1/responses");
    assert!(String::from_utf8_lossy(&body).contains("\"object\":\"response\""));
    // A chat client of the same provider keeps its own.
    let chat = serde_json::json!({ "model": "gpt-4o-mini", "messages": [{ "role": "user", "content": "hi" }] });
    assert_eq!(send("/v1/chat/completions", chat).await.0, StatusCode::OK);
    assert_eq!(a.requests()[1].path, "/v1/chat/completions");
    // One that speaks only chat is translated to.
    let (status, body) = send("/v1/responses", responses("llama-3")).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(b.requests()[0].path, "/v1/chat/completions");
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    assert_eq!(v["object"], "response");
    assert_eq!(v["output"][0]["content"][0]["text"], "b");
}

#[test]
fn a_format_served_after_passthrough_is_refused() {
    let text = "formats = [\"passthrough\", \"openai-chat\"]\n";
    assert_eq!(
        resolve(text).err().as_deref(),
        Some(
            "formats: 'openai-chat' comes after 'passthrough', which accepts every request first; serve 'passthrough' last"
        )
    );
}

#[test]
fn an_unknown_format_names_the_compiled_in_ones() {
    let text = "formats = [\"openai-chat\", \"nope\"]\n";
    let said = "formats: unknown format 'nope'; compiled-in formats: [";
    assert!(resolve(text).err().is_some_and(|e| e.starts_with(said)));
}

#[test]
fn a_gemini_call_for_an_image_another_provider_draws_is_an_images() {
    let text = "providers = { o = { vendor = \"openai\", key = \"k\" }, g = { vendor = \"gemini\", key = \"k\" } }\n";
    let plan = plan(text).unwrap_or_else(|e| panic!("{e}"));
    assert!(plan.serves("gemini-images"));
    let drawn = |model| crate::formats::drawn_elsewhere(&plan.routes, model);
    assert!(drawn("gpt-image-2"));
    // Gemini's own image model is a chat of Gemini's, as it was.
    assert!(!drawn("g/gemini-3.1-flash-image"));
    assert!(!drawn("gemini-2.5-flash"));
    assert!(!drawn("o/gpt-4o"));
}

#[test]
fn empiriolabs_is_called_at_each_of_its_apis() {
    let plan = plan("providers = { e = { vendor = \"empiriolabs\", key = \"k\" } }\n")
        .unwrap_or_else(|e| panic!("{e}"));
    let entries: Vec<(&str, &str)> = plan.upstreams[0]
        .entries
        .iter()
        .map(|e| (e.format.as_str(), e.base_url.as_str()))
        .collect();
    let api = "https://api.empiriolabs.ai/v1";
    assert_eq!(
        entries,
        [
            ("openai-chat", api),
            ("openai-responses", api),
            ("anthropic-messages", "https://api.empiriolabs.ai"),
            ("gemini-generate", "https://api.empiriolabs.ai/v1beta"),
            ("openai-images", api),
            ("openai-embeddings", api),
            ("openai-speech", api),
            ("openai-realtime", "wss://api.empiriolabs.ai/v1"),
            ("decisions", api),
            ("empiriolabs-videos", "https://api.empiriolabs.ai"),
        ]
    );
}

/// The formats and base URLs a provider of `vendor` is planned with.
fn planned(vendor: &str, more: &str) -> Vec<(String, String)> {
    let text = format!("providers = {{ p = {{ vendor = \"{vendor}\", key = \"k\"{more} }} }}\n");
    let plan = plan(&text).unwrap_or_else(|e| panic!("{e}"));
    let entries = plan.upstreams[0].entries.iter();
    entries
        .map(|e| (e.format.clone(), e.base_url.clone()))
        .collect()
}

#[test]
fn realtime_is_called_where_each_vendor_serves_it() {
    let at = |vendor: &str, more: &str, format: &str| {
        let entries = planned(vendor, more);
        let entry = entries.into_iter().find(|(f, _)| f == format);
        entry.map(|(_, base_url)| base_url)
    };
    let xai = at("xai", "", "openai-realtime");
    assert_eq!(xai.as_deref(), Some("wss://api.x.ai/v1"));
    // Azure's is at its resource, as its chat is, in the session's scheme.
    let resource = ", base_url = \"https://r.test/openai/v1\"";
    let azure = at("azure", resource, "openai-realtime");
    assert_eq!(azure.as_deref(), Some("wss://r.test/openai/v1"));
    let qwen = at("qwen", "", "openai-realtime-beta");
    assert_eq!(
        qwen.as_deref(),
        Some("wss://dashscope-intl.aliyuncs.com/api-ws/v1")
    );
}

#[test]
fn azure_realtime_takes_its_key_in_api_key() {
    let text = "providers = { az = { vendor = \"azure\", base_url = \"https://r.test/openai/v1\", key = \"a\", formats = [\"openai-realtime\"] } }\n";
    let plan = plan(text).unwrap_or_else(|e| panic!("{e}"));
    let parts = plan.upstreams[0].provider.parts().unwrap_or_default();
    let headers = parts.first().map(|p| p.headers.clone()).unwrap_or_default();
    assert_eq!(
        headers.get("api-key").and_then(|v| v.to_str().ok()),
        Some("a")
    );
    assert!(!headers.contains_key("authorization"));
}

#[test]
fn omni_is_served_to_its_clients() {
    let text =
        "providers = { g = { vendor = \"gemini\", key = \"k\" } }\nformats = [\"gemini-omni\"]\n";
    let served = plan(text).map(|p| p.serve);
    assert_eq!(served, Ok(vec!["gemini-omni".to_owned()]));
}

#[test]
fn openrouter_videos_are_called_at_its_api_and_spoken_by_no_client() {
    let text = "providers = { o = { vendor = \"openrouter\", key = \"k\" } }\n";
    let plan = plan(text).unwrap_or_else(|e| panic!("{e}"));
    let videos = plan.upstreams[0]
        .entries
        .iter()
        .find(|e| e.format == "openrouter-videos");
    let base = videos.map(|e| e.base_url.as_str());
    assert_eq!(base, Some("https://openrouter.ai/api/v1"));
    assert!(!plan.serves("openrouter-videos"));
}

#[test]
fn an_empty_key_is_refused_and_keys_are_trimmed() {
    let one = "providers = { p = { formats = \"openai-chat\", base_url = \"http://x.test\" } }\n";
    for keys in ["['']", "['  ']"] {
        assert_eq!(
            plan(&format!("{one}client_keys = {keys}")).err().as_deref(),
            Some("client_keys: a key is empty"),
            "{keys}"
        );
    }
    let trimmed = plan(&format!("{one}client_keys = [\" gk \"]\n"))
        .map(|p| p.keys.into_iter().map(|c| c.key).collect::<Vec<_>>());
    assert_eq!(trimmed, Ok(vec!["gk".to_owned()]));
    let empty_provider_key = "providers = { p = { formats = \"openai-chat\", base_url = \"http://x.test\", key = \"\" } }\n";
    assert_eq!(
        plan(empty_provider_key).err().as_deref(),
        Some("provider 'p': a key is empty")
    );
    let keyless =
        "providers = { p = { formats = \"openai-chat\", base_url = \"http://x.test\" } }\n";
    assert!(plan(keyless).is_ok_and(|p| !p.upstreams[0].own_key));
    let empty_auth = "providers = { p = { formats = \"openai-chat\", base_url = \"http://x.test\", auth = { type = \"bearer\", key = \" \" } } }\n";
    assert_eq!(
        plan(empty_auth).err().as_deref(),
        Some("provider 'p': a key is empty")
    );
}

#[test]
fn a_config_without_providers_is_refused() {
    assert_eq!(
        plan("providers = {  }\n").err().as_deref(),
        Some(
            "providers: none configured; add one, such as `[providers.openai]` with `vendor = 'openai'`"
        )
    );
}

#[test]
fn a_provider_name_is_letters_digits_and_a_little_punctuation() {
    for name in ["'a/b'", "'a~b'", "'a:b'", "'a b'", "''"] {
        let text = format!(
            "providers = {{ {name} = {{ formats = \"openai-chat\", base_url = \"http://x.test\" }} }}\n"
        );
        let said = plan(&text).err().unwrap_or_default();
        assert!(said.ends_with("(no '/', '~' or ':')"), "{name}: {said}");
    }
    let fine = "providers = { \"my-gw_2.0\" = { formats = \"openai-chat\", base_url = \"http://x.test\" } }\n";
    assert!(plan(fine).is_ok());
}

#[test]
fn a_listed_model_name_with_a_slash_goes_whole_to_its_lister() {
    let plan = plan(
        "providers = { openai = { vendor = \"openai\", key = \"sk\" }, deepseek = { vendor = \"deepseek\", key = \"sk\" }, together = { vendor = \"together\", key = \"sk\" } }\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let listed = ["deepseek-ai/DeepSeek-V3", "openai/gpt-oss-120b"];
    (plan.routes.catalog()).set("together", listed.map(respan_gateway_sdk::Model::new));
    let to = |model: &str| {
        let route = plan.routes.route(kind::CHAT, "openai-chat", Some(model));
        route.map(|r| (r.provider, r.model.unwrap_or_default()))
    };
    let sent = |provider: &str, model: &str| Some((provider.to_owned(), model.to_owned()));
    let whole = "deepseek-ai/DeepSeek-V3";
    assert_eq!(to(whole), sent("together", whole), "not deepseek");
    // A configured provider's name comes first, and is taken off.
    assert_eq!(to("openai/gpt-oss-120b"), sent("openai", "gpt-oss-120b"));
    assert_eq!(
        to("together/openai/gpt-oss-120b"),
        sent("together", "openai/gpt-oss-120b")
    );
    // Unlisted and naming no provider: the default, sent the whole name.
    let unlisted = "meta-llama/Llama-3.3-70B";
    assert_eq!(to(unlisted), sent("openai", unlisted));
}

/// Two providers `a` and `b`, and `route` for `gpt-x`; `a` answers
/// `first`, `b` answers `b`.
async fn routed(route: &str, first: Answer) -> (Gateway, FakeOpenAi, FakeOpenAi) {
    let a = FakeOpenAi::start().await;
    let b = FakeOpenAi::start().await;
    a.answer(first);
    b.answer(Answer::text("b"));
    let text = format!(
        "{}[routes.\"gpt-x\"]\n{route}\n",
        TWO.replace("https://a.test/v1", &a.base_url())
            .replace("https://b.test/v1", &b.base_url())
    );
    let gateway = resolve(&text).unwrap_or_else(|e| panic!("gateway: {e}"));
    (gateway, a, b)
}

struct RefuseLocally;

#[respan_gateway_core::async_trait]
impl respan_gateway_core::Plugin for RefuseLocally {
    async fn on_provider(&self, _: &mut respan_gateway_core::ProviderContext) -> Result<(), Fault> {
        Err(Fault::internal("local plugin failed"))
    }
}

async fn failed_request(gateway: &Gateway) {
    let body = r#"{"model":"gpt-x","messages":[{"role":"user","content":"hi"}]}"#;
    let (response, _) = serve(gateway, post("/v1/chat/completions", body)).await;
    let (status, _, _) = read_whole(response).await;
    assert!(status.is_server_error());
    gateway.idle().await;
}

#[tokio::test]
async fn a_gateway_fault_does_not_cool_a_provider() {
    let route = "to = [\"a\", \"b\"]\nfallback = false";
    let (gateway, a, b) = routed(route, Answer::text("a")).await;
    let refusing = gateway.clone().plugin(RefuseLocally);
    for _ in 0..3 {
        failed_request(&refusing).await;
    }
    assert!(a.requests().is_empty() && b.requests().is_empty());

    request(&gateway, "gpt-x").await;
    assert_eq!(models_asked(&a), ["gpt-x"]);
    assert!(b.requests().is_empty());
}

#[tokio::test]
async fn a_gateway_fault_preserves_a_provider_failure_streak() {
    let route = "to = [\"a\", \"b\"]\nfallback = false";
    let (gateway, a, b) = routed(route, Answer::error(503)).await;
    a.answer(Answer::error(503));
    a.answer(Answer::error(503));
    let refusing = gateway.clone().plugin(RefuseLocally);

    failed_request(&gateway).await;
    failed_request(&gateway).await;
    failed_request(&refusing).await;
    failed_request(&gateway).await;
    assert_eq!(a.requests().len(), 3);
    assert!(b.requests().is_empty());

    request(&gateway, "gpt-x").await;
    assert_eq!(a.requests().len(), 3);
    assert_eq!(models_asked(&b), ["gpt-x"]);
}

#[tokio::test]
async fn a_route_falls_back_to_its_next_candidate() {
    let refused = Answer::error(503).message("overloaded");
    let (gateway, a, b) = routed("to = [\"a\", \"b/gpt-y\"]", refused).await;
    request(&gateway, "gpt-x").await;
    assert_eq!(models_asked(&a), ["gpt-x"]);
    assert_eq!(models_asked(&b), ["gpt-y"], "the candidate's own model");
}

#[tokio::test]
async fn a_route_without_fallback_retries_its_first_alone() {
    let route = "to = [\"a\", \"b\"]\nfallback = false\ntries = 2\nbackoff = \"1ms\"";
    // `a` refuses once, then answers.
    let (gateway, a, b) = routed(route, Answer::error(503)).await;
    request(&gateway, "gpt-x").await;
    assert_eq!((a.requests().len(), b.requests().len()), (2, 0));
}

#[tokio::test]
async fn a_hedged_route_takes_whichever_candidate_answers() {
    let route = "to = [\"a\", \"b\"]\nhedge = \"0s\"";
    let (gateway, _, b) = routed(route, Answer::error(503)).await;
    request(&gateway, "gpt-x").await;
    assert_eq!(b.requests().len(), 1);
}

#[test]
fn duplicate_route_targets_are_refused_whatever_their_weights() {
    for target in ["a", "a/model"] {
        for pick in ["first", "weighted"] {
            for (first, second) in [(1, 1), (1, 2), (2, 1), (2, 2), (2, 3)] {
                let text = format!(
                    "{TWO}[routes.smart]\npick = \"{pick}\"\nto = [{{ target = \"{target}\", weight = {first} }}, {{ target = \"{target}\", weight = {second} }}]\n"
                );
                assert_eq!(
                    plan(&text).err(),
                    Some(format!("routes: smart: to: '{target}' is listed twice")),
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn distinct_route_targets_keep_their_weights() {
    for (first, second) in [("a", "b"), ("a/one", "a/two"), ("a/one", "b/one")] {
        let text = format!(
            "{TWO}[routes.smart]\npick = \"weighted\"\nto = [{{ target = \"{first}\", weight = 2 }}, {{ target = \"{second}\", weight = 3 }}]\n"
        );
        let plan = plan(&text).unwrap_or_else(|e| panic!("{text}\n{e}"));
        let targets: Vec<_> = plan.routes.rules()[0]
            .to
            .iter()
            .map(|c| (c.to_string(), c.weight))
            .collect();
        assert_eq!(targets, [(first.to_owned(), 2), (second.to_owned(), 3)]);
    }
}

#[test]
fn bad_routes_and_retired_settings_are_errors() {
    let cases = [
        (
            "to = [\"b\", \"b\"]",
            "routes: gpt-x: to: 'b' is listed twice",
        ),
        ("to = []", "routes: gpt-x: to: names no provider"),
        (
            "to = \"a/\"",
            "routes: gpt-x: to: 'a/' names no model after the '/'",
        ),
        ("to = \"a\"\ntries = 0", "routes: gpt-x: tries: 0; 1 to 10"),
        (
            "to = \"a\"\nbackoff = \"5s\"\nmax_backoff = \"1s\"",
            "routes: gpt-x: backoff: 5s is longer than max_backoff: 1s",
        ),
        (
            "to = \"a\"\nwhen = { clients = [\"ops\"] }",
            "routes: gpt-x: when: clients: unknown client key 'ops'; named keys: []",
        ),
        (
            "to = \"a\"\nwhen = { kinds = [\"chatt\"] }",
            "routes: gpt-x: when: kinds: unknown kind 'chatt'; kinds: [",
        ),
    ];
    for (route, expected) in cases {
        let text = format!("{TWO}[routes.\"gpt-x\"]\n{route}\n");
        let said = resolve(&text).err().unwrap_or_default();
        assert!(said.starts_with(expected), "{text}\n{said}");
    }
    for (plugins, now) in [
        ("routing = { models = [] }", "the top-level `routes`"),
        ("fallback = { after = { a = [\"b\"] } }", "a route's own"),
        ("hedge = { after = { a = [\"b\"] } }", "`hedge = \"200ms\"`"),
    ] {
        let text = format!("{TWO}plugins = {{ {plugins} }}\n");
        let said = resolve(&text).err().unwrap_or_default();
        assert!(said.contains(now), "{text}\n{said}");
    }
    let text = format!("{TWO}[mcp.files]\ncommand = \"npx\"\n");
    let said = resolve(&text).err().unwrap_or_default();
    assert!(said.contains("`[tools.github]`"), "{text}\n{said}");
}

#[tokio::test]
async fn a_vendor_sends_a_chat_to_a_model_its_chat_format_refuses_in_another() {
    let text = "providers = { a = { vendor = \"openai\", base_url = \"https://a.test/v1\", key = \"k\" } }\nformats = [\"openai-chat\"]\n";
    let (gateway, a, _) = local(text).await;
    // gpt-5.4 and later offered function tools, and a model only Responses
    // serves, whatever the chat carries.
    let tools = serde_json::json!([{ "type": "function", "function": { "name": "f", "parameters": { "type": "object" } } }]);
    for (model, offers, path) in [
        ("gpt-5-mini", true, "/v1/chat/completions"),
        ("gpt-6-luna", false, "/v1/chat/completions"),
        ("gpt-6-luna", true, "/v1/responses"),
        ("o3-pro", false, "/v1/responses"),
    ] {
        a.answer(Answer::text("a"));
        let mut body = serde_json::json!({ "model": model, "messages": [{ "role": "user", "content": "hi" }] });
        if offers {
            body["tools"] = tools.clone();
        }
        let (response, _) = serve(&gateway, post("/v1/chat/completions", body.to_string())).await;
        let (status, _, body) = read_whole(response).await;
        gateway.idle().await;
        assert_eq!(status, StatusCode::OK, "{model}: {body:?}");
        let v: serde_json::Value =
            serde_json::from_slice(&body.unwrap_or_default()).unwrap_or_default();
        assert_eq!(
            v["object"], "chat.completion",
            "{model}: answered in the client's format"
        );
        assert_eq!(
            a.requests().last().map(|r| r.path.clone()).as_deref(),
            Some(path),
            "{model}"
        );
    }
}

#[tokio::test]
async fn azure_decisions_uses_the_reserved_path_and_api_key() {
    use axum::{Json, Router, extract::State, routing::post as route_post};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    type Captured = Arc<Mutex<Vec<(http::HeaderMap, Value)>>>;
    async fn fake(
        State(seen): State<Captured>,
        headers: http::HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        // An answer per question, echoing its name, as Azure answers.
        let answers: Vec<Value> = (body["questions"].as_array().into_iter().flatten())
            .map(|q| json!({"type": "predicate", "name": q["name"], "probability": 0.7}))
            .collect();
        seen.lock().expect("capture").push((headers, body));
        Json(
            json!({"model":"deployment", "answers": answers, "usage":{"input_tokens":4,"output_tokens":0}}),
        )
    }
    let seen: Captured = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let addr = listener.local_addr().expect("address");
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/prefix/openai/v1/decisions", route_post(fake))
                .with_state(seen.clone()),
        )
        .into_future(),
    );
    for order in [
        "\"decisions\", \"openai-decisions\"",
        "\"openai-decisions\", \"decisions\"",
    ] {
        let text = format!(
            "providers = {{ azure = {{ vendor = \"azure\", base_url = \"http://{addr}/prefix/openai/v1\", key = \"provider-secret\", formats = [\"openai-decisions\"] }} }}\nformats = [{order}]\n"
        );
        let gateway = resolve(&text).expect("gateway");
        let body = json!({"model":"azure/deployment","input":"hello","questions":[{"type":"predicate","instructions":"is it true?"}]});
        let mut request = post("/openai/v1/decisions", body.to_string());
        request.headers_mut().insert(
            "authorization",
            "Bearer client-secret".parse().expect("header"),
        );
        let (resp, _) = serve(&gateway, request).await;
        let (status, _, body) = read_whole(resp).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        let result: Value = serde_json::from_slice(&body.expect("response body")).expect("json");
        assert_eq!(result["answers"][0]["probability"], 0.7);
        let bad = json!({"model":"azure/deployment", "state":"hello", "questions":{}});
        let (resp, _) = serve(&gateway, post("/openai/v1/decisions", bad.to_string())).await;
        assert_eq!(read_whole(resp).await.0, StatusCode::BAD_REQUEST);
        // A client of `decisions` is asked of Azure in its contract.
        let legacy = json!({"model":"azure/deployment", "state":"hello", "questions":{"spam":{"type":"noul","instructions":"Is it spam?"}}});
        let (resp, _) = serve(&gateway, post("/v1/decisions", legacy.to_string())).await;
        let (status, _, body) = read_whole(resp).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        let result: Value = serde_json::from_slice(&body.expect("response body")).expect("json");
        assert_eq!(result["answers"]["spam"]["noul"], 0.7);
        gateway.idle().await;
    }
    {
        let captured = seen.lock().expect("capture");
        assert_eq!(captured.len(), 4);
        for (headers, body) in captured.iter() {
            assert_eq!(
                headers.get("api-key").and_then(|v| v.to_str().ok()),
                Some("provider-secret")
            );
            assert!(headers.get("authorization").is_none());
            assert_eq!(body["model"], "deployment");
        }
    }
    server.abort();
}

#[tokio::test]
async fn gemini_decisions_use_the_goog_key_and_answer_each_contract_in_its_own() {
    use axum::{Json, Router, extract::State, routing::post as route_post};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    type Captured = Arc<Mutex<Vec<(http::HeaderMap, Value)>>>;
    async fn fake(
        State(seen): State<Captured>,
        headers: http::HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let answers: serde_json::Map<String, Value> = (body["questions"].as_object())
            .into_iter()
            .flatten()
            .map(|(id, _)| {
                (
                    id.clone(),
                    json!({"type": "noul", "noul": 0.7, "confidence": 0.7}),
                )
            })
            .collect();
        seen.lock().expect("capture").push((headers, body));
        Json(
            json!({"answers": answers, "usage": {"total_input_tokens": 4, "total_output_tokens": 0}}),
        )
    }
    let seen: Captured = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let addr = listener.local_addr().expect("address");
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/v1beta/decisions", route_post(fake))
                .with_state(seen.clone()),
        )
        .into_future(),
    );
    let text = format!(
        "providers = {{ g = {{ vendor = \"gemini\", base_url = \"http://{addr}/v1beta\", key = \"provider-secret\", formats = [\"gemini-decisions\"] }} }}\nformats = [\"gemini-decisions\", \"decisions\", \"openai-decisions\"]\n"
    );
    let gateway = resolve(&text).expect("gateway");
    let asked = json!({"model":"g/gemini-decision-1","input":"hello","questions":{"spam":{"type":"noul","instructions":"Is it spam?"}}});
    let (resp, _) = serve(&gateway, post("/v1beta/decisions", asked.to_string())).await;
    let (status, _, body) = read_whole(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let result: Value = serde_json::from_slice(&body.expect("response body")).expect("json");
    assert_eq!(result["answers"]["spam"]["noul"], 0.7);
    assert_eq!(result["usage"]["total_input_tokens"], 4);
    // A client of `decisions` is asked of Google in its contract.
    let legacy = json!({"model":"g/gemini-decision-1","state":"hello","questions":{"spam":{"type":"noul","instructions":"Is it spam?"}}});
    let (resp, _) = serve(&gateway, post("/v1/decisions", legacy.to_string())).await;
    let (status, _, body) = read_whole(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let result: Value = serde_json::from_slice(&body.expect("response body")).expect("json");
    assert_eq!(result["answers"]["spam"]["noul"], 0.7);
    // An `openai-decisions` client sending an inline MP4 is translated to a Gemini video block.
    let openai_video = json!({
        "model": "g/gemini-decision-2",
        "input": [{"role": "user", "content": [
            {"type": "input_text", "text": "watch"},
            {"type": "input_file", "file_data": "data:video/mp4;base64,AAAA"},
        ]}],
        "questions": [{"type": "predicate", "name": "spam", "instructions": "Is it spam?"}],
    });
    let (resp, _) = serve(
        &gateway,
        post("/openai/v1/decisions", openai_video.to_string()),
    )
    .await;
    let (status, _, body) = read_whole(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let result: Value = serde_json::from_slice(&body.expect("response body")).expect("json");
    assert_eq!(result["answers"][0]["probability"], 0.7);
    // A `gemini-decisions` client sending an inline MP4 preserves the video block.
    let gemini_video = json!({
        "model": "g/gemini-decision-2",
        "input": [
            {"type": "text", "text": "watch"},
            {"type": "video", "data": "AAAA", "mime_type": "video/mp4"},
        ],
        "questions": {"spam": {"type": "noul", "instructions": "Is it spam?"}},
    });
    let (resp, _) = serve(
        &gateway,
        post("/v1beta/decisions", gemini_video.to_string()),
    )
    .await;
    let (status, _, body) = read_whole(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    gateway.idle().await;
    {
        let captured = seen.lock().expect("capture");
        assert_eq!(captured.len(), 4);
        for (headers, _) in captured.iter() {
            let key = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok());
            assert_eq!(key, Some("provider-secret"));
            assert!(headers.get("authorization").is_none());
        }
        assert_eq!(captured[1].1["input"], "hello");
        assert_eq!(captured[0].1["model"], "gemini-decision-1");
        assert_eq!(
            captured[2].1["input"],
            json!([
                {"type": "text", "text": "watch"},
                {"type": "video", "data": "AAAA", "mime_type": "video/mp4"},
            ])
        );
        assert_eq!(captured[3].1["input"], captured[2].1["input"]);
    }
    server.abort();
}

#[tokio::test]
async fn openai_decisions_go_to_openai_with_a_bearer_key() {
    use axum::{Json, Router, extract::State, routing::post as route_post};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    type Captured = Arc<Mutex<Vec<(http::HeaderMap, Value)>>>;
    async fn fake(
        State(seen): State<Captured>,
        headers: http::HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let answers: Vec<Value> = (body["questions"].as_array().into_iter().flatten())
            .map(|q| json!({"type": "predicate", "name": q["name"], "probability": 0.7}))
            .collect();
        seen.lock().expect("capture").push((headers, body));
        Json(
            json!({"model":"gpt-6-luna", "answers": answers, "usage":{"input_tokens":4,"output_tokens":0}}),
        )
    }
    let seen: Captured = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let addr = listener.local_addr().expect("address");
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/v1/decisions", route_post(fake))
                .with_state(seen.clone()),
        )
        .into_future(),
    );
    let text = format!(
        "providers = {{ openai = {{ vendor = \"openai\", base_url = \"http://{addr}/v1\", key = \"provider-secret\", formats = [\"openai-decisions\"] }} }}\nformats = [\"openai-decisions\"]\n"
    );
    let gateway = resolve(&text).expect("gateway");
    let body = json!({"model":"openai/gpt-6-luna","input":"hello","questions":[{"type":"predicate","instructions":"is it true?"}]});
    let (resp, _) = serve(&gateway, post("/openai/v1/decisions", body.to_string())).await;
    let (status, _, body) = read_whole(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let result: Value = serde_json::from_slice(&body.expect("response body")).expect("json");
    assert_eq!(result["answers"][0]["probability"], 0.7);
    gateway.idle().await;
    {
        let captured = seen.lock().expect("capture");
        let [(headers, body)] = captured.as_slice() else {
            panic!("one call: {captured:?}");
        };
        assert_eq!(
            headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer provider-secret")
        );
        assert!(headers.get("api-key").is_none());
        assert_eq!(body["model"], "gpt-6-luna");
    }
    server.abort();
}

#[tokio::test]
async fn fireworks_answers_each_decision_contract_in_its_own() {
    use axum::{Json, Router, extract::State, routing::post as route_post};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    type Captured = Arc<Mutex<Vec<(&'static str, http::HeaderMap, Value)>>>;
    async fn system_one(
        State(seen): State<Captured>,
        headers: http::HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        seen.lock()
            .expect("capture")
            .push(("/systemone", headers, body));
        Json(
            json!({"model":"accounts/fireworks/models/rune", "answers":{"q1":{"type":"noul","noul":0.9}}, "usage":{"input_tokens":4,"output_tokens":0}}),
        )
    }
    async fn openai(
        State(seen): State<Captured>,
        headers: http::HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let answers: Vec<Value> = (body["questions"].as_array().into_iter().flatten())
            .map(|q| json!({"type": "predicate", "name": q["name"], "probability": 0.7}))
            .collect();
        seen.lock()
            .expect("capture")
            .push(("/decisions", headers, body));
        Json(
            json!({"model":"accounts/fireworks/models/rune", "answers": answers, "usage":{"input_tokens":4,"output_tokens":0}}),
        )
    }
    let seen: Captured = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let addr = listener.local_addr().expect("address");
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/inference/v1/systemone", route_post(system_one))
                .route("/inference/v1/decisions", route_post(openai))
                .with_state(seen.clone()),
        )
        .into_future(),
    );
    let text = format!(
        "providers = {{ fireworks = {{ vendor = \"fireworks\", base_url = \"http://{addr}/inference/v1\", key = \"provider-secret\" }} }}\nformats = [\"decisions\", \"openai-decisions\"]\n"
    );
    let gateway = resolve(&text).expect("gateway");
    let model = "fireworks/accounts/fireworks/models/rune";
    let asked = json!({"model": model, "state":"hello", "questions":{"q1":{"type":"noul","instructions":"is it true?","criteria":{"true":"yes","false":"no"}}}});
    let (resp, _) = serve(&gateway, post("/v1/decisions", asked.to_string())).await;
    let (status, _, body) = read_whole(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let result: Value = serde_json::from_slice(&body.expect("response body")).expect("json");
    assert_eq!(result["answers"]["q1"]["noul"], 0.9);
    let asked = json!({"model": model, "input":"hello", "questions":[{"type":"predicate","instructions":"is it true?"}]});
    let (resp, _) = serve(&gateway, post("/openai/v1/decisions", asked.to_string())).await;
    let (status, _, body) = read_whole(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let result: Value = serde_json::from_slice(&body.expect("response body")).expect("json");
    assert_eq!(result["answers"][0]["probability"], 0.7);
    gateway.idle().await;
    {
        let captured = seen.lock().expect("capture");
        let [(first, headers, body), (second, _, _)] = captured.as_slice() else {
            panic!("two calls: {captured:?}");
        };
        assert_eq!((*first, *second), ("/systemone", "/decisions"));
        assert_eq!(
            headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer provider-secret")
        );
        assert_eq!(body["model"], "accounts/fireworks/models/rune");
        assert_eq!(body["questions"]["q1"]["criteria"]["true"], "yes");
    }
    server.abort();
}

/// Sends one chat request for `gpt-x` to the app of `text`: what the client
/// got, and the provider the request log names for it.
async fn logged(text: &str) -> (StatusCode, String, serde_json::Value) {
    use tower::ServiceExt;
    let mut config = Config::parse(text).unwrap_or_else(|e| panic!("{e}"));
    config.plugins.routing.listings.get_or_insert(false);
    let app = App::new(config).unwrap_or_else(|e| panic!("{e}"));
    let whole = async |req: http::Request<axum::body::Body>| {
        let resp = app
            .router()
            .oneshot(req)
            .await
            .unwrap_or_else(|n| match n {});
        let status = resp.status();
        let bytes = BodyExt::collect(resp.into_body())
            .await
            .map(|b| b.to_bytes());
        let body = String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned();
        (status, body)
    };
    let body = serde_json::json!({
        "model": "gpt-x",
        "messages": [{"role": "user", "content": "hi"}]
    });
    let req = http::Request::post("/v1/chat/completions")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap_or_else(|e| panic!("{e}"));
    let (status, body) = whole(req).await;
    app.gateway().idle().await;
    let req = http::Request::get("/ui/api/requests")
        .header("host", "localhost")
        .body(axum::body::Body::empty())
        .unwrap_or_else(|e| panic!("{e}"));
    let (_, log) = whole(req).await;
    let log: serde_json::Value = serde_json::from_str(&log).unwrap_or_default();
    (status, body, log["requests"][0]["provider"].clone())
}

/// The request log names the provider whose answer the client got, not a
/// hedged race's loser that started after it.
#[tokio::test]
async fn a_hedged_request_is_logged_under_the_provider_that_answered() {
    let a = FakeOpenAi::start().await;
    let b = FakeOpenAi::start().await;
    // `a` answers at 300 ms; `b`, started 50 ms in, would take 5 s.
    a.answer(Answer::text("a").delay_first(300));
    b.answer(Answer::text("b").delay_first(5_000));
    let text = format!(
        "{}[routes.\"gpt-x\"]\nto = [\"a\", \"b\"]\nhedge = \"50ms\"\n",
        TWO.replace("https://a.test/v1", &a.base_url())
            .replace("https://b.test/v1", &b.base_url())
    );
    let (status, body, provider) = logged(&text).await;
    assert_eq!(status, StatusCode::OK);
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    assert_eq!(answer["choices"][0]["message"]["content"], "a", "{body}");
    assert_eq!(provider, "a");
}

/// The request log names the provider whose answer the client got, not a
/// fallback that could not be reached after it.
#[tokio::test]
async fn a_fallback_that_never_answered_is_not_logged_as_the_provider() {
    let a = FakeOpenAi::start().await;
    a.answer(Answer::error(503).message("a is down"));
    // Nothing listens on `b`: a port freed as soon as it is found.
    let gone = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap_or_else(|e| panic!("{e}"));
    let text = format!(
        "{}[routes.\"gpt-x\"]\nto = [\"a\", \"b\"]\n",
        TWO.replace("https://a.test/v1", &a.base_url())
            .replace("https://b.test/v1", &format!("http://{gone}/v1"))
    );
    let (status, body, provider) = logged(&text).await;
    // The client gets `a`'s own refusal, preferred over `b`'s failure to connect.
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("a is down"), "{body}");
    assert_eq!(provider, "a");
}

#[tokio::test]
async fn a_segmentation_goes_to_its_provider_from_its_own_path() {
    use axum::{Json, Router, extract::State, routing::post as route_post};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    type Captured = Arc<Mutex<Vec<Value>>>;
    async fn fake(State(seen): State<Captured>, Json(body): Json<Value>) -> Json<Value> {
        seen.lock().expect("capture").push(body);
        let content = json!([{"type": "output_text", "text": "<0f>0<|box;x1=1|>"}]);
        Json(json!({"object": "response", "status": "completed",
            "output": [{"type": "message", "content": content}],
            "usage": {"images_processed": 1}}))
    }
    let seen: Captured = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let addr = listener.local_addr().expect("address");
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/v1/responses", route_post(fake))
                .with_state(seen.clone()),
        )
        .into_future(),
    );
    let text = format!(
        "providers = {{ meta = {{ formats = \"meta-segmentations\", base_url = \"http://{addr}/v1\", key = \"provider-secret\" }} }}\nformats = [\"meta-segmentations\", \"openai-responses\"]\n"
    );
    let gateway = resolve(&text).expect("gateway");
    let image = json!({"type": "input_image", "image_url": "https://a.example/i.png"});
    let content = json!([{"type": "input_text", "text": "dog"}, image]);
    let body = json!({"model": "meta/sam-3.1", "metadata": {"mask_encoding": "one_bit"},
        "input": [{"type": "message", "role": "user", "content": content}]});
    let (resp, _) = serve(&gateway, post("/meta/v1/responses", body.to_string())).await;
    let (status, _, answer) = read_whole(resp).await;
    assert_eq!(status, StatusCode::OK, "{answer:?}");
    let answer: Value = serde_json::from_slice(&answer.expect("response body")).expect("json");
    assert_eq!(answer["usage"]["images_processed"], 1);
    gateway.idle().await;
    {
        let captured = seen.lock().expect("capture");
        let [call] = captured.as_slice() else {
            panic!("one call: {captured:?}");
        };
        assert_eq!(call["model"], "sam-3.1");
        assert_eq!(call["metadata"]["mask_encoding"], "one_bit");
        assert_eq!(call["input"], body["input"]);
    }
    server.abort();
}

#[tokio::test]
async fn a_meta_realtime_session_takes_its_key_in_its_first_frame() {
    use futures::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::{accept_hdr_async, connect_async, tungstenite::Message as Ws};

    type Seen = Arc<Mutex<(Option<String>, Vec<Value>)>>;
    let seen: Seen = Arc::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("address");
    let seen_srv = seen.clone();
    let server = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let mut auth_header = None;
        let ws = accept_hdr_async(stream, |req: &Request, res: Response| {
            auth_header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            Ok(res)
        })
        .await
        .expect("accept");
        seen_srv.lock().expect("seen").0 = auth_header;
        let (mut tx, mut rx) = ws.split();
        let Some(Ok(Ws::Text(first))) = rx.next().await else {
            panic!("missing handshake");
        };
        let handshake: Value = serde_json::from_str(&first).expect("handshake json");
        seen_srv.lock().expect("seen").1.push(handshake);
        let created = json!({
            "event_id": "srv-1",
            "type": "session.created",
            "message": { "type": "session.created", "session": { "id": "sess-1" } }
        });
        tx.send(Ws::Text(created.to_string().into()))
            .await
            .expect("send created");
        while let Some(Ok(msg)) = rx.next().await {
            if let Ws::Text(text) = msg {
                let frame: Value = serde_json::from_str(&text).expect("frame json");
                let is_create = frame["type"] == "response.create";
                seen_srv.lock().expect("seen").1.push(frame);
                if is_create {
                    let done = json!({
                        "event_id": "srv-2",
                        "type": "response.done",
                        "message": { "type": "response.done", "response": { "id": "resp-1", "status": "completed" } }
                    });
                    tx.send(Ws::Text(done.to_string().into()))
                        .await
                        .expect("send done");
                    break;
                }
            }
        }
    });

    let text = format!(
        "providers = {{ meta = {{ formats = \"meta-realtime\", base_url = \"ws://{addr}/v1\", key = \"provider-secret\" }} }}\n"
    );
    let config = Config::parse(&text).expect("config");
    let app = App::new(config).expect("gateway");
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.expect("gw listener");
    let gw_addr = gw_listener.local_addr().expect("gw addr");
    let gw_srv = tokio::spawn(async move {
        let _ = app.serve(gw_listener, std::future::pending()).await;
    });

    let url = format!("ws://{gw_addr}/v1/voice/realtime?model=muse-realtime-voice-1.0");
    let (mut client, _) = connect_async(&url).await.expect("connect");
    let open = json!({
        "authorization": { "access_token": "client-dummy" },
        "model": "muse-realtime-voice-1.0",
        "session": { "instructions": "Be brief." }
    });
    client
        .send(Ws::Text(open.to_string().into()))
        .await
        .expect("send open");
    let Some(Ok(Ws::Text(created))) = client.next().await else {
        panic!("missing created");
    };
    let created: Value = serde_json::from_str(&created).expect("created json");
    assert_eq!(created["type"], "session.created");

    let req = json!({
        "event_id": "cli-1",
        "type": "response.create",
        "message": { "type": "response.create" }
    });
    client
        .send(Ws::Text(req.to_string().into()))
        .await
        .expect("send create");
    let Some(Ok(Ws::Text(done))) = client.next().await else {
        panic!("missing done");
    };
    let done: Value = serde_json::from_str(&done).expect("done json");
    assert_eq!(done["type"], "response.done");
    let _ = client.close(None).await;

    let (auth_header, frames) = {
        let guard = seen.lock().expect("seen");
        (guard.0.clone(), guard.1.clone())
    };
    assert_eq!(auth_header, None);
    assert_eq!(
        frames[0]["authorization"]["access_token"],
        "provider-secret"
    );
    assert_eq!(frames[0]["model"], "muse-realtime-voice-1.0");
    assert_eq!(frames[1]["type"], "response.create");

    server.abort();
    gw_srv.abort();
}

#[test]
fn gemini_routes_duplex_models_to_live_interactions() {
    let plan = plan("providers = { gemini = { vendor = \"gemini\", key = \"AIza\" } }\n")
        .unwrap_or_else(|e| panic!("{e}"));
    let route = |format, model| plan.routes.route(kind::REALTIME, format, Some(model));
    assert_eq!(
        route("openai-realtime", "gemini-live-duplex-1")
            .expect("duplex route")
            .internal,
        "gemini:gemini-live-interactions"
    );
    assert_eq!(
        route("gemini-live-interactions", "gemini-live-1")
            .expect("interactions route")
            .internal,
        "gemini:gemini-live-interactions"
    );
    assert_eq!(
        route("openai-realtime", "gemini-live-1")
            .expect("bidi route")
            .internal,
        "gemini:gemini-live"
    );
    assert_eq!(
        route("openai-realtime", "gemini-4-live")
            .expect("gemini-4-live route")
            .internal,
        "gemini:gemini-live"
    );
}

/// Each call of a conversation's request asks for its reasoning encrypted
/// only if the model it is sent has reasoning, as a GPT before GPT-5 refuses
/// the ask: a route's fallback, sent another model than its first, is asked
/// by its own model.
#[tokio::test]
async fn a_conversations_call_asks_only_a_model_with_reasoning_for_it_encrypted() {
    use serde_json::{Value, json};
    const ASK: &str = "reasoning.encrypted_content";
    for (first, second) in [("gpt-5", "gpt-4o-mini"), ("gpt-4o-mini", "gpt-5")] {
        let a = FakeOpenAi::start().await;
        let b = FakeOpenAi::start().await;
        let text = format!(
            "providers = {{ a = {{ formats = \"openai-responses\", base_url = \"{}\", auth = {{ type = \"bearer\", key = \"sk-test\" }} }}, b = {{ formats = \"openai-responses\", base_url = \"{}\", auth = {{ type = \"bearer\", key = \"sk-test\" }} }} }}\n[routes.\"smart\"]\nto = [\"a/{first}\", \"b/{second}\"]\n",
            a.base_url(),
            b.base_url(),
        );
        let gateway = resolve(&text).unwrap_or_else(|e| panic!("gateway: {e}"));
        let made = json!({"items": [{"role": "user", "content": "I am in Europe."}]});
        let (response, _) = serve(&gateway, post("/v1/conversations", made.to_string())).await;
        let (_, _, made) = read_whole(response).await;
        let made: Value = serde_json::from_slice(&made.expect("a body")).expect("json");
        a.answer(Answer::error(503).message("overloaded"));
        b.answer(Answer::text("b"));
        let asked = json!({"model": "smart", "input": "hi", "conversation": made["id"]});
        let (response, _) = serve(&gateway, post("/v1/responses", asked.to_string())).await;
        let (status, _, body) = read_whole(response).await;
        assert_eq!(status, StatusCode::OK, "{first} then {second}: {body:?}");
        gateway.idle().await;
        for (mock, model) in [(&a, first), (&b, second)] {
            let calls = mock.requests();
            let call = calls.last().and_then(|r| r.object()).expect("a call");
            assert_eq!(call["model"], json!(model));
            let include = call.get("include").and_then(Value::as_array);
            let is_asked = include.is_some_and(|i| i.contains(&json!(ASK)));
            assert_eq!(
                is_asked,
                model == "gpt-5",
                "{first} then {second}: {model} {call:?}"
            );
        }
    }
}
