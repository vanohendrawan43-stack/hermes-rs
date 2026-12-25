//! Tool infrastructure (`ToolRegistry`, `ToolDispatcher`, parallel path-scoped
//! batch executor, Tool Search deferral bridge, schema sanitizer, argument
//! coercion, and `ApprovalGate` engine) for `hermes-rs`.

pub mod approval;
pub mod arg_coercion;
pub mod builtin;
pub mod deferral;
pub mod executor;
pub mod mcp;
pub mod registry;
pub mod schemas;
pub mod session_rules_tools;
pub mod toolsets;
