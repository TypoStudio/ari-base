//! Standalone P4 lane A data helpers, independent of runtime registry and storage.
// Remove this allowance when P4 wires the module into the runtime.
#![allow(dead_code)]

pub mod environment;
pub mod identity;
pub mod model;
pub mod usage;

#[cfg(test)]
mod data_tests;
