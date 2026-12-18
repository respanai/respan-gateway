import { act, renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { RequestRecord } from "@/lib/api";
import { json, serve } from "@/test/render";
import { useLastCall } from "./use-playground";

const api = "openai-images";
const request = (id: string, model: string, provider: string): RequestRecord => ({
  id,
  started_at: new Date().toISOString(),
  method: "POST",
  path: "/v1/images/generations",
  format: api,
  kind: "image",
  model,
  provider,
  status: 200,
  duration_ms: 50,
  ttfb_ms: null,
  stream: false,
  usage: null,
  error: null,
});

describe("useLastCall", () => {
  it("keeps the newest call's record when an older lookup finishes late", async () => {
    const first = request("r_1", "older-model", "provider-one");
    const second = request("r_2", "latest-model", "provider-two");
    let finishFirst!: (response: Response) => void;
    const delayed = new Promise<Response>((resolve) => { finishFirst = resolve; });
    const lookup = vi.fn()
      .mockReturnValueOnce(delayed)
      .mockReturnValueOnce(json({ requests: [second] }));
    serve({ "GET /ui/api/requests": lookup });
    const { result } = renderHook(useLastCall);

    await act(async () => {
      await result.current.track({ api, model: first.model! }, async () => "first answer");
    });
    await act(async () => {
      await result.current.track({ api, model: second.model! }, async () => "second answer");
    });
    await waitFor(() => expect(result.current.record).toEqual(second));

    await act(async () => {
      finishFirst(json({ requests: [first] }));
      await delayed;
    });
    expect(lookup).toHaveBeenCalledTimes(2);
    expect(result.current.record).toEqual(second);
  });
});
