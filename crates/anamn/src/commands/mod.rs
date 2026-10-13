//! Per-command execution, one module per command group (P5a, #103). `run()`
//! keeps key resolution and dispatch; command bodies live here.

pub mod capture;
pub mod completions;
pub mod context;
pub mod doctor;
pub mod entity;
pub mod export;
pub mod extract;
pub mod hook;
pub mod import;
pub mod import_git;
pub mod key;
pub mod links;
pub mod maintain;
pub mod mcp;
pub mod notes;
pub mod profile;
pub mod query;
pub mod reflect;
pub mod remember;
pub mod review;
pub mod sync;
pub mod token;
pub mod transitions;
