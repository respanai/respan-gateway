import { useEffect, useRef, useState } from "react";
import { useMicLevel } from "@/hooks/use-mic-level";

export type RecorderState = "idle" | "recording" | "unsupported";

/**
 * Records microphone audio with MediaRecorder; `onDone` gets the clip as a File.
 * While recording, `level` follows the input volume from 0 to 1. A failed
 * recording start releases the microphone and leaves the recorder idle.
 */
export function useRecorder(onDone: (file: File) => void) {
  const supported = typeof window !== "undefined" && "MediaRecorder" in window;
  const [state, setState] = useState<RecorderState>(supported ? "idle" : "unsupported");
  const [seconds, setSeconds] = useState(0);
  const [stream, setStream] = useState<MediaStream | null>(null);
  const level = useMicLevel(stream);
  const recorder = useRef<MediaRecorder | null>(null);
  const starting = useRef(false);
  const unmounted = useRef(false);
  const done = useRef(onDone);

  useEffect(() => {
    done.current = onDone;
  });

  useEffect(() => {
    if (state !== "recording") return;
    const started = Date.now();
    const id = setInterval(() => setSeconds(Math.floor((Date.now() - started) / 1000)), 250);
    return () => clearInterval(id);
  }, [state]);

  // Leaving the page mid-recording releases the microphone and drops the clip.
  useEffect(() => {
    unmounted.current = false; // StrictMode re-runs effects after a cleanup
    return () => {
      unmounted.current = true;
      const rec = recorder.current;
      if (!rec) return;
      rec.onstop = null;
      rec.stop();
      rec.stream.getTracks().forEach((t) => t.stop());
    };
  }, []);

  const start = async () => {
    if (starting.current || recorder.current) return;
    starting.current = true;
    let mic: MediaStream;
    try {
      mic = await navigator.mediaDevices.getUserMedia({ audio: true });
    } finally {
      starting.current = false;
    }
    // Left the page while the permission prompt was open.
    if (unmounted.current) {
      mic.getTracks().forEach((t) => t.stop());
      return;
    }
    try {
      const rec = new MediaRecorder(mic);
      const chunks: Blob[] = [];
      rec.ondataavailable = (e) => chunks.push(e.data);
      rec.onstop = () => {
        mic.getTracks().forEach((t) => t.stop());
        setStream(null);
        recorder.current = null;
        setState("idle");
        const type = rec.mimeType || "audio/webm";
        const ext = type.includes("ogg") ? "ogg" : type.includes("mp4") ? "m4a" : "webm";
        done.current(new File(chunks, `recording.${ext}`, { type }));
      };
      rec.start();
      recorder.current = rec;
    } catch (error) {
      mic.getTracks().forEach((t) => t.stop());
      throw error;
    }
    setStream(mic);
    setSeconds(0);
    setState("recording");
  };

  const stop = () => recorder.current?.stop();

  return { state, seconds, level, start, stop };
}
