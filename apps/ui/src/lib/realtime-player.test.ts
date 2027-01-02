import { describe, expect, it, vi } from "vitest";
import { pcm16ToBase64 } from "./realtime-audio";
import { Player } from "./realtime-io";

const chunk = pcm16ToBase64(new Int16Array(2400)); // 100 ms
const first = { id: "a", index: 0 };
const second = { id: "b", index: 1 };

function setup() {
  const node = () => ({
    connect: vi.fn(),
    start: vi.fn(),
    stop: vi.fn(),
    onended: null as null | (() => void),
  });
  const nodes: ReturnType<typeof node>[] = [];
  const clock = {
    currentTime: 0,
    createBuffer: (_channels: number, length: number, rate: number) => ({
      duration: length / rate,
      copyToChannel: vi.fn(),
    }),
    createBufferSource: () => {
      const source = node();
      nodes.push(source);
      return source;
    },
    close: vi.fn(),
  };
  vi.stubGlobal("AudioContext", class {
    constructor() { return clock; }
  });
  const changed = vi.fn();
  return { clock, nodes, changed, player: new Player(changed) };
}

describe("realtime playback", () => {
  it("counts earlier chunks of the same part across a network gap, excluding silence", () => {
    const { player, clock, nodes } = setup();
    player.play(chunk, first);
    clock.currentTime = 1;
    nodes[0].onended?.();
    player.play(chunk, first);
    clock.currentTime = 1.08;
    expect(player.stop()).toEqual([{ ...first, heardMs: 130 }]);
  });

  it("counts only the current part even if the previous ended callback is late", () => {
    const { player, clock } = setup();
    player.play(chunk, first);
    player.play(chunk, second);
    clock.currentTime = 0.19;
    expect(player.stop()).toEqual([{ ...second, heardMs: 40 }]);
  });

  it("cuts each part once, including queued audio that has not started", () => {
    const { player, clock, nodes, changed } = setup();
    player.play(chunk, first);
    player.play(chunk, first);
    player.play(chunk, second);
    clock.currentTime = 0.12;
    expect(player.stop()).toEqual([{ ...first, heardMs: 70 }, { ...second, heardMs: 0 }]);
    for (const node of nodes) expect(node.stop).toHaveBeenCalledOnce();
    expect(changed.mock.calls).toEqual([[true], [false]]);
    expect(player.stop()).toEqual([]);
  });

  it("keeps separate offsets for interleaved content on the same item after generation ends", () => {
    const { player, clock } = setup();
    player.play(chunk, first);
    player.play(chunk, { ...first, index: 1 });
    player.play(chunk, first);
    player.finishResponse();
    clock.currentTime = 0.28;
    expect(player.stop()).toEqual([{ ...first, heardMs: 130 }]);
  });

  it("keeps the queued part offset when another delta arrives after generation ends", () => {
    const { player, clock, nodes } = setup();
    player.play(chunk, first);
    player.finishResponse();
    player.play(chunk, first);
    clock.currentTime = 0.19;
    nodes[0].onended?.();
    expect(player.stop()).toEqual([{ ...first, heardMs: 140 }]);
  });

  it("cuts at zero before playback starts and ignores late ended callbacks after a stop", () => {
    const { player, nodes, changed } = setup();
    player.play(chunk, first);
    const ended = nodes[0].onended;
    expect(player.stop()).toEqual([{ ...first, heardMs: 0 }]);
    player.play(chunk, second);
    ended?.();
    expect(changed.mock.calls).toEqual([[true], [false], [true]]);
    player.close();
    expect(nodes[1].stop).toHaveBeenCalledOnce();
    expect(changed).toHaveBeenLastCalledWith(false);
  });

  it("does not truncate drained audio or signal idle between scheduled chunks", () => {
    const { player, clock, nodes, changed } = setup();
    player.play(chunk, first);
    player.play(chunk, first);
    clock.currentTime = 0.16;
    nodes[0].onended?.();
    expect(changed.mock.calls).toEqual([[true]]);
    clock.currentTime = 0.26;
    nodes[1].onended?.();
    expect(changed.mock.calls).toEqual([[true], [false]]);
    expect(player.stop()).toEqual([]);
  });
});
