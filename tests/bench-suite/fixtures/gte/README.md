# Offline GTE hardware vectors

`test-all.le32` is the register table from Jakub Czekański’s MIT-licensed [PS1 test suite](https://github.com/JaCzekanski/ps1-tests/tree/master/gte/test-all), converted without running an emulator. Its [license](LICENSE) is included here. It contains test data, not firmware or a game. Only Rust unit tests include it; neither release library embeds it.

There are 1,150 records: 50 register-only cases and 50 for each of the 22 documented commands. Each record is 129 little-endian 32-bit words: the 32 input data registers, 32 input control registers, command (`ffffffff` for transfers only), then all 64 expected readbacks. The [replay](../../../../crates/obelisk-core-psx/src/devices/gte/tests/test_all.rs) writes all registers in the upstream order. This checks settled values; it does not test instruction hazards or command latency.

Content pins:
- `gte/test-all/tests.c`, after LF normalization: SHA-256 `10136d1335069b8f8e4d5e3f1c1f197a7c4ec1e7606ece1aa658a8c0d1706240`.
- `test-all.le32`, 593,400 bytes: SHA-256 `3e16d6c567c756a9a22c07f6cfb4c722dc649a950c502eef75cb3369b9182073`.

Normal tests need no download. To verify the conversion from a matching upstream checkout, run `python3 tests/bench-suite/import_gte_vectors.py /path/to/ps1-tests/gte/test-all/tests.c --check` from the workspace. Without `--check` the importer regenerates the data from that pinned source.
