//! Port 1:1 of `./reference/hermes-agent/toolset_distributions.py`:
//! all 17 probabilistic toolset distributions + `+`-grouped compound toolsets
//! (`browser+search`) with deterministic seeded RNG sampling.

use std::collections::BTreeMap;

use rand::Rng;

/// Definition of one probabilistic toolset distribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolsetDistribution {
    pub name: &'static str,
    pub description: &'static str,
    /// `(entry, probability_percent)` where `entry` may be a bare toolset (`"web"`)
    /// or a `+`-grouped compound (`"browser+search"`).
    pub toolsets: &'static [(&'static str, u8)],
}

/// All 17 canonical toolset distributions matching `toolset_distributions.py::DISTRIBUTIONS` 1:1.
pub const ALL_DISTRIBUTIONS: &[ToolsetDistribution] = &[
    ToolsetDistribution {
        name: "default",
        description: "All available tools, all the time",
        toolsets: &[
            ("web", 100),
            ("vision", 100),
            ("image_gen", 100),
            ("terminal", 100),
            ("file", 100),
            ("browser", 100),
        ],
    },
    ToolsetDistribution {
        name: "image_gen",
        description: "Heavy focus on image generation with vision and web support",
        toolsets: &[
            ("image_gen", 90),
            ("vision", 90),
            ("web", 55),
            ("terminal", 45),
        ],
    },
    ToolsetDistribution {
        name: "research",
        description: "Web research with vision analysis and reasoning",
        toolsets: &[
            ("web", 90),
            ("browser", 70),
            ("vision", 50),
            ("terminal", 10),
        ],
    },
    ToolsetDistribution {
        name: "science",
        description: "Scientific research with web, terminal, file, and browser capabilities",
        toolsets: &[
            ("web", 94),
            ("terminal", 94),
            ("file", 94),
            ("vision", 65),
            ("browser", 50),
            ("image_gen", 15),
        ],
    },
    ToolsetDistribution {
        name: "development",
        description: "Terminal, file tools, and reasoning with occasional web lookup",
        toolsets: &[("terminal", 80), ("file", 80), ("web", 30), ("vision", 10)],
    },
    ToolsetDistribution {
        name: "safe",
        description: "All tools except terminal for safety",
        toolsets: &[
            ("web", 80),
            ("browser", 70),
            ("vision", 60),
            ("image_gen", 60),
        ],
    },
    ToolsetDistribution {
        name: "balanced",
        description: "Equal probability of all toolsets",
        toolsets: &[
            ("web", 50),
            ("vision", 50),
            ("image_gen", 50),
            ("terminal", 50),
            ("file", 50),
            ("browser", 50),
        ],
    },
    ToolsetDistribution {
        name: "minimal",
        description: "Only web tools for basic research",
        toolsets: &[("web", 100)],
    },
    ToolsetDistribution {
        name: "terminal_only",
        description: "Terminal and file tools for code execution tasks",
        toolsets: &[("terminal", 100), ("file", 100)],
    },
    ToolsetDistribution {
        name: "terminal_web",
        description: "Terminal and file tools with web search for documentation lookup",
        toolsets: &[("terminal", 100), ("file", 100), ("web", 100)],
    },
    ToolsetDistribution {
        name: "creative",
        description: "Image generation and vision analysis focus",
        toolsets: &[("image_gen", 90), ("vision", 90), ("web", 30)],
    },
    ToolsetDistribution {
        name: "reasoning",
        description: "Heavy research/reasoning distribution with minimal other tools",
        toolsets: &[("web", 90), ("file", 60), ("terminal", 20)],
    },
    ToolsetDistribution {
        name: "browser_use",
        description: "Full browser-based web interaction with search, vision, and page control",
        toolsets: &[("browser", 100), ("web", 80), ("vision", 70)],
    },
    ToolsetDistribution {
        name: "browser_only",
        description: "Only browser automation tools for pure web interaction tasks",
        toolsets: &[("browser", 100)],
    },
    ToolsetDistribution {
        name: "browser_tasks",
        description: "Browser-focused distribution with web_search for finding URLs (Google blocks direct browser searches)",
        toolsets: &[("browser+search", 97), ("vision", 12), ("terminal", 15)],
    },
    ToolsetDistribution {
        name: "terminal_tasks",
        description: "Terminal-focused distribution with high terminal/file availability, occasional other tools",
        toolsets: &[
            ("terminal", 97),
            ("file", 97),
            ("web", 97),
            ("browser", 75),
            ("vision", 50),
            ("image_gen", 10),
        ],
    },
    ToolsetDistribution {
        name: "mixed_tasks",
        description: "Mixed distribution with high browser, terminal, and file availability for complex tasks",
        toolsets: &[
            ("browser", 92),
            ("terminal", 92),
            ("file", 92),
            ("web", 35),
            ("vision", 15),
            ("image_gen", 15),
        ],
    },
];

pub fn get_distribution(name: &str) -> Option<&'static ToolsetDistribution> {
    ALL_DISTRIBUTIONS.iter().find(|d| d.name == name)
}

pub fn validate_distribution(name: &str) -> bool {
    get_distribution(name).is_some()
}

pub fn list_distributions() -> BTreeMap<&'static str, &'static ToolsetDistribution> {
    ALL_DISTRIBUTIONS.iter().map(|d| (d.name, d)).collect()
}

/// Split a bare toolset name (`"web"`) or `+`-grouped compound (`"browser+search"`).
pub fn entry_members(entry: &str) -> Vec<&str> {
    entry
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Sample toolsets from `distribution_name` using `rng`.
///
/// Each entry rolls independently with its `%` probability. A `+`-grouped compound
/// (`"browser+search"`) rolls once so all its members co-occur atomically.
/// Falls back to the highest-probability entry if nothing was rolled.
pub fn sample_toolsets_from_distribution<R: Rng + ?Sized>(
    distribution_name: &str,
    rng: &mut R,
) -> Result<Vec<String>, String> {
    let dist = get_distribution(distribution_name)
        .ok_or_else(|| format!("Unknown distribution: {distribution_name}"))?;
    let mut selected = Vec::new();
    for &(entry, prob) in dist.toolsets {
        let roll: f64 = rng.random::<f64>() * 100.0;
        if roll < f64::from(prob) {
            for member in entry_members(entry) {
                selected.push(member.to_string());
            }
        }
    }
    if selected.is_empty()
        && let Some(&(best_entry, _)) = dist.toolsets.iter().max_by_key(|(_, p)| *p)
    {
        for member in entry_members(best_entry) {
            selected.push(member.to_string());
        }
    }
    Ok(selected)
}
