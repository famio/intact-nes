# Benchmarks

Tools for making the core faster without changing what it does.

- `check.sh` hashes every frame and sample the core makes on the NES ROMs in `.test-data`: the
  test ROMs, and any of your own in `.test-data/bench`. `check.sh --save` keeps the hashes, and a
  later `check.sh` says which ROMs changed. Save before a change meant only to be faster, and check
  after it.
- The `bench` example times a ROM: `cargo run --release --example bench -- <rom.nes>`.
