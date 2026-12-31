//! The config's `routes` as the router's rules: each candidate's provider
//! checked, and its fallback, retries and hedge as the rule's attempts.

use std::time::Duration;

use respan_gateway_core::Fault;
use respan_gateway_plugin_fallback::{Backoff, Until};
use respan_gateway_plugin_routing::{Candidate, Pick, Rule};

use crate::auth::Client;
use crate::compose::Upstream;
use crate::config::{Commit, Config, RouteConfig};
use crate::formats::KnownFormat;

/// The most tries per candidate.
const MAX_TRIES: u32 = 10;
/// The first wait before a retry, unless the route says.
const BACKOFF: Duration = Duration::from_millis(250);
/// The longest wait before a retry, unless the route says.
const MAX_BACKOFF: Duration = Duration::from_secs(10);

/// The rules of `config`'s routes, in order; `Err` for a route that names
/// what is not configured, or for a retired setting, saying how it is now
/// written.
pub fn rules(
    config: &Config,
    upstreams: &[Upstream],
    clients: &[Client],
    formats: &[KnownFormat],
) -> Result<Vec<Rule>, Fault> {
    retired(config)?;
    let routes = config.routes.iter();
    routes
        .map(|(name, route)| {
            rule(name, route, upstreams, clients, formats)
                .map_err(|e| Fault::config(format!("routes: {name}: {e}")))
        })
        .collect()
}

fn rule(
    name: &str,
    route: &RouteConfig,
    upstreams: &[Upstream],
    clients: &[Client],
    formats: &[KnownFormat],
) -> Result<Rule, String> {
    if name.is_empty() {
        return Err("a route needs a model name, or a glob such as `llama-*`".into());
    }
    if route.to.is_empty() {
        return Err("to: names no provider".into());
    }
    let mut to: Vec<Candidate> = Vec::new();
    for target in &route.to {
        let mut candidate = Candidate::parse(&target.target);
        if !upstreams.iter().any(|u| u.name == candidate.provider) {
            let names: Vec<&str> = upstreams.iter().map(|u| u.name.as_str()).collect();
            return Err(format!(
                "to: unknown provider '{}'; providers: [{}]",
                candidate.provider,
                names.join(", ")
            ));
        }
        if candidate.model.as_deref() == Some("") {
            return Err(format!(
                "to: '{}' names no model after the '/'",
                target.target
            ));
        }
        if to
            .iter()
            .any(|c| c.provider == candidate.provider && c.model == candidate.model)
        {
            return Err(format!("to: '{}' is listed twice", target.target));
        }
        if target.weight == 0 && route.pick == Pick::Weighted {
            return Err(format!("to: '{}': a weight must be above 0", target.target));
        }
        candidate.weight = target.weight;
        to.push(candidate);
    }
    for client in &route.when.clients {
        if !clients.iter().any(|c| c.name == *client) {
            let names: Vec<&str> = clients.iter().map(|c| c.name.as_str()).collect();
            return Err(format!(
                "when: clients: unknown client key '{client}'; named keys: [{}]",
                names.join(", ")
            ));
        }
    }
    for kind in &route.when.kinds {
        if !formats.iter().any(|f| f.kind == kind) {
            let mut kinds: Vec<&str> = formats.iter().map(|f| f.kind).collect();
            kinds.dedup();
            return Err(format!(
                "when: kinds: unknown kind '{kind}'; kinds: [{}]",
                kinds.join(", ")
            ));
        }
    }
    let tries = route.tries.unwrap_or(1);
    if !(1..=MAX_TRIES).contains(&tries) {
        return Err(format!("tries: {tries}; 1 to {MAX_TRIES}"));
    }
    let base = route.backoff.unwrap_or(BACKOFF);
    let max = route.max_backoff.unwrap_or(MAX_BACKOFF);
    if base > max {
        return Err(format!(
            "backoff: {base:?} is longer than max_backoff: {max:?}"
        ));
    }
    if route.hedge.is_some() && route.fallback == Some(false) {
        return Err("hedge races the candidates, so cannot go with `fallback = false`".into());
    }
    let mut rule = Rule::new(name, to);
    rule.pick = route.pick;
    rule.needs = route.needs.clone();
    rule.clients = route.when.clients.clone();
    rule.kinds = route.when.kinds.clone();
    rule.fallback = route.fallback.unwrap_or(true);
    rule.hedge = route.hedge;
    rule.backoff = Backoff::new(tries, base, max);
    rule.until = match route.until {
        Commit::Head => Until::Head,
        Commit::End => Until::End,
    };
    Ok(rule)
}

