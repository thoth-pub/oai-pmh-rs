//! Transport adapters for `oai-pmh-rs`.
//!
//! This module contains optional integrations that bind the transport-agnostic
//! OAI-PMH protocol engine to specific HTTP frameworks.
//!
//! ## Available Integrations
//!
//! - [`actix`] *(feature: `actix`)* — handlers for Actix Web applications,
//!   providing ready-to-use endpoints for OAI-PMH requests.
//!
//! ## Design
//!
//! Transport layers are kept separate from the core protocol logic to ensure
//! maximum flexibility. You can use the [`crate::core`] module directly in any
//! environment, or enable a transport adapter for convenience.
//!
//! Additional integrations may be added in the future.
#[cfg(feature = "actix")]
pub mod actix;
