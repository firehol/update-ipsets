//! Catalog and ingestion primitives for the experimental v4 ingester.
#![deny(unsafe_code)]
pub mod acquire;
pub mod catalog;
pub mod daemon;
pub mod extract;
mod extract_legacy;
pub mod fetch;
mod hash;
pub mod layout;
pub mod log;
pub mod merge;
pub mod parse;
pub mod pass;
pub mod provider;
pub mod store;
