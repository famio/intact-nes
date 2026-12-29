#!/bin/sh
# Downloads third-party test data into .test-data/, which is never committed.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DATA="$ROOT/.test-data"
NES6502_COMMIT=2f6980a2d95757486c7bee24355c360e40e2a224
NES_TEST_ROMS_COMMIT=95d8f621ae55cee0d09b91519a8989ae0e64753b
ACCURACY_COIN_COMMIT=a4807f1cd4d0ef47e86a599b9acc04e5d09ab1b7

mkdir -p "$DATA"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# SingleStepTests' 2A03 cases (1 GiB unpacked): only the nes6502 folder is checked out.
if [ ! -d "$DATA/nes6502" ]; then
  git -C "$work" init -q nes6502
  git -C "$work/nes6502" config core.sparseCheckout true
  echo "nes6502/v1/" > "$work/nes6502/.git/info/sparse-checkout"
  git -C "$work/nes6502" fetch -q --depth 1 --filter=blob:none https://github.com/SingleStepTests/65x02.git "$NES6502_COMMIT"
  git -C "$work/nes6502" checkout -q FETCH_HEAD
  mv "$work/nes6502/nes6502/v1" "$DATA/nes6502"
fi

# blargg's and others' NES test ROMs, as collected by christopherpow.
if [ ! -d "$DATA/nes-test-roms" ]; then
  git -C "$work" init -q nes-test-roms
  git -C "$work/nes-test-roms" fetch -q --depth 1 https://github.com/christopherpow/nes-test-roms.git "$NES_TEST_ROMS_COMMIT"
  git -C "$work/nes-test-roms" checkout -q FETCH_HEAD
  rm -rf "$work/nes-test-roms/.git"
  mv "$work/nes-test-roms" "$DATA/nes-test-roms"
fi

# 100thCoin's AccuracyCoin: 147 NES tests on one NROM cart, results in RAM from $0400.
if [ ! -d "$DATA/AccuracyCoin" ]; then
  git -C "$work" init -q AccuracyCoin
  git -C "$work/AccuracyCoin" fetch -q --depth 1 https://github.com/100thCoin/AccuracyCoin.git "$ACCURACY_COIN_COMMIT"
  git -C "$work/AccuracyCoin" checkout -q FETCH_HEAD
  rm -rf "$work/AccuracyCoin/.git"
  mv "$work/AccuracyCoin" "$DATA/AccuracyCoin"
fi
