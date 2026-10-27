//! Catalog and ingestion primitives for the experimental v4 ingester.
#![forbid(unsafe_code)]
pub mod acquire;
pub mod catalog;
pub mod extract;
mod extract_legacy;
pub mod fetch;
mod hash;
pub mod layout;
pub mod log;
pub mod parse;
pub mod pass;
pub mod store;
