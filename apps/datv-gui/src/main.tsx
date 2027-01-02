// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { LogWindow } from "./LogWindow";
import { ReceiversWindow } from "./ReceiversWindow";
import "./style.css";

// every window loads this page; the address says which one it is
const log = new URLSearchParams(window.location.search).get("log");
const root = document.getElementById("root");
if (root) {
  createRoot(root).render(
    <StrictMode>{log ? <LogWindow id={Number(log)} /> : <ReceiversWindow />}</StrictMode>,
  );
}
