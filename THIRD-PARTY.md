# Third-party software

Confluo is MIT licensed (see `LICENSE`). It is an independent implementation: no source
code was copied from any other download manager. The benchmark baseline is a separate
open-source app, used unmodified from its own repository.

Confluo links the following components. Each keeps its own licence; the exact
versions are pinned in `Cargo.lock` and `app/pnpm-lock.yaml`.

| Component | Licence |
|---|---|
| tokio, hyper, hyper-util, http-body-util, bytes | MIT |
| rustls, tokio-rustls | Apache-2.0 / MIT / ISC |
| ring | Apache-2.0 and ISC |
| webpki-roots (Mozilla CA list) | CDLA-Permissive-2.0 |
| socket2, libc, url, serde, serde_json, thiserror, base64, percent-encoding, sha2, sha1, md-5 | MIT / Apache-2.0 |
| windows-sys | MIT / Apache-2.0 |
| idna (reads internationalised host names) | MIT / Apache-2.0 |
| Magika `standard_v3_3` model, its settings and its table of file types by Google (`crates/confluo-engine/assets/magika`, licence beside it; the numbers are in `weights.bin`, made from the makers' `model.onnx` by `scripts/kind-weights.py`; SHA-256 of the ONNX file fe2d2eb49c5f88a9e0a6c048e15d6ffdf86235519c2afc535044de433169ec8c) | Apache-2.0 |
| Tauri and its plugins | MIT / Apache-2.0 |
| SolidJS | MIT |
| Archivo typeface | SIL Open Font License 1.1 |

Run `cargo tree --workspace --edges normal` for the complete list.
