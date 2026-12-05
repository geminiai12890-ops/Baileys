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

## Phase 2 — R-1 WABinary codec in Rust

Skills: test-driven-development (parity harness written first, watched
failing on the missing exports), systematic-debugging (napi Buffer
return-path leak hunt; E0499 borrow fixes), verification-before-completion
(parity + bench + full jest + smoke, all fresh below).

- **Flat format WBF1** (design R-1, rule B1): one buffer per node tree —
  `u8 contentKind, str tag, u32be attrCount + string pairs, content as
  string / bytes / childCount + recursive nodes`, `str = u32be len +
  utf8`. TS flattens in ONE pass into a growable buffer; Rust encodes
  from borrowed byte slices (zero String allocs on the encode path) and
  decodes into `Cow` strings (dictionary tokens borrow the 'static
  tables). Documented in `native/README.md`.
- **Port fidelity:** `native/src/codec.rs` ports encode.ts/decode.ts
  including quirks — token precedence over nibble/hex/JID, `parseInt`
  agent → domainType, `jidDecode` split rules, FB_JID/INTEROP_JID
  decode-only tags. Token tables are **generated** from the TS constants
  (`native/gen-tokens.mjs` → `native/src/tokens.rs`, DICT_VERSION 3);
  the Rust token map is built in the same order as TS (singles, then
  dictionaries overwriting).
- **TDD RED:** `native/codec-parity.test.mjs` first failed with
  `native must export encodeNodeStanza`. **GREEN: 243 fixtures pass** —
  the 5 Task 0 workloads, ~38 hand-built edge cases (empty/long/unicode
  strings incl. BINARY_20 and BINARY_32 sizes, nibble/hex odd+even,
  JID plain/device/LID/hosted/agent/empty-user/group/broadcast, byte
  contents 0 B–1.1 MB, deep nesting, 40 attrs), 200 seeded generated
  trees, and hand-crafted FB_JID/INTEROP_JID decode fixtures. Checks per
  fixture: Rust encode == TS encode byte-for-byte; TS decode of Rust
  bytes == TS decode of TS bytes; Rust decode (via WBF1 + unflatten)
  == TS decode.
- **Systematic debugging — the "leak":** the first bench run showed
  fanout-64 decode at 1,437 ops/s and bench RSS ballooning to 2.2 GB.
  Isolation (per-export loops, forced GC) showed RSS growing ~output
  size per call on the codec exports only. Root cause #1: napi 2's
  by-value `Buffer::from(Vec<u8>)` return path never reclaims the Vec.
  Switching returns to bindgen `Uint8Array` (proper finalizer) plus a
  settle test (GC + event-loop turns) proved the remainder is
  allocator high-water, not a leak: after settling, a second 30k-decode
  batch added **0 MB**. Ruling recorded in `native/README.md`.
- **Performance work:** three flatten implementations were measured
  (per-string Buffers → two-pass exact-size → single-pass growable);
  Rust-side: FNV-1a token map (std SipHash was slow on short keys),
  byte-based nibble/hex packing (was a `Vec<char>` per JID string),
  borrowed-slice encode parse, `Cow` decode strings, unflatten without
  subarray allocs and with view (not copy) byte contents — matching the
  TS decoder's slice semantics.
- **Benchmark** (`bench/codec-bench-rust.mjs`, same methodology as
  Task 0 — median of 3, bridge path incl. flatten/unflatten; TS
  baseline from `bench/BASELINE.md`):

  | Workload | Encode Rust vs TS | Decode Rust vs TS |
  |---|---:|---:|
  | ack | 73,179 vs 180,915 (0.40×) | 113,020 vs 426,411 (0.27×) |
  | text-1to1 | 65,524 vs 89,096 (0.74×) | 81,545 vs 350,628 (0.23×) |
  | fanout-8 | 19,028 vs 11,360 (1.68×) | 18,939 vs 54,928 (0.34×) |
  | fanout-64 | **3,190 vs 1,017 (3.14×)** | 3,118 vs 7,929 (0.39×) |
  | appstate-patch | 52,342 vs 33,670 (1.55×) | 63,461 vs 269,575 (0.24×) |

  Honest scorecard against the R-1 verification line: parity 100% ✓;
  fanout-64 encode ≥3× ✓ (3.14× this run; earlier runs 2.82–3.12×, so
  it sits at the gate, not comfortably above it); appstate-patch encode
  ≥3× ✗ (1.55× — at 1.1 KB the fixed napi/flatten overhead dominates;
  small stanzas are slower through the bridge in both directions, ack
  encode 0.40×). **Decode through the bridge is slower than TS at every
  size** (0.23–0.39×): the flat format forces a second tree walk
  (unflatten) that the single-pass TS decoder doesn't pay. Native-only
  decode (pre-flattened comparison excluded) is 8,220 ops/s on
  fanout-64 vs TS 7,929 — the loss is the flat transit, not the Rust.
  Implication, not hidden: enabling `BAILEYS_HYBRID_CODEC` today pays
  off only for large-stanza encode; a size threshold in the bridge
  would be the sensible follow-up before any call-site rewiring.
- **Bridge wiring:** `encodeBinaryNodeHybrid` / `decodeBinaryNodeHybrid`
  in `src/Hybrid/bridge.ts`, gated by `BAILEYS_HYBRID_CODEC=1`, TS
  fallback on any native error (incl. `COMPRESSED:` rejection).
  No existing `src/WABinary` or socket call sites were modified.
- **Verification (fresh):** parity 243/243 ✓; `node
  native/smoke.test.mjs` → all assertions passed ✓; full jest
  **505/505 tests, 36/36 suites** ✓ (the deliberate-panic stderr line
  during the run is the Task 1 smoke export, cosmetic as before).

