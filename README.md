<p align="center">
  <h1 align="center">mp4forge</h1>
  <p align="center">
    Rust library and CLI for inspecting, extracting, probing, muxing, and rewriting MP4 structures.
  </p>
  <p align="center">
    <a href="https://crates.io/crates/mp4forge"><img src="https://img.shields.io/crates/v/mp4forge.svg" alt="Crates.io"></a>
    &nbsp;&nbsp;
    <a href="https://docs.rs/mp4forge"><img src="https://img.shields.io/docsrs/mp4forge" alt="docs.rs"></a>
    &nbsp;&nbsp;
    <a href="LICENSE-MIT"><img src="https://img.shields.io/crates/l/mp4forge.svg" alt="License"></a>
    &nbsp;&nbsp;
    <img src="https://img.shields.io/badge/MSRV-1.88-blue.svg" alt="MSRV 1.88">
  </p>
</p>

---

[Rust API](https://docs.rs/mp4forge/latest/mp4forge/) · [CLI reference](https://docs.rs/mp4forge/latest/mp4forge/cli/) · [Examples](./examples)

## Installation

### Rust library

Choose the features you need. Cargo selects a version and records the dependency in `Cargo.toml`.

| Library support | Command |
| --- | --- |
| Core library without optional features | `cargo add mp4forge` |
| Tokio-based async I/O | `cargo add mp4forge --features async` |
| Flat and fragmented MP4 muxing | `cargo add mp4forge --features mux` |
| Decryption | `cargo add mp4forge --features decrypt` |
| Serde support for probe and dump reports | `cargo add mp4forge --features serde` |

Combine features with commas, as in `cargo add mp4forge --features mux,async`.

### CLI

| Installation | Command |
| --- | --- |
| Default commands | `cargo install mp4forge --locked` |
| Include `mux`, `inspect` and `decrypt` | `cargo install mp4forge --locked --features mux,decrypt` |
| From a local checkout | `cargo install --path . --locked` |

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in mp4forge by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
