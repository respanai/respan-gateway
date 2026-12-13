# AGENTS.md

Respan Gateway is an open-source AI gateway: one Rust binary between a
client's SDK and every AI API, a React UI (`apps/ui`) embedded in it, and a
PyO3 Python package (`python/`). [CONTRIBUTING.md](CONTRIBUTING.md) is the
full guide; this is what an agent writing or reviewing code here must keep.

## Layering

Each crate depends only on the layers above it:
`core` → `kinds`, `wires` → `formats` → `vendors` → `plugins`, `serve`,
`apps/gateway`, `python`.

- `crates/core` knows no protocol: no HTTP, provider, credential or message
  type. Its contracts are release-candidate: a change needs a reason, tests
  and a docs update.
- A format is a spec and names no vendor. A vendor's quirks are its dialect,
  in `crates/vendors`, never a branch in a format or a plugin.
- Plugins use only public APIs. Prices, billing, tenant rules and other
  policy belong to applications (`examples/recipes/`), not the crates.
- Each crate's `README.md` documents its public contract.

## What tends to break

- **Translation** between OpenAI, Anthropic and Gemini shapes: fields
  dropped or mis-mapped (tools, images, reasoning, stop reasons, usage), or
  one direction changed without the other.
- **Streaming** at the SSE, AWS event stream and WebSocket edges: partial
  frames, ordering, backpressure, cancellation, errors mid-stream.
- **Realtime sessions**: lifecycle, reconnects, resources left open.
- **Credentials**: client keys and vendor keys logged, sent to the wrong
  vendor, or compared in non-constant time; secrets or payloads exposed in
  request logs, traces or the admin API; admin routes reachable without auth.
- **Config**: defaults that open access, settings silently ignored, docs
  (`docs/configuration.md`, `gateway.example.toml`) out of step.
- **Public API**: breaking a crate's contract, the HTTP API, config keys or
  the Python package without saying so.
- **Request paths**: panics (`unwrap`, indexing), `unsafe`.

## Tests and checks

Tests are unit tests in `#[cfg(test)]` modules beside the code they test,
named for the behaviour. They need no keys or network; a provider is
[`mockllm`](https://github.com/lihe07/mockllm) over a real socket. Every
change must pass the checks for the code it touches (`just check` runs the
Rust and UI ones):

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets --all-features
cd apps/ui && pnpm lint && pnpm typecheck && pnpm test && pnpm build
cd python && maturin develop && pytest
```

## Commits and pull requests

A pull request lands as one squashed commit, so its title and description
are the commit message: `<scope>: <imperative, lowercase, no period>`, where
the scope is a crate's name without `respan-gateway-` (`core`, `vendors`,
`serve`, …), `gateway`, `ui`, `python`, `ci`, `docs` or `deps`. Push review
fixes as new commits; don't rebase an open pull request.

This repository is public. Titles, descriptions, commit messages, comments,
code and docs carry nothing internal: no issue-tracker ids or links (Linear
`DEV-…`), no links to private repositories or their pull requests, no
customer, organization or user ids, no production traffic, cost or incident
numbers, no internal host, cluster or account names, and no names of who
decided or approved what. Describe the change and its tests on their own
terms; keep the internal context in the internal tracker.
