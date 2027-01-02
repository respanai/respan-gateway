import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { json, renderApp, serve } from "@/test/render";
import * as served from "@/lib/served";
import { ChatTab } from "./chat";

const serveAll = [
  { format: "openai-chat", kind: "chat", endpoints: ["POST /v1/chat/completions"] },
  { format: "anthropic-messages", kind: "chat", endpoints: ["POST /v1/messages"] },
  { format: "openai-realtime", kind: "realtime", endpoints: ["GET /v1/realtime"] },
];

const stream = (...events: [string, unknown][]) =>
  new Response(events.map(([name, data]) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`).join(""), {
    headers: { "content-type": "text/event-stream" },
  });

describe("ChatTab API selector", () => {
  it("offers only the APIs the gateway serves, and speaks the one picked", async () => {
    const calls = serve({
      "GET /v1/models": () => json({ object: "list", data: [] }),
      "GET /ui/api/routes": () => json({ serve: serveAll, routes: [], defaults: [] }),
      "GET /ui/api/providers": () =>
        json({ providers: [{ name: "openai", formats: ["openai-chat"], kinds: ["chat"] }] }),
      "POST /v1/messages": () =>
        stream(
          ["message_start", { message: { usage: { input_tokens: 3 } } }],
          ["content_block_delta", { delta: { type: "text_delta", text: "Bonjour" } }],
          ["message_delta", { delta: { stop_reason: "end_turn" }, usage: { output_tokens: 1 } }],
          ["message_stop", { type: "message_stop" }],
        ),
      "GET /ui/api/requests": () =>
        json({
          requests: [
            {
              id: "r_9",
              started_at: new Date().toISOString(),
              format: "anthropic-messages",
              model: "gpt-6-luna",
              provider: "openai",
              status: 200,
              steps: [
                {
                  index: 1,
                  duration_ms: 10,
                  input_tokens: 1,
                  output_tokens: 1,
                  tools: [{ name: "files__read", duration_ms: 12, error: false, bytes: 5 }],
                },
              ],
            },
          ],
        }),
    });
    renderApp(<ChatTab />);

    await userEvent.click(await screen.findByRole("combobox", { name: "API" }));
    expect(screen.queryByRole("option", { name: "Gemini" })).not.toBeInTheDocument();
    await userEvent.click(await screen.findByRole("option", { name: "Anthropic Messages" }));
    expect(screen.getByText("/v1/messages")).toBeInTheDocument();

    await userEvent.type(screen.getByLabelText("Message"), "Salut{Enter}");
    expect(await screen.findByText("Bonjour")).toBeInTheDocument();
    expect(calls.some((c) => c.key === "POST /v1/chat/completions")).toBe(false);

    // Who served it, that it was translated, and the tools the tool loop used.
    expect(await screen.findByText(/translated from Anthropic Messages/)).toBeInTheDocument();
    expect(screen.getByText("openai")).toBeInTheDocument();
    expect(screen.getByText("Used 1 tool")).toBeInTheDocument();
    expect(screen.getByText("files__read")).toBeInTheDocument();
    expect(screen.getAllByRole("link", { name: /request details|every step/i })[0]).toHaveAttribute(
      "href",
      "/requests/r_9",
    );
  });

  it("hides the selector when only one API is served", async () => {
    serve({
      "GET /v1/models": () => json({ object: "list", data: [] }),
      "GET /ui/api/routes": () => json({ serve: serveAll.slice(0, 1), routes: [], defaults: [] }),
    });
    renderApp(<ChatTab />);
    await screen.findByLabelText("Message");
    expect(screen.queryByRole("combobox", { name: "API" })).not.toBeInTheDocument();
  });
});

const interruptedCases = [
  {
    format: "openai-chat", endpoint: "/v1/chat/completions",
    partial: ["message", { choices: [{ delta: { content: "The answer starts here." } }] }],
    error: ["message", { error: { message: "stream ended before completion" } }],
    complete: [
      ["message", { choices: [{ delta: { content: "And continues here." }, finish_reason: "stop" }] }],
      ["message", { choices: [], usage: { prompt_tokens: 7, completion_tokens: 3 } }],
    ],
    history: { messages: [{ role: "user", content: "Start" }, { role: "assistant", content: "The answer starts here." }, { role: "user", content: "Continue" }] },
  },
  {
    format: "anthropic-messages", endpoint: "/v1/messages",
    partial: ["content_block_delta", { delta: { type: "text_delta", text: "The answer starts here." } }],
    error: ["error", { error: { message: "stream ended before completion" } }],
    complete: [
      ["message_start", { message: { usage: { input_tokens: 7 } } }],
      ["content_block_delta", { delta: { type: "text_delta", text: "And continues here." } }],
      ["message_delta", { usage: { output_tokens: 3 } }], ["message_stop", {}],
    ],
    history: { messages: [{ role: "user", content: "Start" }, { role: "assistant", content: "The answer starts here." }, { role: "user", content: "Continue" }] },
  },
  {
    format: "openai-responses", endpoint: "/v1/responses",
    partial: ["response.output_text.delta", { delta: "The answer starts here." }],
    error: ["error", { message: "stream ended before completion" }],
    complete: [
      ["response.output_text.delta", { delta: "And continues here." }],
      ["response.completed", { response: { usage: { input_tokens: 7, output_tokens: 3 } } }],
    ],
    history: { input: [{ role: "user", content: "Start" }, { role: "assistant", content: "The answer starts here." }, { role: "user", content: "Continue" }] },
  },
  {
    format: "gemini-generate", endpoint: "/v1beta/models/gpt-6-luna:streamGenerateContent",
    partial: ["message", { candidates: [{ content: { parts: [{ text: "The answer starts here." }] } }] }],
    error: ["message", { error: { message: "stream ended before completion" } }],
    complete: [
      ["message", { candidates: [{ content: { parts: [{ text: "And continues here." }] }, finishReason: "STOP" }], usageMetadata: { promptTokenCount: 7, candidatesTokenCount: 3 } }],
    ],
    history: { contents: [{ role: "user", parts: [{ text: "Start" }] }, { role: "model", parts: [{ text: "The answer starts here." }] }, { role: "user", parts: [{ text: "Continue" }] }] },
  },
] satisfies { format: string; endpoint: string; partial: [string, unknown]; error: [string, unknown]; complete: [string, unknown][]; history: object }[];

describe.each(interruptedCases)("$format interrupted reply", ({ format, endpoint, partial, error, complete, history }) => {
  it.each(["error event", "silent EOF"])("keeps partial replies after %s", async (end) => {
    let count = 0;
    const key = `POST ${endpoint}`;
    const calls = serve({
      "GET /v1/models": () => json({ object: "list", data: [] }),
      "GET /ui/api/routes": () => json({ serve: [{ format, kind: "chat", endpoints: [key] }], routes: [], defaults: [] }),
      "GET /ui/api/providers": () => json({ providers: [] }),
      "GET /ui/api/requests": () => json({ requests: [] }),
      [key]: () => ++count === 1
        ? stream(partial, ...(end === "silent EOF" ? [] : [error]))
        : stream(...complete),
    });
    renderApp(<ChatTab />);
    await userEvent.type(await screen.findByLabelText("Message"), "Start{Enter}");
    expect(await screen.findByText("Response interrupted")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Copy reply" })).not.toBeInTheDocument();
    await userEvent.type(screen.getByLabelText("Message"), "Continue{Enter}");
    expect(await screen.findByText(/3 tokens/)).toBeInTheDocument();
    expect(await screen.findByText("And continues here.")).toBeInTheDocument();
    expect(screen.getByText("The answer starts here.")).toBeInTheDocument();
    const request = calls.filter((c) => c.key === key)[1];
    expect(JSON.parse(String(request.init.body))).toMatchObject(history);
  });
});

it("labels a blocked Gemini prompt without presenting a generated reply", async () => {
  serve({
    "GET /v1/models": () => json({ object: "list", data: [] }),
    "GET /ui/api/routes": () => json({ serve: [{ format: "gemini-generate", kind: "chat", endpoints: ["POST /v1beta/models/{model}:streamGenerateContent"] }], routes: [], defaults: [] }),
    "GET /ui/api/providers": () => json({ providers: [] }),
    "GET /ui/api/requests": () => json({ requests: [] }),
    "POST /v1beta/models/gpt-6-luna:streamGenerateContent": () => stream(["message", { promptFeedback: { blockReason: "SAFETY" } }]),
  });
  renderApp(<ChatTab />);
  await userEvent.type(await screen.findByLabelText("Message"), "Start{Enter}");
  expect(await screen.findByText("Prompt blocked: SAFETY")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Copy reply" })).not.toBeInTheDocument();
});

it("keeps request details with the current conversation after clearing", async () => {
  const record = (id: string, provider: string) => ({
    id,
    started_at: new Date().toISOString(),
    method: "POST",
    path: "/v1/chat/completions",
    format: "openai-chat",
    kind: "chat" as const,
    model: "gpt-6-luna",
    provider,
    status: 200,
    duration_ms: 50,
    ttfb_ms: null,
    stream: true,
    usage: null,
    error: null,
  });
  let resolvePrevious!: (value: ReturnType<typeof record>) => void;
  const delayed = new Promise<ReturnType<typeof record>>((resolve) => { resolvePrevious = resolve; });
  // Spy on locateCall so background retries from earlier tests in this file
  // (which share the global fetch stub) cannot consume this test's mock calls.
  const lookup = vi.spyOn(served, "locateCall")
    .mockReturnValueOnce(delayed)
    .mockResolvedValueOnce(record("r_current", "current-provider"))
    .mockResolvedValue(undefined);
  const complete = (reply: string) => stream(
    ["message", { choices: [{ delta: { content: reply }, finish_reason: "stop" }] }],
  );
  const answer = vi.fn()
    .mockImplementationOnce(() => complete("Previous reply."))
    .mockImplementationOnce(() => complete("Current reply."));
  serve({
    "GET /v1/models": () => json({ object: "list", data: [] }),
    "GET /ui/api/routes": () => json({ serve: serveAll.slice(0, 1), routes: [], defaults: [] }),
    "GET /ui/api/providers": () => json({ providers: [] }),
    "GET /ui/api/requests": () => json({ requests: [] }),
    "POST /v1/chat/completions": answer,
  });
  try {
    renderApp(<ChatTab />);

    await userEvent.type(await screen.findByLabelText("Message"), "First{Enter}");
    expect(await screen.findByText("Previous reply.")).toBeInTheDocument();
    await waitFor(() => expect(lookup).toHaveBeenCalledTimes(1));
    await userEvent.click(screen.getByRole("button", { name: "Clear conversation" }));

    await userEvent.type(screen.getByLabelText("Message"), "Second{Enter}");
    expect(await screen.findByText("Current reply.")).toBeInTheDocument();
    const details = await screen.findByRole("link", { name: "Request details" });
    expect(details).toHaveAttribute("href", "/requests/r_current");
    expect(screen.getByText("current-provider")).toBeInTheDocument();

    await act(async () => {
      resolvePrevious(record("r_previous", "previous-provider"));
      await delayed;
    });
    expect(screen.queryByText("Previous reply.")).not.toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Request details" })).toHaveAttribute("href", "/requests/r_current");
    expect(screen.getByText("current-provider")).toBeInTheDocument();
    expect(screen.queryByText("previous-provider")).not.toBeInTheDocument();
  } finally {
    lookup.mockRestore();
  }
});
