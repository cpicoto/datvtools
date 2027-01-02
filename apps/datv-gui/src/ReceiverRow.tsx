// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

import { useEffect, useRef, useState } from "react";
import type { Receiver } from "./api";

interface Props {
  receiver: Receiver;
  onStop: () => void;
  onRestart: () => void;
  onRemove: () => void;
  onLog: () => void;
}

/** A receiver is quiet for this long, or three of its own intervals, before that is shown. */
const QUIET_MS = 10_000;

/** How long there has been no status line, in ms, once that is unusually long; otherwise 0. */
function useSilence(receiver: Receiver): number {
  const { state, status } = receiver;
  const [silence, setSilence] = useState(0);
  const last = useRef({ at: Date.now(), gap: 0 });
  useEffect(() => {
    const now = Date.now();
    // null: a new run, nothing heard of it yet
    last.current = { at: now, gap: status ? now - last.current.at : 0 };
    setSilence(0);
    if (state !== "running") return;
    const timer = setInterval(() => {
      const quiet = Date.now() - last.current.at;
      setSilence(quiet > Math.max(QUIET_MS, 3 * last.current.gap) ? quiet : 0);
    }, 1000);
    return () => clearInterval(timer);
  }, [state, status]);
  return silence;
}

/** The state in a word or two, and how it should look. */
export function summary(r: Receiver): { text: string; look: "good" | "bad" | "wait" | "off" } {
  switch (r.state) {
    case "stopping":
      return { text: "Stopping", look: "wait" };
    case "ended":
      if (r.outcome === "stopped") return { text: "Stopped", look: "off" };
      return { text: r.outcome === "killed" ? "Forced to end" : "Failed", look: "bad" };
    case "running":
      if (!r.status) return { text: "Starting", look: "wait" };
      return r.status.ts_locked
        ? { text: "Locked", look: "good" }
        : { text: "Searching", look: "wait" };
  }
}

export function ReceiverRow({ receiver: r, onStop, onRestart, onRemove, onLog }: Props) {
  const silence = useSilence(r);
  const { text, look } = summary(r);
  const ended = r.state === "ended";
  const s = r.status;
  const problem = ended
    ? r.outcome === "killed"
      ? "It did not stop when asked. Antenna power may still be on: unplug the radio, or start and stop it again."
      : r.reason
    : silence > 0
      ? `No status for ${Math.round(silence / 1000)} s.`
      : s?.error;

  return (
    <li className="row" aria-label={`${r.name} ${r.id}`}>
      <span className={`state ${look}`}>{text}</span>
      <div className="what">
        <strong>{r.name}</strong>
        {s?.frequency_mhz ? <span>{s.frequency_mhz} MHz</span> : null}
        {s?.bandwidth_mhz ? <span>{s.bandwidth_mhz} MHz wide</span> : null}
      </div>
      {!ended && s?.ts_locked && (
        <div className="numbers">
          <span>{[s.standard, s.tps?.replace(s.standard ?? "", "").trim()].filter(Boolean).join(" ")}</span>
          <span>SNR {(s.snr_db ?? 0).toFixed(1)} dB</span>
          <span>{(s.ts_mbps ?? 0).toFixed(3)} Mbit/s</span>
          <span>{s.bad_packets ?? 0} bad packets</span>
        </div>
      )}
      {problem && <p className="problem bad">{problem}</p>}
      <div className="buttons">
        <button onClick={onLog}>Log</button>
        {ended ? (
          <>
            <button onClick={onRestart}>Start again</button>
            <button onClick={onRemove}>Remove</button>
          </>
        ) : (
          <button onClick={onStop} disabled={r.state === "stopping"}>
            Stop
          </button>
        )}
      </div>
    </li>
  );
}
