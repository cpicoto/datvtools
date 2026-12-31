// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import * as api from "./api";
import type { LogLine, Receiver } from "./api";

/** As many as the back end keeps. */
const MAX_LINES = 2000;

/** Both lists in order, each line once: a line can come as an event and in the log asked for. */
export function merge(a: LogLine[], b: LogLine[]): LogLine[] {
  const last = a.at(-1);
  const first = b[0];
  const all =
    !last || !first || first.seq > last.seq
      ? [...a, ...b]
      : [...new Map([...a, ...b].map((l) => [l.seq, l])).values()].sort((x, y) => x.seq - y.seq);
  return all.slice(-MAX_LINES);
}

const time = (ms: number) => new Date(ms).toLocaleTimeString([], { hour12: false });

/** The messages of one receiver and the command line it was started with. */
export function LogWindow({ id }: { id: number }) {
  const [lines, setLines] = useState<LogLine[]>([]);
  const [receiver, setReceiver] = useState<Receiver | null>(null);
  const [error, setError] = useState<string | null>(null);
  const list = useRef<HTMLOListElement>(null);
  // follows the end until the user scrolls up
  const atEnd = useRef(true);

  useEffect(
    () =>
      api.follow(
        (e) => {
          if (e.event === "log" && e.id === id) setLines((l) => merge(l, [e.line]));
          if (e.event === "changed" && e.receiver.id === id) setReceiver(e.receiver);
        },
        () => {
          const failed = (e: unknown) => setError(String(e));
          api.getLog(id).then((log) => setLines((l) => merge(log, l)), failed);
          api
            .getReceivers()
            .then((all) => setReceiver((r) => r ?? all.find((x) => x.id === id) ?? null), failed);
        },
      ),
    [id],
  );

  useLayoutEffect(() => {
    if (list.current && atEnd.current) list.current.scrollTop = list.current.scrollHeight;
  }, [lines]);

  return (
    <main className="log">
      {error && (
        <p className="notice bad" role="alert">
          {error}
        </p>
      )}
      <label htmlFor="command">Command line</label>
      <input
        id="command"
        readOnly
        value={receiver?.command_line ?? ""}
        onFocus={(e) => e.target.select()}
      />
      <ol
        ref={list}
        aria-label="Messages"
        tabIndex={0}
        onScroll={(e) => {
          const l = e.currentTarget;
          atEnd.current = l.scrollHeight - l.scrollTop - l.clientHeight < 8;
        }}
      >
        {lines.map((l) => (
          <li key={l.seq} className={l.source}>
            <time>{time(l.at_ms)}</time> <span>{l.text}</span>
          </li>
        ))}
      </ol>
    </main>
  );
}
