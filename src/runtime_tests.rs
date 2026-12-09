//! Unit tests of the runtime's start (`cargo test --lib --no-default-features`).

use std::sync::OnceLock;

use super::{runtime, started};

#[test]
fn the_runtime_starts_once_and_is_shared() {
    let first = runtime().unwrap();
    let second = runtime().unwrap();
    assert!(std::ptr::eq(first, second));
    assert_eq!(first.block_on(async { 6 * 7 }), 42);
}

#[test]
fn a_runtime_that_cannot_start_is_a_reason_and_is_not_tried_again() {
    static CELL: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    fn refuse() -> std::io::Result<tokio::runtime::Runtime> {
        Err(std::io::Error::other("no threads left"))
    }
    fn never() -> std::io::Result<tokio::runtime::Runtime> {
        panic!("a refused start is kept, not retried")
    }
    let reason = started(&CELL, refuse).unwrap_err();
    assert_eq!(
        reason,
        "the database runtime could not start: no threads left"
    );
    assert_eq!(started(&CELL, never).unwrap_err(), reason);
}
