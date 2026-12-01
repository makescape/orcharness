//! The bench of termorcharness: use cases played by a real engine and checked by termorcharness,
//! and engines without a model for the boundary cases.
//!
//! - [`usecase`]: fixture repo + real engine turns + checks run by termorcharness
//! - [`engines`]: engines without a model for boundary probe cases
pub mod engines;
pub mod usecase;
