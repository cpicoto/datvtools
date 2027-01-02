// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

// Fails if a package that ends up in the application has a licence that was not agreed to.
// (Development tools are not shipped. The Rust side is checked by cargo deny.)

import { readFileSync } from "node:fs";

const allowed = new Set(["MIT", "Apache-2.0", "Apache-2.0 OR MIT", "MIT OR Apache-2.0"]);
const lock = JSON.parse(readFileSync(new URL("../package-lock.json", import.meta.url), "utf8"));
const shipped = Object.entries(lock.packages).filter(([path, p]) => path && !p.dev);
const bad = shipped.filter(([, p]) => !allowed.has(p.license));
for (const [path, p] of bad) console.error(`${path}: ${p.license ?? "no licence given"}`);
console.log(`${shipped.length} shipped packages, ${bad.length} with a licence that is not allowed`);
process.exit(bad.length ? 1 : 0);
