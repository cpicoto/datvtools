// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

import { useCallback, useEffect, useState } from "react";
import * as api from "./api";
import type { Found, Receiver, ReceiverEvent } from "./api";
import { ReceiverRow } from "./ReceiverRow";
import { ToolCard } from "./ToolCard";

/** The list after an event. A receiver that is not in it is added at the end. */
export function withEvent(list: Receiver[], e: ReceiverEvent): Receiver[] {
  switch (e.event) {
    case "changed": {
      const known = list.some((r) => r.id === e.receiver.id);
      return known
        ? list.map((r) => (r.id === e.receiver.id ? e.receiver : r))
        : [...list, e.receiver];
    }
    case "status":
      return list.map((r) => (r.id === e.id ? { ...r, status: e.status } : r));
    case "log":
      return list;
  }
}

export function ReceiversWindow() {
  const [found, setFound] = useState<Found | null>(null);
  const [looking, setLooking] = useState(true);
  const [receivers, setReceivers] = useState<Receiver[]>([]);
  const [error, setError] = useState<string | null>(null);

  const look = useCallback(async () => {
    setLooking(true);
    try {
      setFound(await api.findTools());
    } catch (e) {
      setError(String(e));
    } finally {
      setLooking(false);
    }
  }, []);

  useEffect(() => {
    void look();
  }, [look]);

  useEffect(
    () =>
      api.follow(
        (e) => setReceivers((list) => withEvent(list, e)),
        () => {
          api.getReceivers().then(setReceivers, (e) => setError(String(e)));
        },
      ),
    [],
  );

  /** Runs what a button does and shows what went wrong. */
  const act = async (what: () => Promise<unknown>) => {
    setError(null);
    try {
      await what();
    } catch (e) {
      setError(String(e));
    }
  };

  const chooseFolder = () =>
    act(async () => {
      if (await api.chooseToolsFolder()) await look();
    });

  const remove = (id: number) =>
    act(async () => {
      await api.removeReceiver(id);
      setReceivers((list) => list.filter((r) => r.id !== id));
    });

  return (
    <main>
      {error && (
        <p className="notice bad" role="alert">
          {error} <button onClick={() => setError(null)}>Close</button>
        </p>
      )}
      <section aria-labelledby="running">
        <h1 id="running">Started</h1>
        {receivers.length === 0 ? (
          <p className="quiet">Nothing is running. Start a receiver below.</p>
        ) : (
          <ul className="rows">
            {receivers.map((r) => (
              <ReceiverRow
                key={r.id}
                receiver={r}
                onStop={() => act(() => api.stopReceiver(r.id))}
                onRestart={() => act(() => api.restartReceiver(r.id))}
                onRemove={() => remove(r.id)}
                onLog={() => act(() => api.openLog(r.id))}
              />
            ))}
          </ul>
        )}
      </section>
      <section aria-labelledby="tools">
        <header>
          <h1 id="tools">Available receivers</h1>
          <button onClick={() => void look()} disabled={looking}>
            {looking ? "Looking…" : "Look again"}
          </button>
          <button onClick={() => void chooseFolder()}>Choose folder…</button>
        </header>
        {found?.settings_error && <p className="notice bad">{found.settings_error}</p>}
        {found?.tools_folder && <p className="quiet path">Folder: {found.tools_folder}</p>}
        {found?.tools.length === 0 && (
          <p className="notice">
            No receivers found. Choose the folder you unpacked datvtools into; it holds programs such
            as datv-hackrf-rx.
          </p>
        )}
        <ul className="cards">
          {found?.tools.map((t) => (
            <ToolCard
              key={t.path}
              tool={t}
              onStart={(args, serial) => act(() => api.startReceiver(t.name, args, serial))}
            />
          ))}
        </ul>
      </section>
      <About />
    </main>
  );
}

/** The receivers that come with the application are based on OnAir, whose attribution goes with them. */
function About() {
  return (
    <details className="about quiet">
      <summary>About datvtools</summary>
      <p>Based on OnAir by Kristijonas Adomaitis - https://on-air.dev</p>
      <p>
        OnAir contributors: https://github.com/adswill/OnAir-SDR/blob/main/CONTRIBUTORS.md
      </p>
      <p>
        datvtools is free software under the GNU General Public License, version 3 or later, and comes
        without any warranty. LICENSE, NOTICE.md and ADDITIONAL-TERMS.md, beside the programs, have the
        terms and the credits. Source: https://github.com/cpicoto/datvtools
      </p>
    </details>
  );
}
