#!/bin/sh
# Build the native core and place the addon where the TS bridge loads it.
# Ruling (IMPLEMENTATION_LOG): built with plain cargo instead of
# @napi-rs/cli so no package.json/lockfile changes are needed; the cdylib
# produced by the napi crate is a valid Node addon once named *.node.
set -e
cd "$(dirname "$0")"
. "$HOME/.cargo/env"
cargo build --release
case "$(uname -s)" in
  Darwin) cp target/release/libbaileys_native.dylib index.node ;;
  MINGW*|MSYS*) cp target/release/baileys_native.dll index.node ;;
  *) cp target/release/libbaileys_native.so index.node ;;
esac
echo "built native/index.node"
