// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

import { useCallback, useEffect, useId, useRef, useState } from "react";
import * as api from "./api";
import type { Radio, Tool } from "./api";

interface Props {
  tool: Tool;
  onStart: (args: string, serial: string | null) => Promise<void>;
}

type Radios = { looking: true } | { looking: false; found: Radio[]; error: string | null };

/** One receiver program: which radios it sees, and what to start it with. */
export function ToolCard({ tool, onStart }: Props) {
  const id = useId();
  const [args, setArgs] = useState("");
  const [radios, setRadios] = useState<Radios>({ looking: true });
  const [serial, setSerial] = useState("");
  const [starting, setStarting] = useState(false);
  const described = tool.description !== null;
  const last = useRef(0);

  const look = useCallback(
    async (withArgs: string) => {
      // an older answer that comes later is dropped
      const mine = ++last.current;
      setRadios({ looking: true });
      let next: Radios;
      try {
        next = { looking: false, found: await api.listRadios(tool.name, withArgs), error: null };
      } catch (e) {
        next = { looking: false, found: [], error: String(e) };
      }
      if (mine === last.current) setRadios(next);
    },
    [tool.name],
  );

  useEffect(() => {
    if (described) void look("");
  }, [look, described]);

  const start = async () => {
    setStarting(true);
    await onStart(args, chosen || null);
    setStarting(false);
  };

  // only radios that can be told apart, and only for a receiver that can be told which
  const canChoose = tool.description?.parameters.some((p) => p.flag === "--serial") ?? false;
  const found = radios.looking ? [] : radios.found;
  const choices = canChoose ? found.filter((r) => r.serial) : [];
  const chosen = choices.some((r) => r.serial === serial) ? serial : "";

  return (
    <li className="card">
      <h2>{tool.name}</h2>
      {tool.description ? (
        <>
          <p className="quiet">
            {[tool.description.hardware, tool.description.version].filter(Boolean).join(", version ")}
          </p>
          <div className="radios">
            {radios.looking && <span className="quiet">Looking for radios…</span>}
            {!radios.looking && radios.error && <span className="bad">{radios.error}</span>}
            {!radios.looking && !radios.error && found.length === 0 && (
              <span className="quiet">No radio found.</span>
            )}
            {choices.length > 1 ? (
              <label>
                Radio{" "}
                <select value={chosen} onChange={(e) => setSerial(e.target.value)}>
                  <option value="">Any</option>
                  {choices.map((r) => (
                    <option key={r.serial} value={r.serial}>
                      {r.label}
                    </option>
                  ))}
                </select>
              </label>
            ) : (
              found.map((r, i) => <span key={i}>{r.label}</span>)
            )}
            <button onClick={() => void look(args)} disabled={radios.looking}>
              Look for radios
            </button>
          </div>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void start();
            }}
          >
            <label htmlFor={id}>Options</label>
            <input
              id={id}
              value={args}
              onChange={(e) => setArgs(e.target.value)}
              placeholder="--freq 435.25 --bw 2 --udp 127.0.0.1:5600"
              spellCheck={false}
              autoCapitalize="off"
              autoComplete="off"
            />
            <button className="main" type="submit" disabled={starting}>
              Start
            </button>
          </form>
        </>
      ) : (
        <p className="quiet">
          It cannot be started from here, because it did not describe itself: {tool.error}
        </p>
      )}
      <p className="quiet path">{tool.path}</p>
    </li>
  );
}
