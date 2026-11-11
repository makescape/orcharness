//! The bench of escape: use cases played by a real engine and checked by escape,
//! and engines without a model for the boundary cases.
//!
//! - [`usecase`]: fixture repo + real engine turns + checks run by escape
//! - [`engines`]: engines without a model for boundary probe cases
pub mod engines;
pub mod usecase;
