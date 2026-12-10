//! The Slint UI (`crates/ui/ui/*.slint`), compiled to Rust by `build.rs`.
//!
//! It is its own crate so that the generated code, which is slow to compile,
//! rebuilds only when the `.slint` files change, not with every change to the
//! app's Rust.

slint::include_modules!();
