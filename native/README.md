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
- Verify with `node native/codec-parity.test.mjs` (byte parity vs the
  TS codec, 243 fixtures) and `node bench/codec-bench-rust.mjs`
  (same methodology as `bench/BASELINE.md`).
