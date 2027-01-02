import { act, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useRecorder } from "./use-recorder";

function setup() {
  const stop = vi.fn();
  const getUserMedia = vi.fn(async () => ({ getTracks: () => [{ stop }] }));
  vi.stubGlobal("navigator", { mediaDevices: { getUserMedia } });
  const construct = vi.fn();
  const start = vi.fn();
  class FakeRecorder {
    mimeType = "audio/webm";
    stream: unknown;
    onstop: (() => void) | null = null;
    constructor(stream: unknown) {
      construct();
      this.stream = stream;
    }
    start() {
      start();
    }
    stop() {}
  }
  vi.stubGlobal("MediaRecorder", FakeRecorder);
  Object.defineProperty(window, "MediaRecorder", { value: FakeRecorder, configurable: true });
  return { stop, getUserMedia, construct, start };
}

describe("useRecorder", () => {
  it("ignores a second start while the permission prompt is open", async () => {
    const { getUserMedia } = setup();
    const { result } = renderHook(() => useRecorder(() => {}));
    await act(async () => {
      await Promise.all([result.current.start(), result.current.start()]);
    });
    expect(getUserMedia).toHaveBeenCalledTimes(1);
  });

  it.each(["construct", "start"] as const)("releases the microphone if %s throws", async (attempt) => {
    const recordings = setup();
    const error = new DOMException("The stream cannot be recorded", "NotSupportedError");
    recordings[attempt].mockImplementationOnce(() => {
      throw error;
    });
    const { result } = renderHook(() => useRecorder(() => {}));
    await act(async () => {
      await expect(result.current.start()).rejects.toBe(error);
    });
    expect(recordings.stop).toHaveBeenCalledTimes(1);
    expect(result.current.state).toBe("idle");

    await act(async () => {
      await result.current.start();
    });
    expect(recordings.getUserMedia).toHaveBeenCalledTimes(2);
    expect(result.current.state).toBe("recording");
  });

  it("stops the stream when unmounted during the prompt", async () => {
    const { stop } = setup();
    const { result, unmount } = renderHook(() => useRecorder(() => {}));
    let started!: Promise<void>;
    act(() => {
      started = result.current.start();
    });
    unmount();
    await started;
    expect(stop).toHaveBeenCalled();
  });
});
