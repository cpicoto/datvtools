// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

// What the back end offers (src-tauri/src/main.rs) and tells (crates/datv-supervisor).

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export interface Tool {
  name: string;
  path: string;
  description: Description | null;
  error: string | null;
}

/** The part of `--describe` (docs/CLI.md) used so far. */
export interface Description {
  version?: string;
  hardware?: string;
  parameters: { flag: string }[];
}

export interface Found {
  tools: Tool[];
  tools_folder: string | null;
  settings_error: string | null;
}

export interface Radio {
  serial: string;
  label: string;
}

/** A status line (docs/STATUS.md). A field a receiver does not send counts as empty. */
export interface Status {
  error?: string;
  frequency_mhz?: number;
  bandwidth_mhz?: number;
  standard?: string;
  ts_locked?: boolean;
  tps?: string;
  snr_db?: number;
  ts_mbps?: number;
  bad_packets?: number;
}

export type RunState =
  | { state: "running" }
  | { state: "stopping" }
  | {
      state: "ended";
      outcome: "stopped" | "failed" | "killed";
      code: number | null;
      reason: string | null;
    };

export type Receiver = RunState & {
  id: number;
  name: string;
  command_line: string;
  status: Status | null;
};

export interface LogLine {
  seq: number;
  at_ms: number;
  source: "supervisor" | "message" | "output";
  text: string;
}

export type ReceiverEvent =
  | { event: "changed"; receiver: Receiver }
  | { event: "status"; id: number; status: Status }
  | { event: "log"; id: number; line: LogLine };

export const findTools = () => invoke<Found>("find_tools");
export const chooseToolsFolder = () => invoke<boolean>("choose_tools_folder");
export const listRadios = (tool: string, args: string) =>
  invoke<Radio[]>("list_radios", { tool, arguments: args });
export const startReceiver = (tool: string, args: string, serial: string | null) =>
  invoke<number>("start_receiver", { tool, arguments: args, serial });
export const stopReceiver = (id: number) => invoke<void>("stop_receiver", { id });
export const restartReceiver = (id: number) => invoke<void>("restart_receiver", { id });
export const removeReceiver = (id: number) => invoke<void>("remove_receiver", { id });
export const getReceivers = () => invoke<Receiver[]>("receivers");
export const getLog = (id: number) => invoke<LogLine[]>("receiver_log", { id });
export const openLog = (id: number) => invoke<void>("open_log", { id });

/**
 * Calls `onEvent` for every event from now on, and `onReady` once none can be missed any more: what
 * is asked for then, together with the events, is complete. Returns what ends it.
 */
export function follow(onEvent: (e: ReceiverEvent) => void, onReady: () => void): () => void {
  let ended = false;
  const listening = listen<ReceiverEvent>("receiver-event", (e) => {
    if (!ended) onEvent(e.payload);
  });
  void listening.then(() => {
    if (!ended) onReady();
  });
  return () => {
    ended = true;
    void listening.then((unlisten) => unlisten());
  };
}
