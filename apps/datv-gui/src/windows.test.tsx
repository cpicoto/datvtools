// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

// The windows with a stand-in for the back end.

import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { Found, LogLine, Receiver, ReceiverEvent } from "./api";
import { LogWindow, merge } from "./LogWindow";
import { ReceiversWindow } from "./ReceiversWindow";

type Answers = Record<string, (args: Record<string, unknown>) => unknown>;
let calls: { cmd: string; args: unknown }[];

function backEnd(answers: Answers) {
  mockIPC(
    (cmd, args) => {
      calls.push({ cmd, args });
      return answers[cmd]?.((args ?? {}) as Record<string, unknown>);
    },
    { shouldMockEvents: true },
  );
}

const tell = (e: ReceiverEvent) => act(() => emit("receiver-event", e));

const running: Receiver = {
  id: 1,
  name: "datv-fake-rx",
  command_line: "datv-fake-rx --json --stdin-watch",
  state: "running",
  status: null,
};

const fake = {
  name: "datv-fake-rx",
  path: "/tools/datv-fake-rx",
  description: { hardware: "Fake", version: "1.0", parameters: [{ flag: "--serial" }] },
  error: null,
};
const found = (tools: Found["tools"]): Found => ({ tools, tools_folder: null, settings_error: null });
const twoRadios = [
  { serial: "a1", label: "Fake, a1" },
  { serial: "b2", label: "Fake, b2" },
];

beforeEach(() => {
  calls = [];
});

afterEach(async () => {
  vi.useRealTimers();
  cleanup();
  // the windows stop listening a moment after they are gone
  await new Promise((done) => setTimeout(done, 0));
  clearMocks();
});

test("starts a receiver with the options and the radio chosen", async () => {
  backEnd({
    find_tools: () => found([fake]),
    list_radios: () => twoRadios,
    receivers: () => [],
    start_receiver: () => 1,
  });
  render(<ReceiversWindow />);
  const user = userEvent.setup();
  await user.selectOptions(await screen.findByLabelText("Radio"), "b2");
  await user.type(screen.getByLabelText("Options"), "--freq 1262.5");
  await user.click(screen.getByRole("button", { name: "Start" }));
  await waitFor(() =>
    expect(calls).toContainEqual({
      cmd: "start_receiver",
      args: { tool: "datv-fake-rx", arguments: "--freq 1262.5", serial: "b2" },
    }),
  );
});

test("says so when there are no receivers, or one cannot describe itself", async () => {
  let tools: Found["tools"] = [];
  backEnd({ find_tools: () => found(tools), receivers: () => [] });
  render(<ReceiversWindow />);
  await screen.findByText(/No receivers found/);
  tools = [{ name: "datv-sdr-rx", path: "/x", description: null, error: "unexpected argument" }];
  await userEvent.click(screen.getByRole("button", { name: "Look again" }));
  await screen.findByText(/did not describe itself: unexpected argument/);
  expect(screen.queryByRole("button", { name: "Start" })).toBeNull();
  expect(calls.some((c) => c.cmd === "list_radios")).toBe(false);
});

test("shows a receiver from start to failure, and starts it again", async () => {
  backEnd({ find_tools: () => found([]), receivers: () => [] });
  render(<ReceiversWindow />);
  await waitFor(() => expect(calls.some((c) => c.cmd === "receivers")).toBe(true));
  await tell({ event: "changed", receiver: running });
  const row = within(await screen.findByRole("listitem", { name: "datv-fake-rx 1" }));
  row.getByText("Starting");
  const status = { frequency_mhz: 435.25, standard: "DVB-T2", ts_locked: false };
  await tell({ event: "status", id: 1, status });
  row.getByText("Searching");
  await tell({
    event: "status",
    id: 1,
    status: { ...status, ts_locked: true, tps: "DVB-T2 2K QPSK 1/2", snr_db: 18.04, ts_mbps: 1.756 },
  });
  row.getByText("Locked");
  row.getByText("DVB-T2 2K QPSK 1/2");
  row.getByText("SNR 18.0 dB");
  await tell({
    event: "changed",
    receiver: { ...running, state: "ended", outcome: "failed", code: 1, reason: "the radio was lost" },
  });
  row.getByText("Failed");
  row.getByText("the radio was lost");
  await userEvent.click(row.getByRole("button", { name: "Start again" }));
  expect(calls).toContainEqual({ cmd: "restart_receiver", args: { id: 1 } });
});

test("warns about antenna power when a receiver had to be killed", async () => {
  const killed: Receiver = { ...running, state: "ended", outcome: "killed", code: null, reason: null };
  backEnd({ find_tools: () => found([]), receivers: () => [killed] });
  render(<ReceiversWindow />);
  await screen.findByText(/Antenna power may still be on/);
});

test("shows the OnAir attribution word for word", async () => {
  backEnd({ find_tools: () => found([]), receivers: () => [] });
  render(<ReceiversWindow />);
  await userEvent.click(screen.getByText("About datvtools"));
  screen.getByText("Based on OnAir by Kristijonas Adomaitis - https://on-air.dev");
  screen.getByText(
    "OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md",
  );
});

test("shows an error of the back end", async () => {
  backEnd({
    find_tools: () => found([fake]),
    list_radios: () => [],
    receivers: () => [],
    start_receiver: () => {
      throw "cannot start it";
    },
  });
  render(<ReceiversWindow />);
  await userEvent.click(await screen.findByRole("button", { name: "Start" }));
  expect((await screen.findByRole("alert")).textContent).toContain("cannot start it");
});

test("says when a running receiver goes silent", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  backEnd({ find_tools: () => found([]), receivers: () => [running] });
  render(<ReceiversWindow />);
  await screen.findByText("Starting");
  await act(() => vi.advanceTimersByTimeAsync(5_000));
  expect(screen.queryByText(/No status for/)).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(7_000));
  screen.getByText(/No status for 1\d s/);
  await tell({ event: "status", id: 1, status: {} });
  expect(screen.queryByText(/No status for/)).toBeNull();
});

const line = (seq: number): LogLine => ({ seq, at_ms: 0, source: "message", text: `line ${seq}` });

test("the log has each line once and only this receiver's", async () => {
  backEnd({ receivers: () => [running], receiver_log: () => [line(0), line(1)] });
  render(<LogWindow id={1} />);
  await screen.findByText("line 1");
  await tell({ event: "log", id: 1, line: line(1) });
  await tell({ event: "log", id: 2, line: { ...line(9), text: "another receiver's" } });
  await tell({ event: "log", id: 1, line: line(2) });
  const shown = screen.getAllByRole("listitem").map((l) => l.querySelector("span")?.textContent);
  expect(shown).toEqual(["line 0", "line 1", "line 2"]);
  expect(screen.getByLabelText<HTMLInputElement>("Command line").value).toBe(running.command_line);
});

test("merge puts lines in order", () => {
  const seqs = (l: LogLine[]) => l.map((x) => x.seq);
  expect(seqs(merge([line(0), line(1), line(2)], [line(2), line(3)]))).toEqual([0, 1, 2, 3]);
  expect(seqs(merge([], [line(5)]))).toEqual([5]);
});
