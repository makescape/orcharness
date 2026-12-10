//! The bench of termorch: use cases played by a real engine and checked by termorch,
//! and engines without a model for the boundary cases.
//!
//! - [`usecase`]: fixture repo + real engine turns + checks run by termorch
//! - [`engines`]: engines without a model for boundary probe cases
pub mod engines;
pub mod usecase;
