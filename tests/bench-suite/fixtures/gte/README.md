# GTE register vectors

The scalar GTE regression replays 1,150 cases from Jakub Czekański's MIT-licensed PS1 hardware test suite. Fifty cases exercise register transfers alone. Each of the 22 commands has another 50 cases. A record contains 129 little-endian 32-bit words. It starts with 32 input data registers and 32 input control registers, followed by one command and 64 expected readbacks. The transfer-only command word is `ffffffff`. These are settled register values. Timing and instruction hazards have separate tests. [Original suite](https://github.com/JaCzekanski/ps1-tests/tree/master/gte/test-all) · [MIT license](LICENSE) · [Rust replay](../../../../crates/obelisk-core-psx/src/devices/gte/tests/test_all.rs)

| File | SHA-256 |
|---|---|
| Upstream `gte/test-all/tests.c` after LF normalization | `10136d1335069b8f8e4d5e3f1c1f197a7c4ec1e7606ece1aa658a8c0d1706240` |
| Local `test-all.le32` (593,400 bytes) | `3e16d6c567c756a9a22c07f6cfb4c722dc649a950c502eef75cb3369b9182073` |

From the workspace root, verify the conversion with the command below. The checked-in vectors are test inputs and ordinary tests run offline. [Importer](../../import_gte_vectors.py)

```sh
python3 tests/bench-suite/import_gte_vectors.py /path/to/ps1-tests/gte/test-all/tests.c --check
```
