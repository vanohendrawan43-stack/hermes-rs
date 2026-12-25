//! `hermes-compress` CLI entrypoint (`trajectory_compressor.py` 1:1 port).

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use hermes_batch::compressor::{CompressCliArgs, CompressionConfig, compress_jsonl_file};

#[tokio::main]
async fn main() -> ExitCode {
    let args = CompressCliArgs::parse();
    let cfg = CompressionConfig {
        target_max_tokens: args.target_max_tokens,
        summary_target_tokens: args.summary_target_tokens,
        protect_last_n_turns: args.protect_last_n_turns,
        summarization_model: args.summarization_model,
        max_concurrent_requests: args.max_concurrent_requests,
        skip_under_target: args.skip_under_target,
        save_over_limit: args.save_over_limit,
        ..Default::default()
    };

    let output = args.output.unwrap_or_else(|| {
        let stem = args
            .input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("trajectories");
        let parent = args
            .input
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        parent.join(format!("{stem}_compressed.jsonl"))
    });
    let output_path: PathBuf = output;

    match compress_jsonl_file(&args.input, &output_path, &cfg, None).await {
        Ok(metrics) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&metrics).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Fatal error: {e}");
            ExitCode::FAILURE
        }
    }
}
