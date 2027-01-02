import { describe, expect, it, vi } from "vitest";
import { serve } from "@/test/render";
import { streamChat } from "./chat";
import { chatApi, type ChatApiId } from "./chat-apis";

function event(data: unknown, name?: string) {
  return (name ? `event: ${name}\n` : "") + `data: ${JSON.stringify(data)}\n\n`;
}

function reply(api: ChatApiId, raw: string, onDelta = vi.fn()) {
  const model = "m";
  const path = chatApi(api).path(model).split("?")[0];
  serve({
    [`POST ${path}`]: () => new Response(raw, { headers: { "content-type": "text/event-stream" } }),
  });
  return streamChat({
    api, model, messages: [{ role: "user", content: "Hi" }],
    signal: new AbortController().signal, onDelta,
  });
}

const streams = [
  {
    api: "openai-chat",
    partial: event({ choices: [{ delta: { content: "Hello" } }] }),
    end: event({ choices: [{ delta: {}, finish_reason: "stop" }] }),
    trailer: event({ choices: [], usage: { completion_tokens: 2 } }) + "data: [DONE]\n\n",
  },
  {
    api: "anthropic-messages",
    partial: event({ delta: { type: "text_delta", text: "Hello" } }, "content_block_delta"),
    end: event({ delta: { stop_reason: "end_turn" }, usage: { output_tokens: 2 } }, "message_delta"),
    trailer: event({}, "message_stop"),
  },
  {
    api: "openai-responses",
    partial: event({ type: "response.output_text.delta", delta: "Hello" }),
    end: event({ type: "response.completed", response: { usage: { output_tokens: 2 } } }),
    trailer: "",
  },
  {
    api: "gemini-generate",
    partial: event({ candidates: [{ content: { parts: [{ text: "Hello" }] } }] }),
    end: event({ candidates: [{ finishReason: "STOP" }], usageMetadata: { candidatesTokenCount: 2 } }),
    trailer: "",
  },
] as const;

describe.each(streams)("$api stream completion", ({ api, partial, end, trailer }) => {
  it("reports a silent cutoff after delivering the partial text", async () => {
    const onDelta = vi.fn();
    await expect(reply(api, partial, onDelta)).rejects.toThrow("stream ended before completion");
    expect(onDelta).toHaveBeenCalledExactlyOnceWith("Hello");
  });

  it("does not count keep-alives as an answer", async () => {
    await expect(reply(api, ": ping\n\n")).rejects.toThrow("stream ended before completion");
  });

  it("keeps usage through the end of a completed stream", async () => {
    await expect(reply(api, partial + end + trailer)).resolves.toMatchObject({ outputTokens: 2 });
  });
});

it("accepts a Chat terminator even without a finish reason", async () => {
  await expect(reply("openai-chat", streams[0].partial + "data: [DONE]\n\n")).resolves.toMatchObject({
    finishReason: null,
  });
});

it("accepts an Anthropic message_stop without a stop reason", async () => {
  await expect(reply("anthropic-messages", streams[1].partial + streams[1].trailer)).resolves.toMatchObject({
    finishReason: null,
  });
});

it("distinguishes a Responses output limit from a lost connection", async () => {
  const end = event({ type: "response.incomplete", response: { incomplete_details: { reason: "max_output_tokens" } } });
  await expect(reply("openai-responses", end)).resolves.toMatchObject({ finishReason: "max_output_tokens" });
});

it("reports a blocked Gemini prompt even without a candidate", async () => {
  const blocked = event({ promptFeedback: { blockReason: "SAFETY" } });
  await expect(reply("gemini-generate", blocked)).resolves.toMatchObject({ finishReason: "safety", blockedReason: "SAFETY" });
});

it("preserves a provider error even after a finish reason", async () => {
  const failure = event({ error: { message: "upstream failed" } });
  await expect(reply("openai-chat", streams[0].end + failure)).rejects.toThrow("upstream failed");
});

it("accepts Chat usage and a finish reason in either order without [DONE]", async () => {
  const usage = event({ choices: [], usage: { completion_tokens: 2 } });
  for (const raw of [usage + streams[0].end, streams[0].end + usage]) {
    await expect(reply("openai-chat", raw)).resolves.toMatchObject({ outputTokens: 2, finishReason: "stop" });
  }
  for (const raw of [usage, streams[0].end]) {
    await expect(reply("openai-chat", raw)).rejects.toThrow("stream ended before completion");
  }
});

it("requires message_stop after an Anthropic message_delta", async () => {
  await expect(reply("anthropic-messages", streams[1].end)).rejects.toThrow("stream ended before completion");
  await expect(reply("anthropic-messages", event({ type: "message_stop" }))).resolves.toBeDefined();
});

it("distinguishes a provider cancellation from a silent cutoff", async () => {
  await expect(reply("openai-responses", event({ type: "response.cancelled" }))).rejects.toThrow("cancelled");
});

it("does not label an incomplete Responses event as a normal stop", async () => {
  const end = event({ type: "response.incomplete", response: {} });
  await expect(reply("openai-responses", end)).resolves.toMatchObject({ finishReason: "incomplete" });
});


it("retains accumulated stats when Chat ends after usage but before completion", async () => {
  const usage = event({ choices: [], usage: { prompt_tokens: 7, completion_tokens: 2 } });
  await expect(reply("openai-chat", streams[0].partial + usage)).rejects.toMatchObject({
    message: "stream ended before completion",
    stats: { inputTokens: 7, outputTokens: 2, ttfbMs: expect.any(Number), totalMs: expect.any(Number) },
  });
});

it("honors Anthropic's error event name when data has no type", async () => {
  const failure = event({ error: { message: "upstream failed" } }, "error");
  await expect(reply("anthropic-messages", streams[1].partial + failure + streams[1].trailer)).rejects.toThrow("upstream failed");
});
