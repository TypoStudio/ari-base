//! A product's own integration test files, as modules of the one test binary (`tests/integration.rs`).
//! Ari Base ships this file with no modules and never changes it, so the list here is yours and an
//! upstream merge leaves it alone. Add each new `tests/*.rs` as
//!
//! ```text
//! #[path = "../my_feature.rs"]
//! mod my_feature;
//! ```
//!
//! A file that sets something process-wide (`HOME`, a global hook) gets its own `[[test]]` in
//! `Cargo.toml` instead, like `m3_gaps`.
