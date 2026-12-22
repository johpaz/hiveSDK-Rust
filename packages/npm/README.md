# Hive SDK Rust — npm

A Rust agent engine with JavaScript and TypeScript tools and providers. Node >=24; Bun is not required.

```bash
npm install @johpaz/hive-sdk-rust
```

The package ships a prebuilt native binding for each supported platform (six, installed as optional dependencies), so installing it needs no Rust toolchain.

Working from a checkout of the repository: from this folder run `npm run build:native` and `npm test`. To build both development bindings, run `python3 scripts/build-dev.py` from the project root.

See the root README for examples, limits and the distribution plan.
