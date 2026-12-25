//! `hermes-batch` CLI entrypoint (`batch_runner.py` 1:1 port).

use std::process::ExitCode;

use clap::Parser;
use hermes_batch::runner::{
    BatchCliArgs, BatchRunner, BatchRunnerConfig, default_batch_agent_factory,
    format_distributions_listing,
};
use hermes_types::wire::ReasoningEffort;

fn split_csv(raw: Option<String>) -> Vec<String> {
    raw.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = BatchCliArgs::parse();
    if args.list_distributions {
        print!("{}", format_distributions_listing());
        return ExitCode::SUCCESS;
    }

    let Some(dataset_file) = args.dataset_file else {
        eprintln!("Error: --dataset_file is required");
        return ExitCode::FAILURE;
    };
    let Some(run_name) = args.run_name else {
        eprintln!("Error: --run_name is required");
        return ExitCode::FAILURE;
    };

    let reasoning_effort = args
        .reasoning_effort
        .as_deref()
        .and_then(ReasoningEffort::parse_str);

    let cfg = BatchRunnerConfig {
        dataset_file,
        output_root: args.output_dir,
        run_name,
        batch_size: args.batch_size,
        distribution: args.distribution,
        num_workers: args.num_workers,
        max_turns: args.max_turns,
        model: args.model,
        base_url: args.base_url,
        api_key: args.api_key,
        reasoning_effort,
        reasoning_disabled: args.reasoning_disabled,
        providers_allowed: split_csv(args.providers_allowed),
        providers_ignored: split_csv(args.providers_ignored),
        providers_order: split_csv(args.providers_order),
        provider_sort: args.provider_sort,
        max_samples: args.max_samples,
        seed: 42,
    };

    let runner = match BatchRunner::new(cfg, default_batch_agent_factory()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error: {e}");
            return ExitCode::FAILURE;
        }
    };

    match runner.run(args.resume).await {
        Ok(stats) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&stats).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Fatal error: {e}");
            ExitCode::FAILURE
        }
    }
}
