#!/bin/sh
# Build the native core and place the addon where the TS bridge loads it.
# Ruling (IMPLEMENTATION_LOG): built with plain cargo instead of
# @napi-rs/cli so no package.json/lockfile changes are needed; the cdylib
# produced by the napi crate is a valid Node addon once named *.node.
set -e
cd "$(dirname "$0")"
. "$HOME/.cargo/env"
# R-5 ruling (Phase 6 log): build for the CPU that runs the addon.
# With the generic x86-64 target the aes/sha2 crates fall back to
# software backends; target-cpu=native enables AES-NI/SHA-NI, which is
# what the design's §10.5 hardware-crypto gate assumes. The addon is
# built per deployment (this script), never shipped as a prebuilt
# binary, so the non-portability costs nothing here.
RUSTFLAGS="-C target-cpu=native" cargo build --release
case "$(uname -s)" in
  Darwin) cp target/release/libbaileys_native.dylib index.node ;;
  MINGW*|MSYS*) cp target/release/baileys_native.dll index.node ;;
  *) cp target/release/libbaileys_native.so index.node ;;
esac
echo "built native/index.node"