/// Refuses the settings routes replaced, saying how each is written now.
fn retired(config: &Config) -> Result<(), Fault> {
    let plugins = &config.plugins;
    let moved = [
        (
            plugins.routing.models.is_some(),
            "plugins: routing: models is now the top-level `routes`: \
             `models = [{ prefix = \"llama\", provider = \"groq\" }]` is \
             `[routes.\"llama*\"]` with `to = \"groq\"`",
        ),
        (
            plugins.fallback.is_some(),
            "plugins: fallback is now a route's own: `[routes.\"gpt-*\"]` with \
             `to = [\"openai\", \"azure\"]` falls back in order; `tries`, `backoff`, \
             `max_backoff` and `until` are the route's too",
        ),
        (
            config.mcp.is_some(),
            "mcp is now tools: `[tools.github]` is `[tools.github]`, with the same fields",
        ),
        (
            config.prices.is_some(),
            "prices are now each model's own: `[prices.\"gpt-4o\"]` is \
             `[models.\"openai/gpt-4o\"]` with `pricing = { input = 2.5, output = 10 }`",
        ),
        (
            plugins.hedge.is_some(),
            "plugins: hedge is now a route's own: `[routes.\"gpt-*\"]` with \
             `to = [\"openai\", \"azure\"]` and `hedge = \"200ms\"`",
        ),
    ];
    match moved.into_iter().find(|(set, _)| *set) {
        Some((_, how)) => Err(Fault::config(how)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use respan_gateway_vendors::VendorProvider;

    fn upstream(name: &str) -> Upstream {
        Upstream {
            name: name.into(),
            provider: VendorProvider::new(name),
            entries: Vec::new(),
            own_key: false,
            key_from: String::new(),
            models: Vec::new(),
        }
    }

    fn client(name: &str) -> Client {
        Client {
            name: name.into(),
            key: format!("key-{name}"),
            admin: false,
            tools: None,
        }
    }

    fn build(toml: &str) -> Result<Vec<Rule>, String> {
        let config = Config::parse(toml).unwrap_or_else(|e| panic!("invalid test config: {e}"));
        let upstreams = [upstream("a"), upstream("b")];
        let clients = [client("ops")];
        let formats = crate::formats::formats();
        rules(&config, &upstreams, &clients, &formats).map_err(|f| f.message().to_owned())
    }

    #[test]
    fn an_empty_route_name_and_unknown_provider_are_refused() {
        let empty = build("[routes.\"\"]\nto = \"a\"\n")
            .err()
            .unwrap_or_default();
        assert_eq!(
            empty,
            "routes: : a route needs a model name, or a glob such as `llama-*`"
        );

        let missing = build("[routes.r]\nto = \"missing\"\n")
            .err()
            .unwrap_or_default();
        assert_eq!(
            missing,
            "routes: r: to: unknown provider 'missing'; providers: [a, b]"
        );
    }

    #[test]
    fn weighted_pick_refuses_zero_weight_and_allows_non_zero() {
        let zero =
            build("[routes.r]\npick = \"weighted\"\nto = [{ target = \"a\", weight = 0 }]\n")
                .err()
                .unwrap_or_default();
        assert_eq!(zero, "routes: r: to: 'a': a weight must be above 0");

        let first = build("[routes.r]\npick = \"first\"\nto = [{ target = \"a\", weight = 0 }]\n");
        assert!(first.is_ok(), "{first:?}");
    }

    #[test]
    fn tries_above_max_and_hedge_without_fallback_are_refused() {
        let too_many = build("[routes.r]\nto = \"a\"\ntries = 11\n")
            .err()
            .unwrap_or_default();
        assert_eq!(too_many, "routes: r: tries: 11; 1 to 10");

        for boundary in [1, 10] {
            let ok = build(&format!("[routes.r]\nto = \"a\"\ntries = {boundary}\n"));
            assert!(ok.is_ok(), "tries = {boundary}: {ok:?}");
        }

        let no_fallback_hedge =
            build("[routes.r]\nto = \"a\"\nhedge = \"200ms\"\nfallback = false\n")
                .err()
                .unwrap_or_default();
        assert_eq!(
            no_fallback_hedge,
            "routes: r: hedge races the candidates, so cannot go with `fallback = false`"
        );
    }

    #[test]
    fn retired_prices_setting_explains_the_new_syntax() {
        let err = build("[prices.\"gpt-4o\"]\ninput = 2.5\noutput = 10\n")
            .err()
            .unwrap_or_default();
        assert!(err.contains("[models.\"openai/gpt-4o\"]"), "{err}");
    }

    #[test]
    fn a_valid_route_maps_its_fields_and_defaults() {
        let built = build(
            r#"
[routes.defaulted]
to = "a"

[routes.custom]
to = [{ target = "a/gpt-4o", weight = 3 }, "b"]
pick = "weighted"
needs = ["tools"]
when = { clients = ["ops"], kinds = ["chat"] }
fallback = false
tries = 3
backoff = "100ms"
max_backoff = "2s"
until = "end"
"#,
        )
        .unwrap_or_else(|e| panic!("valid config failed: {e}"));

        assert_eq!(built.len(), 2);

        let defaulted = &built[0];
        assert_eq!(defaulted.name, "defaulted");
        assert_eq!(defaulted.pick, Pick::First);
        assert!(defaulted.fallback);
        assert_eq!(defaulted.hedge, None);
        assert_eq!(defaulted.backoff.tries(), 1);
        assert_eq!(format!("{:?}", defaulted.until), "Head");
        assert_eq!(defaulted.to[0].provider, "a");
        assert_eq!(defaulted.to[0].model, None);
        assert_eq!(defaulted.to[0].weight, 1);

        let custom = &built[1];
        assert_eq!(custom.name, "custom");
        assert_eq!(custom.pick, Pick::Weighted);
        assert_eq!(custom.needs, vec!["tools"]);
        assert_eq!(custom.clients, vec!["ops"]);
        assert_eq!(custom.kinds, vec!["chat"]);
        assert!(!custom.fallback);
        assert_eq!(custom.backoff.tries(), 3);
        assert_eq!(format!("{:?}", custom.until), "End");
        assert_eq!(custom.to[0].provider, "a");
        assert_eq!(custom.to[0].model.as_deref(), Some("gpt-4o"));
        assert_eq!(custom.to[0].weight, 3);
        assert_eq!(custom.to[1].provider, "b");
        assert_eq!(custom.to[1].model, None);
        assert_eq!(custom.to[1].weight, 1);
    }
}
