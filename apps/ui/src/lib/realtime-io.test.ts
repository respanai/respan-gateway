import { describe, expect, it, vi } from "vitest";
import { startMic, type Player } from "./realtime-io";

function mockMic(failAt?: "worklet" | "node" | "source" | "connect") {
  const failure = new Error("microphone setup failed");
  const stop = vi.fn();
  const track = { stop, getSettings: () => ({}) };
  const stream = { getTracks: () => [track], getAudioTracks: () => [track] };
  const tap = { port: { onmessage: null }, disconnect: vi.fn() };
  const source = {
    disconnect: vi.fn(),
    connect: vi.fn(() => { if (failAt === "connect") throw failure; }),
  };
  const context = {
    sampleRate: 48_000,
    audioWorklet: { addModule: vi.fn(async () => { if (failAt === "worklet") throw failure; }) },
    createMediaStreamSource: vi.fn(() => {
      if (failAt === "source") throw failure;
      return source;
    }),
  };
  vi.spyOn(console, "info").mockImplementation(() => {});
  const getUserMedia = vi.fn(async () => stream);
  vi.stubGlobal("navigator", { mediaDevices: { getUserMedia } });
  vi.stubGlobal("AudioWorkletNode", class {
    constructor() {
      if (failAt === "node") throw failure;
      return tap;
    }
  });
  vi.stubGlobal("URL", {
    createObjectURL: vi.fn(() => "blob:worklet"),
    revokeObjectURL: vi.fn(),
  });
  return { failure, stop, tap, source, player: { context } as unknown as Player };
}

describe("startMic", () => {
  it.each(["worklet", "node", "source", "connect"] as const)(
    "releases the microphone when %s setup fails",
    async (stage) => {
      const { failure, stop, tap, source, player } = mockMic(stage);

      await expect(startMic(player, vi.fn(), vi.fn())).rejects.toBe(failure);

      expect(stop).toHaveBeenCalledOnce();
      expect(URL.revokeObjectURL).toHaveBeenCalledWith("blob:worklet");
      expect(tap.port.onmessage).toBeNull();
      if (stage === "source" || stage === "connect") expect(tap.disconnect).toHaveBeenCalledOnce();
      if (stage === "connect") expect(source.disconnect).toHaveBeenCalledOnce();
    },
  );

  it("keeps recording until the returned microphone is stopped", async () => {
    const { stop, tap, source, player } = mockMic();
    const onLevel = vi.fn();
    const mic = await startMic(player, vi.fn(), onLevel);

    expect(stop).not.toHaveBeenCalled();
    expect(source.connect).toHaveBeenCalledWith(tap);
    expect(tap.port.onmessage).toBeTypeOf("function");

    mic.stop();
    expect(stop).toHaveBeenCalledOnce();
    expect(source.disconnect).toHaveBeenCalledOnce();
    expect(tap.disconnect).toHaveBeenCalledOnce();
    expect(tap.port.onmessage).toBeNull();
    expect(onLevel).toHaveBeenCalledWith(0);
  });
});
