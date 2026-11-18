//! Standalone P4 lane A building blocks. See README.md for verification and integration contracts.
#![doc = include_str!("README.md")]
// Remove this allowance when P4 wires the module into the runtime.
#![allow(dead_code)]

pub mod environment;
pub mod identity;
pub mod model;
#[cfg(unix)]
mod private_fs;
#[cfg(unix)]
pub mod templates;
pub mod usage;

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
mod data_tests;
