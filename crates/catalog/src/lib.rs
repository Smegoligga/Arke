//! User file catalog, rich media inspection helpers, BLAKE3 duplicate file detection, and
//! offline drive snapshots.
//!
//! This crate holds pure domain logic and background-thread I/O with no GPUI or OS UI dependency,
//! so it compiles and tests identically on Windows and Linux.

#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]

pub mod bulk_rename;
pub mod dedup;
pub mod inspect;
pub mod offline;
pub mod store;
