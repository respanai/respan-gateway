import { describe, expect, it, vi } from "vitest";
import { SseParser, readSse, type SseEvent } from "./sse";

describe("SseParser", () => {
  it("parses named events and ignores comments", () => {
    const p = new SseParser();
    const events = p.push(': ping\n\nevent: request\ndata: {"id":"r_1"}\n\n');
    expect(events).toEqual([{ event: "request", data: '{"id":"r_1"}', id: undefined }]);
  });

  it("reassembles events split at arbitrary points, including inside CRLF", () => {
    const stream = 'event: request\r\ndata: {"a":1}\r\n\r\ndata: second\r\n\r\n';
    for (let cut = 1; cut < stream.length; cut++) {
      const p = new SseParser();
      const events = [...p.push(stream.slice(0, cut)), ...p.push(stream.slice(cut))];
      expect(events.map((e) => [e.event, e.data])).toEqual([
        ["request", '{"a":1}'],
        ["message", "second"],
      ]);
    }
  });

  it("joins multi-line data and drops the single leading space only", () => {
    const p = new SseParser();
    expect(p.push("data: one\ndata:  two\ndata\n\n")[0].data).toBe("one\n two\n");
  });

  it("does not emit an event without data", () => {
    expect(new SseParser().push("event: request\n\n")).toEqual([]);
  });
});

describe("readSse", () => {
  it("cancels an open stream when an event callback fails", async () => {
    const failure = new Error("provider error");
    const cancel = vi.fn();
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("data: error\n\n"));
      },
      cancel,
    });

    await expect(readSse(body, () => { throw failure; })).rejects.toBe(failure);
    expect(cancel).toHaveBeenCalledWith(failure);
    expect(body.locked).toBe(false);
  });

  it("preserves the callback failure if cancelling the stream also fails", async () => {
    const failure = new Error("provider error");
    const cancel = vi.fn(() => Promise.reject(new Error("network error")));
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("data: error\n\n"));
      },
      cancel,
    });

    await expect(readSse(body, () => { throw failure; })).rejects.toBe(failure);
    expect(cancel).toHaveBeenCalledWith(failure);
    expect(body.locked).toBe(false);
  });

  it("surfaces the callback failure while stream cancellation is still pending", async () => {
    const failure = new Error("provider error");
    let finishCancel!: () => void;
    const cancel = vi.fn(() => new Promise<void>((resolve) => { finishCancel = resolve; }));
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("data: error\n\n"));
      },
      cancel,
    });
    const result = readSse(body, () => { throw failure; }).catch((error: unknown) => error);

    try {
      // A task boundary lets the read/cancel microtasks settle, but does not
      // resolve the underlying cancellation promise.
      const pending = Symbol("still waiting");
      const observed = await Promise.race([
        result,
        new Promise((resolve) => setTimeout(() => resolve(pending), 0)),
      ]);
      expect(cancel).toHaveBeenCalledWith(failure);
      expect(observed).toBe(failure);
      expect(body.locked).toBe(false);
    } finally {
      finishCancel?.();
      await result;
    }
  });

  it("preserves a rejected read and releases the reader", async () => {
    const failure = new Error("network error");
    const body = new ReadableStream<Uint8Array>({
      pull(controller) {
        controller.error(failure);
      },
    });
    const reader = body.getReader();
    const cancel = vi.spyOn(reader, "cancel");
    vi.spyOn(body, "getReader").mockReturnValue(reader);
    const onEvent = vi.fn();

    await expect(readSse(body, onEvent)).rejects.toBe(failure);
    // An errored stream rejects cancel with its stored error rather than
    // calling the underlying source. That rejection must not mask the read.
    expect(cancel).toHaveBeenCalledWith(failure);
    expect(onEvent).not.toHaveBeenCalled();
    expect(body.locked).toBe(false);
  });

  it("decodes a byte stream split mid-character and flushes a final unterminated event", async () => {
    const bytes = new TextEncoder().encode("data: héllo\n\ndata: last");
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(bytes.slice(0, 8)); // splits the two-byte "é"
        controller.enqueue(bytes.slice(8));
        controller.close();
      },
    });
    const seen: SseEvent[] = [];
    await readSse(body, (e) => seen.push(e));
    expect(seen.map((e) => e.data)).toEqual(["héllo", "last"]);
  });
});
