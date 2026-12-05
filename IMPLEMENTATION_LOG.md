# Implementation Log — Hybrid TS+Rust (fork of Baileys v7.0.2)

Branch: `hybrid/ts-rust-v1` · Baseline commit: `161a8bf` (v7.0.2)
Design: `2026-12-05-baileys-ts-rust-hybrid.md` (FINAL — §11 binding 7.0.2
security requirements; §12 decisions: Node `ws` transport first, no Rust
event filter in v1, TS store is the source of truth).
Execution approved by Jev in plain words on 2026-12-05 after an
execution-risk check blocked the first attempt.

Superpowers skills applied: **executing-plans** (inline, task-by-task,
ledgered rulings), **test-driven-development** (smoke test written and
watched failing before the bridge existed), **systematic-debugging**
(root-cause before fixes), **verification-before-completion** (every
claim below is backed by a command run in this session).

---

## Phase 0 — Baseline (Task 0)

Skill: executing-plans (setup), verification-before-completion.

- `npm install`: exit 0, 798 packages. Note: repo `AGENTS.md` prefers
  Yarn 4 via Corepack; npm was used per the task brief. npm rewrote
  `yarn.lock` (14k-line diff) and created `package-lock.json` — both
  reverted/removed before committing, per repo rules.
- Pre-change jest baseline on the pristine tree (`npm test`):
  **505 tests — 503 passed, 2 failed; 36 suites — 35 passed, 1 failed.**
  Both failures pre-existing in `src/__tests__/Utils/link-preview.test.ts`
  (`getUrlInfo request handling` credential-to-thumbnail cases, a
  DNS/fetch-environment behaviour, unrelated to codec/hybrid work).
- `npm run build`: exit 0.
- Bench harness created: `bench/README.md` (workload definitions),
  `bench/codec-bench.mjs` (pure-TS WABinary codec, median of 3 runs),
  results in `bench/BASELINE.md`. Headline numbers (AMD EPYC 9D64,
  4 vCPUs, Node v24.22.1): fanout-64 encode **1,017 ops/s** (15,719 B),
  decode **7,929 ops/s**; ack encode 180,915 ops/s; text-1to1 encode
  89,096 ops/s; appstate-patch encode 33,670 ops/s. Bench process RSS
  86.5 MB → 164.0 MB (harness footprint, not per-account).
- Explicitly not measured (needs live WhatsApp accounts): per-account
  RSS, end-to-end latency, real history-sync time/RAM, event-loop lag
  under traffic. No numbers claimed for these.
- Committed: `5ac3d44 bench: Task 0 pure-TS codec baseline harness and numbers`.

## Phase 1 — Bridge + ConnectionCore skeleton (Task 1)

Skills: test-driven-development (RED first), systematic-debugging
(napi u64 compile failure), verification-before-completion.

- TDD RED: `native/smoke.test.mjs` written first; ran and failed with
  `Cannot find module './index.node'` — the expected failure.
- Rust toolchain: rustup installed into `~/.cargo`;
  **cargo 1.100.1, rustc 1.100.1**.
- `native/` NAPI-RS crate (napi 2.16, napi-derive 2.16):
  - Opaque handle registry: `createCore`/`destroyCore`/`coreCount`,
    cores keyed by `u64` id (JS `BigInt`), TS never sees a pointer (B6).
  - `ping(id, Buffer) -> Buffer` flat-buffer round-trip (B1).
  - Every entry point wrapped in `catch_unwind` (`guard`), panics return
    structured errors (`PANIC: <msg>`, `CORE_NOT_FOUND: …`) per B5.
  - Release profile: `lto = true`, `codegen-units = 1`,
    `panic = "unwind"` (panic="abort" forbidden — §10.5).
  - `testPanic` test-only export.
- Systematic debugging, one real failure: first cargo build failed
  (E0277, `u64: FromNapiValue` not satisfied for function arguments in
  napi 2). Root cause: napi 2 exposes 64-bit ids to JS as `BigInt`;
  argument positions must use `napi::bindgen_prelude::BigInt`. Fixed by
  switching argument types to `BigInt` (`get_u64()`), return stays `u64`.
- Ruling: built with plain `cargo build --release` + copy of the cdylib
  to `native/index.node` (`native/build.sh`) instead of adding
  `@napi-rs/cli` — avoids package.json/lockfile churn in a Yarn-4 repo.
  Cost if wrong: a future move to napi-cli prebuilds would rename the
  artifact path; the bridge loads `native/index.node` in one place.
- TS side: `src/Hybrid/bridge.ts` (task instruction naming wins over the
  plan's `src/Native/`) — lazy native load, `isNativeAvailable()`,
  `isHybridEnabled(module)` gated on env `BAILEYS_HYBRID_<MODULE>=1`
  (default off), `createHybridCore(module)` returning `null` for the
  pure-TS fallback when disabled/absent. **No existing socket code was
  rewired.**
- GREEN: `npm run build` exit 0; `node native/smoke.test.mjs` →
  **"smoke: all assertions passed"** — load, create→ping→destroy,
  unknown-core `CORE_NOT_FOUND`, triggered panic surfaced as `PANIC:`
  error with the process alive and the same core still usable
  afterwards. (Rust's default panic hook prints one line to stderr
  before `catch_unwind` intercepts; cosmetic, noted here.)
- Post-change jest: **505/505 tests passed, 36/36 suites** (exit 0).
  The 2 link-preview tests that failed in the pre-change baseline
  passed this run — they are environment-flaky and unrelated to this
  change (no existing source files were modified).

## Not done / next

- No push performed (main agent pushes via GitHub API after review).
- Next per design: R-1 WABinary codec in Rust with byte-for-byte parity
  tests against the TS codec on these Task 0 fixtures, behind the
  `BAILEYS_HYBRID_CODEC` flag.
