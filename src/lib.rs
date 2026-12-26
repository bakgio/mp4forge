#![cfg_attr(docsrs, feature(doc_cfg))]

//! Read, inspect and rewrite MP4 and ISOBMFF files.
//!
//! - Use [`probe::probe`] for a track summary or [`probe::probe_bytes`] for an in-memory file.
//! - Use [`walk`] to traverse boxes, [`extract`] to read selected boxes and [`boxes`] for typed payloads.
//! - Use [`rewrite`] to change selected payloads, [`writer`] to build boxes and [`sidx`] to refresh a segment index.
//! - Use [`cli`] to reuse command handlers and report formatters, including [`cli::divide`] for HLS and DASH.
//!
//! # Optional features
//!
//! The default API is synchronous. The CLI stays synchronous with any combination of features.
//!
//! - `async` adds Tokio I/O for seekable readers and writers, including `tokio::fs::File` and
//!   in-memory cursors. Run independent files in separate tasks with `tokio::spawn`.
//! - `mux` adds the `mux` module for importing tracks, writing flat or fragmented MP4s and
//!   inspecting samples. Combine it with `async` for Tokio-based muxing.
//! - `decrypt` supports Common Encryption (`cenc`, `cens`, `cbc1`, `cbcs`), PIFF, OMA DCF,
//!   Marlin IPMP and IAEC. Combine it with `async` for file-backed Tokio operations.
//! - `serde` enables serialization and deserialization of [`cli::probe`] and [`cli::dump`]
//!   report types. Serde uses Rust field names. The CLI has its own JSON and YAML schemas.

#[cfg(test)]
extern crate self as mp4forge;

/// Tokio-based async I/O traits for the additive library-side async surface.
#[cfg(feature = "async")]
#[cfg_attr(docsrs, doc(cfg(feature = "async")))]
pub mod async_io;
mod avc;
/// Bit-level reader and writer helpers used by the codec layer.
pub mod bitio;
/// Box definitions and registry helpers.
pub mod boxes;
pub mod cli;
/// Descriptor-driven binary codec primitives.
pub mod codec;
/// Feature-gated synchronous decryption types and helpers.
#[cfg(feature = "decrypt")]
#[cfg_attr(docsrs, doc(cfg(feature = "decrypt")))]
pub mod decrypt;
/// Resolved common-encryption metadata helpers built on typed box models.
pub mod encryption;
/// Path-based box extraction helpers, including typed convenience reads.
pub mod extract;
/// Four-character box identifier support.
pub mod fourcc;
mod fragment;
mod fragment_time;
/// MP4 box header parsing and encoding helpers.
pub mod header;
mod hevc;
mod language;
#[cfg(feature = "mux")]
#[cfg_attr(docsrs, doc(cfg(feature = "mux")))]
pub mod mux;
mod nal;
mod pending_output;
pub mod probe;
#[cfg(any(feature = "decrypt", feature = "mux"))]
pub(crate) mod queue;
mod report_text;
/// Path-based typed payload rewrite helpers built on the writer layer.
pub mod rewrite;
mod sample_size;
pub mod sidx;
/// Stable field-order string rendering for descriptor-backed boxes.
pub mod stringify;
/// Depth-first structure walking with path tracking and lazy payload access.
pub mod walk;
/// Box-writing helpers with header backfill support.
pub mod writer;

/// Four-character box identifier type.
pub use fourcc::FourCc;
/// Common header-related exports used by downstream callers.
pub use header::{BoxInfo, HeaderError, HeaderForm, LARGE_HEADER_SIZE, SMALL_HEADER_SIZE};
