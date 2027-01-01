#!/bin/sh
# Builds the type checker for the playground: site/hesson.wasm
set -e
cd "$(dirname "$0")/.."
rustup target list --installed | grep -q '^wasm32-unknown-unknown$' || rustup target add wasm32-unknown-unknown
# Checking a program recurses deeply, so it gets a larger stack than the usual 1 MB
RUSTFLAGS="-C link-arg=-zstack-size=67108864 -C strip=symbols" \
  cargo build -p hesson-web --profile web --locked --target wasm32-unknown-unknown --target-dir target/web
cp target/web/wasm32-unknown-unknown/web/hesson_web.wasm site/hesson.wasm
ls -l site/hesson.wasm
