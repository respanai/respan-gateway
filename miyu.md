# respan-gateway

A public, open-source AI gateway: one Rust binary between a client's SDK and every AI API, plus a React UI (`apps/ui`) and a PyO3 Python package (`python/`). CONTRIBUTING.md sets the rules.

**Layering** (each crate depends only on the layers above it: core → kinds, wires → formats → vendors → plugins, serve, apps/gateway, python)
- `crates/core` knows no protocol: no HTTP, provider, credential or message type. Its contracts are release-candidate: a change needs a reason, tests and a docs update.
- A format is a spec and names no vendor. Vendor quirks are dialects in `crates/vendors`, never a branch in a format or a plugin.
- Plugins use only public APIs. Prices, billing, tenant rules and other policy belong to applications, not the crates.

**Translation and streaming**
- Requests and responses translated between OpenAI, Anthropic and Gemini shapes: dropped or mis-mapped fields (tools, images, reasoning, stop reasons, usage), and both directions kept in step.
- SSE, AWS event stream and WebSocket edges: partial frames, ordering, backpressure, cancellation and errors mid-stream.
- Realtime voice sessions: lifecycle, reconnects, resources left open.

**Security** (the repo is public and the binary runs on users' machines)
- Client keys and vendor credentials: never logged, never sent to the wrong vendor, compared in constant time.
- Request logs, traces and the admin API: secrets and payloads exposed, admin routes reachable without auth.
- Config parsing (`gateway.example.toml`, `docs/configuration.md`): defaults that open access, settings silently ignored.

**Public API and docs**
- Breaking changes to a crate's public contract (its README), the HTTP API, config keys or the Python package without a note.
- `docs/` and crate READMEs out of step with the change.

**Tests and checks**
- New behaviour without tests; tests that only mock the vendor; `cargo clippy -D warnings`, `unsafe`, panics (`unwrap`, indexing) on request paths.
