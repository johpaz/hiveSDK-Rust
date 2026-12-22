# Hive SDK Rust — Python

A PyO3 binding with an asyncio API, tools and Python providers. Python >=3.10.

```bash
pip install johpaz-hive-sdk-rust
```

It is imported as `hive_sdk`. The wheels are abi3 and prebuilt for six platforms, so installing them needs no Rust toolchain.

Working from a checkout of the repository: build both bindings with `python3 scripts/build-dev.py` from the root, and add `packages/python/python` to `PYTHONPATH` to import `hive_sdk`. To build wheels yourself, run `maturin build --release` from this folder with Maturin installed.

See the root README for examples and limits.
