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
