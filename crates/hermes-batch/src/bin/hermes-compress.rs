//! `hermes-compress` CLI entrypoint (`trajectory_compressor.py` 1:1 port).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use hermes_batch::compressor::{CompressCliArgs, CompressionConfig, compress_jsonl_file};
use hermes_providers::ProviderTransport;
use hermes_providers::auxiliary::AuxiliaryClient;
use hermes_providers::chat_completions::{ChatCompletionsConfig, ChatCompletionsTransport};
use hermes_types::traits::AuxiliaryLlm;

fn build_auxiliary_llm(model: &str) -> Option<Arc<dyn AuxiliaryLlm>> {
    let api_key = std::env::var("OPENAI_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("OPENROUTER_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })?;
    let base_url = std::env::var("OPENAI_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("OPENROUTER_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "https://openrouter.ai/api/v1".to_string());
    let transport: Arc<dyn ProviderTransport> = Arc::new(
        ChatCompletionsTransport::new(ChatCompletionsConfig::new(base_url, Some(api_key))).ok()?,
    );
    Some(Arc::new(AuxiliaryClient::new(transport, model.to_string())))
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = CompressCliArgs::parse();
    let cfg = CompressionConfig {
        target_max_tokens: args.target_max_tokens,
        summary_target_tokens: args.summary_target_tokens,
        protect_last_n_turns: args.protect_last_n_turns,
        summarization_model: args.summarization_model.clone(),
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
    let aux = build_auxiliary_llm(&cfg.summarization_model);

    match compress_jsonl_file(&args.input, &output_path, &cfg, aux).await {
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
