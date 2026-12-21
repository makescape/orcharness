//! The bench of orcharness: use cases played by a real engine and checked by orcharness,
//! and engines without a model for the boundary cases.
//!
//! - [`usecase`]: fixture repo + real engine turns + checks run by orcharness
//! - [`engines`]: engines without a model for boundary probe cases
#![deny(missing_docs)]

pub mod engines;
pub mod usecase;