## Phase 2 tidy-up — R-1 size threshold + decode ruling

Skills: executing-plans (tidy-up completed before R-2 starts, per Jev's
standing rule), test-driven-development (routing test written first,
watched failing on the missing stats/test-hook exports; one test bug
found and fixed during GREEN — the TS decoder is async and the test
initially compared against an un-awaited Promise), systematic-debugging
(the flatten-first threshold regression, root-caused by micro-benchmark
before fixing), verification-before-completion (all numbers below are
fresh runs in this session).

- **Crossover measurement** (`bench/codec-bench-crossover.mjs`, new;
  TS and bridge measured in the same process per workload, median of
  3, 800 ms runs; flat = flattened WBF1 bytes):

  | Workload | Encoded B | Flat B | Bridge/TS encode |
  |---|---:|---:|---:|
  | ack | 29 | 113 | 0.37x |
  | text-1to1 | 245 | 349 | 0.80x |
  | fanout-1 | 284 | 434 | 0.98x |
  | payload-512 | 551 | 653 | 1.41x |
  | fanout-2 | 529 | 753 | 1.35x |
  | fanout-4 | 1,019 | 1,391 | 1.54x |
  | fanout-8 | 1,999 | 2,667 | 1.89x |
  | fanout-16 | 3,959 | 5,219 | 2.24x |
  | fanout-32 | 7,879 | 10,323 | 2.65x |
  | fanout-64 | 15,719 | 20,531 | 3.47x |
  | payload-16384 | 16,423 | 16,525 | up to 12.9x (noisy) |

  The bands separate cleanly: every workload below 512 flat bytes
  loses or ties, every workload at/above 653 flat bytes wins by
  >= 1.35x. **Chosen threshold: 512 estimated flat bytes**, overridable
  via `BAILEYS_HYBRID_CODEC_MIN_BYTES`.
- **Decision cost matters (systematic debugging):** the first
  implementation flattened the node to learn its size, then encoded —
  small stanzas paid flatten (~11 us for an ack, micro-measured) + TS
  encode and got *slower* (ack ~101k vs 181k ops/s). The decision now
  uses `estimatedFlatLength`: a summation walk over string lengths
  (UTF-16 length == UTF-8 bytes for the ASCII that dominates tags,
  keys and JIDs; non-ASCII underestimates, which can only misroute a
  borderline node to TS — a perf miss, never a correctness issue,
  since both paths are parity-identical). The flag check on the hot
  path also reads `process.env.BAILEYS_HYBRID_CODEC` directly instead
  of building the flag name per call through `isHybridEnabled`.
- **Final thresholded ratios** (same crossover bench, final build):
  ack 0.83x, text-1to1 0.87x, fanout-1 0.93x, fanout-2 1.15x,
  fanout-4 1.48x, fanout-8 1.74x, fanout-16 2.06x, fanout-32 1.84x,
  fanout-64 3.11x, payload-512 1.14x, payload-1024 1.70x,
  payload-2048 2.40x, payload-4096 3.37x, payload-8192 5.13x,
  payload-16384 2.97x. Honest residue: the sub-threshold workloads no
  longer pay codec work, but they still pay the ~1 us per-call
  decision overhead (env read + native check + estimate walk + stats)
  against a 5–16 us TS encode, so the 29-byte ack sits at 0.83x and
  text-1to1 at 0.87x rather than exactly 1.00x; run-to-run variance on
  this shared-CPU box is roughly +/-10%. Every realistic message
  stanza from fanout-2 up now wins through the bridge.
- **Decode ruling:** `decodeBinaryNodeHybrid` no longer routes
  through the bridge at all — it always uses the TS codec (documented
  in the bridge and `native/README.md`). Rationale, unchanged from
  Phase 2 evidence: native-only decode is on par with TS (8,220 vs
  7,929 ops/s on fanout-64); the loss is the WBF1 flat transit's
  second tree walk, not the Rust. The native decoder stays exported
  for the parity harness.
- **Routing observability:** the bridge now exports
  `getCodecRoutingStats` / `resetCodecRoutingStats` (rustEncode,
  tsEncode, tsDecode, nativeFallbacks) and a test-only
  `__setEncodeNodeStanzaForTesting` hook, following the Task 1
  `__testNativePanic` precedent.
- **Verification (fresh):** `node native/codec-routing.test.mjs` →
  all assertions passed (small → TS, large → Rust, decode always TS,
  env override both directions, injected native error → byte-identical
  TS fallback, flag off → TS). Parity: **243/243** fixtures still
  pass. Smoke test: all assertions passed. Full jest: one run gave
  503/505 with exactly the 2 pre-existing link-preview failures from
  the Phase 0 baseline, and a repeat run gave **505/505, 36/36
  suites** — those 2 tests are environment-flaky (DNS/fetch), as
  already recorded in Phase 0/1; no existing source files were
  modified by this tidy-up. `bench/codec-bench-rust.mjs` with the
  threshold active: fanout-64 encode 3,112 ops/s in one run (3.06x
  baseline) and decode now measures the TS path (7,730 ops/s on
  fanout-64, ~baseline). Note: that bench process's RSS climbed to
  ~785–885 MB end-of-run in both tidy-up runs — a bench-process
  footprint under back-to-back decode loops (allocator/GC high-water,
  the same class ruled on in Phase 2), not a per-account figure; the
  Task 0 baseline process ended at 164 MB on its lighter loop mix.

## Not done / next

- No push performed (main agent pushes via GitHub API after review).
- R-1 is now fully tidied: parity 100%, encode wins where it should,
  decode honestly stays TS. Next per design: R-2 Noise + framing in
  Rust — noting the Phase 2 lesson that per-stanza fixed bridge
  overhead dominates small inputs.
