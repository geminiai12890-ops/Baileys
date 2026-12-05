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
- R-2 (`src/noise.rs`): Noise_XX_25519_AESGCM_SHA256 handshake +
  3-byte length framing, a faithful port of
  `src/Utils/noise-handler.ts`. State lives inside the
  `ConnectionCore` (design rule B2). Gated in TS by
  `BAILEYS_HYBRID_NOISE=1` (`makeNoiseHandlerHybrid` /
  `verifyNoiseCertificateChainHybrid` in the bridge), default off,
  pure-TS fallback; no socket call sites rewired yet. Proven by
  `native/noise-interop.test.mjs` (certificate parity with 7.0.2's
  verifier incl. error strings, byte-identical handshake output vs
  the TS handler, transport interop both directions through a
  mirrored mock server, chunk splits at every byte position).

- R-3 (`src/proto.rs`): WAProto protobuf encode/decode at the wire
  level, guided by `src/protoschema.rs`, **generated** from
  `WAProto/WAProto.proto` by `node native/gen-proto.mjs` (closure of
  Message, WebMessageInfo, HandshakeMessage, ClientPayload + the
  Syncd app-state family; the same script emits the TS-side table
  `src/Hybrid/proto-schema.ts`). Gated in TS by
  `BAILEYS_HYBRID_PROTO=1` (`encodeProtoHybrid` / `decodeProtoHybrid`),
  default off, pure-TS fallback; no call sites rewired. Proven by
  `native/proto-parity.test.mjs` (byte-for-byte encode parity and
  cross-decode structural parity vs protobufjs, incl. unknown fields)
  and `native/proto-routing.test.mjs`.

## R-3 rulings worth knowing

- **waproto was assessed and rejected for this bridge** (spike against
  crates.io `waproto =0.8.0`, pinned): its own crate docs state the
  generator "disables unknown-field preservation globally", and the
  spike confirmed decode→re-encode drops unknown fields — a hard
  requirement here. It also generates its types at build time from
  whatsapp-rust's own descriptor (~90 s for a trivial consumer in
  debug), its schema is not Baileys' `WAProto.proto`, and it is
  pre-1.0 with the churn the design already flags for wacore. prost
  types generated from `WAProto.proto` were rejected on the same
  ground (prost has no unknown-field retention). The chosen codec is
  schema-guided wire-level encode/decode: the schema only
  distinguishes nested messages from strings/bytes and validates wire
  categories, so unknown fields round-trip byte-for-byte.
  (Empirical footnote: protobufjs's generated decode *also* drops
  unknown fields — the premise that it retains them did not survive
  testing. The Rust path is strictly better here, and objects carrying
  `$$unknown` are always routed to Rust for that reason.)
- **WPF1 flat format** (one crossing per message, B1): header
  `'WPF1' + str typeName`, then entries `u32be fieldNo + u8 class +
  payload` — class 0 varint (u64be, TS pre-applies zigzag/sign
  extension), 1 length-delimited string/bytes, 2 nested message
  (u32be len + recursive entry stream), 3/4 fixed32/64 (wire-order
  bytes), 5 packed (elemClass + count + values), 6 unknown (wireType
  + raw payload). TS unflatten mirrors protobufjs's constructor shape
  (repeated fields default to `[]`, maps to `{}`).
- **Caller-provided output buffers (`protoEncodeInto` /
  `protoDecodeInto` + `*Size`):** napi 2's Vec→Uint8Array/Buffer
  return conversion measured ~3 µs/KB (~185 µs at 64 KB; a pure echo
  export ran at 5.4k ops/s), while writing into a caller-provided
  Buffer ran at 323k ops/s for the same 64 KB. Input Buffers are free
  (3M ops/s). This tax applies to the R-1/R-2 Vec-returning exports
  too — it was part of what earlier phases recorded as "transit cost"
  — but those phases are closed; the into-pattern is the rule from
  R-3 onward. Contract: `*Into` returns bytes written, or 0 when the
  buffer is too small; the bridge then queries `*Size` and retries
  once with an exact buffer.
- **Routing: TS by default at every size.** The Phase 4 bench
  (`bench/proto-bench.mjs`) found no crossover in the realistic range
  (encode 0.04–0.27x, decode 0.004–0.22x of protobufjs from 13 B to
  256 KB): protobufjs's generated code is JIT-optimized object
  walking, and the bridge pays the same walk in generic schema loops
  plus transit. Default thresholds are therefore
  `Number.MAX_SAFE_INTEGER` (env-overridable; 0 forces Rust). The
  codec's value lands in later combined ops (R-4/R-6), where message
  bytes are processed inside Rust without a TS object walk.
- **Decode strictness divergence (deliberate):** the Rust decoder
  rejects truncated/malformed wire with `PROTO_DECODE: …`;
  protobufjs's generated readers silently clamp a truncated final
  field. `decodeProtoHybrid` does not mask a `PROTO_DECODE` verdict
  with the TS fallback (bridge failures — panics, unavailability —
  still fall back). Small inputs still take the TS path under the
  default thresholds and keep the lenient behaviour.
- **Two bench bugs were caught and fixed in-phase:** the first bench
  run let V8 dead-code-eliminate unused results (TS "decoded" 256 KB
  at 429 GB/s), fixed by consuming results into a sink; and
  `containsUnknowns` originally walked `Uint8Array` values with
  `Object.values` (every byte a property — ~2 ms per 64 KB
  thumbnail), fixed by only walking plain objects/arrays.

## R-2 rulings worth knowing

- **Certificate verification is full-chain, 7.0.2 semantics**:
  intermediate must name the root as issuer and be signature-valid
  under the root key; leaf must name the intermediate and be valid
  under its key; leaf key must equal the handshake's server static
  key. The root defaults to WhatsApp's pinned `WA_CERT_DETAILS`;
  `noiseCertificateRoot` (root public key + optional serial) is the
  supported override for mock/test servers. There is deliberately
  no expiry/validity-window check — 7.0.2 performs none.
- **The signature scheme is not textbook XEdDSA.** libsignal's
  `Curve.verify` (curve25519-js, a ref10 `crypto_sign` port) clamps
  the raw Curve25519 private key into an Ed25519 scalar and smuggles
  the Edwards point's sign bit in the top bit of the signature's
  last byte. Verification restores the sign from `signature[63]`,
  masks it out of S, and checks the plain Ed25519 equation. A
  sign-0-only XEdDSA verifier rejects ~half of valid signatures
  (measured); see `xeddsa_verify` in `src/noise.rs`.
- **Inbound buffering is capped** (`MAX_BUFFERED_BYTES` = one maximal
  3-byte-length frame + 64 KiB): the TS handler buffers without a
  cap. Overshoot returns `NOISE_FRAME_TOO_LARGE` and clears the
  buffer (the connection ends; the process never crashes). This is
  the one deliberate behavioural divergence from the TS handler, per
  the design's R-2 maximum-frame requirement.
- **No key material is logged** anywhere in the noise path, and
  error strings never contain key bytes (§11).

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
