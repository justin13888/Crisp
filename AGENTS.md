# Crisp

## Boundaries

- Treat `spec/` as the source of truth: `spec/crisp-v1.cddl` is normative for
  the format's structure, and `spec/README.md` defines its semantics.
- `core/` is the single implementation of the format. `server/` is a thin
  application layer over it.
- `client/` is a thin UI layer over `crisp-wasm`, its entire engine: no
  format, crypto, unit, or protocol logic in TS.
- The `mcp/` tool names are a contract with the separate `crisp-skills`
  repository (`docs/mcp.md`).

## Code Style

- Contract-driven development: Define the interfaces and data structures first, along with all test cases, before implementing the actual logic.
- Cohesion: All code should be split into cohesive modules that have a single responsibility and clear interfaces. Encapsulate unnecessary details.
- Minimalism: Choose to use a dependency if it reduces the scope of testing and quantity of code and as long as it does not compromise on performance and required capabilities.
- Traceability: all critical processes are verbosely logged so it is clear what happened after the fact and recovery can be feasible. Use INFO logs where necessary and DEBUG,TRACE aggressively for all critical processes. Logs should be structured and easily queryable. Instrument hot paths (e.g. major functions) for performance monitoring and debugging in production.
- Mocking: Use mocks for all external dependencies and critical internal processes. This allows us to have deterministic tests and easily simulate edge cases and failure scenarios that are hard to reproduce with real dependencies. Do not try to wire up two incomplete complex systems to mock each other.

## Quality

Validate with the `Justfile` recipes (`just --list`) and, for the client, the
scripts in `client/package.json`.

- When `just file-size` fails, split the file rather than adding it to
  `scripts/file-size-baseline.txt`. The baseline only shrinks: a listed file
  may not grow, and an entry whose file is back within its package's threshold
  must be removed.
- The client loads `crisp-wasm` from the git-ignored
  `client/public/crisp-wasm/`: run `just wasm` to (re)generate it. That also
  refreshes `client/src/generated/crisp.d.ts`, which is committed; CI fails if
  it is stale.

## Code quality rules

- **Core / server / mcp (Rust):** All `pub` items need doc comments. Return `Result` for fallible operations — no `unwrap()`/`expect()` outside tests and `main`. `cargo clippy` runs with `-D warnings`; keep it clean.
- **Client (TypeScript):** No `any` — use `unknown` with type guards. `tsconfig.json` strict mode plus `noUnused*` flags are on; keep them passing. Untrusted input (files, network bodies) enters only as bytes and is decoded and verified in Rust; values returned by `crisp-wasm` are typed by the generated declarations. Data the client reads back from its own storage is narrowed with a guard before use.
- Keep the data model aligned with `spec/` — a format change updates the CDDL, `spec/README.md`, `core/`, the compliance suite (`just compliance`), and the generated declarations (`just wasm`) in the same change. A server route change regenerates `spec/openapi.json` (`just openapi`).
- `spec/ingredients/` changes only through `just ingredients`: edit a rule or an override in `tools/ingredients/rules/`, never the generated files. Prefer a class-level rule to a per-entry override, and never rename or delete a published slug (`replaced_by` merges).
