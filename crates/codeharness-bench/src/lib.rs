//! The bench of codeharness: use cases played by a real engine and checked by codeharness,
//! and engines without a model for the boundary cases.
//!
//! - [`usecase`]: fixture repo + real engine turns + checks run by codeharness
//! - [`engines`]: engines without a model for boundary probe cases
pub mod engines;
pub mod usecase;
