# baileys-native

NAPI-RS native core for the hybrid Baileys design. Build with
`native/build.sh` (plain `cargo build --release`; the cdylib is copied
to `native/index.node`, where `src/Hybrid/bridge.ts` loads it).

## Modules

- Task 1: `ConnectionCore` lifecycle — opaque `u64`/`BigInt` handles in
  a registry, `ping` flat-buffer round-trip, every entry point wrapped
  in `catch_unwind` so a Rust panic returns a structured `PANIC:` error
  instead of killing the Node process.
- R-1 (`src/codec.rs`): WABinary codec, a faithful port of
  `src/WABinary/{encode,decode}.ts`. Token tables live in
  `src/tokens.rs`, **generated** from the TS constants (DICT_VERSION 3)
  by `node native/gen-tokens.mjs` after `npm run build` — never
  hand-edit them.

## WBF1 flat format (one crossing per stanza, design rule B1)

```
magic: 4 bytes 'WBF1'
node := u8 contentKind (0 none, 1 string, 2 bytes, 3 children)
        str tag, u32be attrCount, (str key, str value)*
        content := str | (u32be len + raw bytes)
                 | (u32be childCount + node*)
str  := u32be byteLen + utf8 bytes
```

`encodeNodeStanza` consumes WBF1 and produces stanza bytes (leading
0x00 prefix included, exactly like the TS encoder).
`decodeNodeStanza` consumes stanza bytes and produces WBF1 for
`unflattenNode` in the bridge. Compressed frames (prefix bit 1) are
rejected with a `COMPRESSED:` error so the TS side falls back to its
inflating decoder.

## Rulings worth knowing

- **Return values use bindgen `Uint8Array`, never `Buffer::from(Vec)`.**
  In napi 2 the by-value `Buffer` return path leaks the Vec allocation
  per call (measured ~24 MB RSS per 1k fanout-64 decodes before the
  fix). The Uint8Array conversion attaches a finalizer that reclaims
  the Vec. Under tight synchronous loops RSS still rises to an
  allocator high-water mark (external-buffer finalizers lag GC), but it
  plateaus: a second identical 30k-decode batch added 0 MB after the
  first had settled. Not a leak; noted so nobody re-diagnoses it.
- The codec is gated in TS by `BAILEYS_HYBRID_CODEC=1`
  (`encodeBinaryNodeHybrid` / `decodeBinaryNodeHybrid` in the bridge),
  default off, with pure-TS fallback on any native error. Existing
  `src/WABinary` call sites are not rewired yet.
- **Encode is size-gated (R-1 tidy-up).** Through the bridge, Rust
  encode only wins above a measured crossover: workloads under ~500
  flattened (WBF1) bytes lose to TS (ack 0.37x, text-1to1 0.80x,
  fanout-1 0.98x), everything at/above 653 flat bytes wins by at least
  1.35x (`bench/codec-bench-crossover.mjs`). The bridge therefore
  routes encode to Rust only when the estimated flattened length is
  >= 512 bytes (`BAILEYS_HYBRID_CODEC_MIN_BYTES` overrides, compared
  against the estimate). The estimate is a summation walk using string
  lengths — no flattening happens before the decision.
- **Decode is NOT routed through the bridge.** Native-only decode is
  on par with TS (8,220 vs 7,929 ops/s on fanout-64), but the WBF1
  flat transit forces a second tree walk (`unflattenNode`) that made
  bridge decode slower than TS at every measured size (0.23–0.39x).
  `decodeBinaryNodeHybrid` therefore always uses the TS codec until
  that transit cost is solved; `decodeNodeStanza` remains exported for
  the parity harness only.
- Verify with `node native/codec-parity.test.mjs` (byte parity vs the
  TS codec, 243 fixtures), `node native/codec-routing.test.mjs`
  (threshold routing, env override, native-error fallback) and
  `node bench/codec-bench-rust.mjs` (same methodology as
  `bench/BASELINE.md`).
