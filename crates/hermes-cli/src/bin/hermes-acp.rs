//! Standalone `hermes-acp` stdio JSON-RPC IDE adapter binary.
//! Logs strictly to `stderr`; `stdout` is 100% reserved for ACP JSON-RPC 2.0 frames.

use std::process::ExitCode;

fn main() -> ExitCode {
    match hermes_cli::acp::run_acp_stdio_server() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("[hermes-acp] fatal: {msg}");
            ExitCode::FAILURE
        }
    }
}
