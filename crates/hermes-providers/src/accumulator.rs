//! Streamed tool-call delta assembly ported 1:1 from
//! `reference/hermes-agent/agent/chat_completion_helpers_tool_calls.py::_ToolCallAccumulator`.
//!
//! Handles provider quirks:
//! - Ollama-compatible endpoints reusing `index: 0` for every call in a parallel batch
//! - LM Studio / Kimi sending a fresh ID on every unnamed argument fragment
//! - MiniMax / NVIDIA NIM resending the full tool name on every chunk (assignment, not `+=`)
//! - Gemini `thought_signature` preservation
//! - Linear O(n) incremental bracket-depth scanning outside JSON strings

use std::collections::{BTreeMap, HashMap, HashSet};

use hermes_types::wire::{ToolCall, ToolCallFunction};

#[derive(Debug, Default, Clone)]
struct ArgScanState {
    parts_scanned: usize,
    depth: i32,
    in_string: bool,
    escaped: bool,
    started: bool,
}

#[derive(Debug, Clone)]
struct SlotEntry {
    id: String,
    name: String,
    thought_signature: Option<String>,
    arg_parts: Vec<String>,
    scan: ArgScanState,
}

/// Assembles streamed `ToolCallDelta` chunks into complete `ToolCall` values.
#[derive(Debug, Default)]
pub struct ToolCallAccumulator {
    slots: BTreeMap<usize, SlotEntry>,
    notified: HashSet<usize>,
    last_id_at_idx: HashMap<usize, String>,
    active_slot_by_idx: HashMap<usize, usize>,
}

impl ToolCallAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Merge one streamed delta; returns the tool name the first time a slot's name arrives.
    pub fn feed(
        &mut self,
        raw_index: Option<usize>,
        id: Option<&str>,
        name: Option<&str>,
        arguments: Option<&str>,
        thought_signature: Option<&str>,
    ) -> Option<String> {
        let raw_idx = raw_index.unwrap_or(0);
        let delta_id = id.unwrap_or("");

        let current_slot = *self.active_slot_by_idx.entry(raw_idx).or_insert(raw_idx);

        if !delta_id.is_empty()
            && let Some(prev_id) = self.last_id_at_idx.get(&raw_idx)
            && prev_id != delta_id
            && self.starts_new_call(name, current_slot)
        {
            let next_slot = self.slots.keys().next_back().map_or(0, |k| k + 1);
            self.active_slot_by_idx.insert(raw_idx, next_slot);
        }

        if !delta_id.is_empty() {
            self.last_id_at_idx.insert(raw_idx, delta_id.to_owned());
        }

        let idx = self.active_slot_by_idx[&raw_idx];
        let entry = self.slots.entry(idx).or_insert_with(|| SlotEntry {
            id: delta_id.to_owned(),
            name: String::new(),
            thought_signature: None,
            arg_parts: Vec::new(),
            scan: ArgScanState::default(),
        });

        if !delta_id.is_empty() {
            entry.id = delta_id.to_owned();
        }
        if let Some(n) = name
            && !n.is_empty()
        {
            // Assignment (not +=): MiniMax via NVIDIA NIM resends full name every chunk.
            entry.name = n.to_owned();
        }
        if let Some(a) = arguments
            && !a.is_empty()
        {
            entry.arg_parts.push(a.to_owned());
        }
        if let Some(sig) = thought_signature
            && !sig.is_empty()
        {
            entry.thought_signature = Some(sig.to_owned());
        }

        if !entry.name.is_empty() && self.notified.insert(idx) {
            Some(entry.name.clone())
        } else {
            None
        }
    }

    fn starts_new_call(&mut self, name: Option<&str>, slot: usize) -> bool {
        let Some(n) = name.filter(|s| !s.is_empty()) else {
            return false;
        };
        let Some(entry) = self.slots.get(&slot) else {
            return true;
        };
        if entry.name != n {
            return true;
        }
        self.arguments_closed(slot)
    }

    fn arguments_closed(&mut self, slot: usize) -> bool {
        let Some(entry) = self.slots.get_mut(&slot) else {
            return false;
        };
        let scan = &mut entry.scan;
        for part in &entry.arg_parts[scan.parts_scanned..] {
            for ch in part.chars() {
                if scan.in_string {
                    if scan.escaped {
                        scan.escaped = false;
                    } else if ch == '\\' {
                        scan.escaped = true;
                    } else if ch == '"' {
                        scan.in_string = false;
                    }
                } else if ch == '"' {
                    scan.in_string = true;
                } else if ch == '{' || ch == '[' {
                    scan.depth += 1;
                    scan.started = true;
                } else if ch == '}' || ch == ']' {
                    scan.depth -= 1;
                }
            }
        }
        scan.parts_scanned = entry.arg_parts.len();
        scan.started && scan.depth == 0 && !scan.in_string
    }

    /// Materialize all accumulated slots in slot order into `Vec<ToolCall>`.
    pub fn materialize(&self) -> Vec<ToolCall> {
        self.slots
            .values()
            .filter(|e| !e.name.is_empty())
            .map(|e| ToolCall {
                id: e.id.clone(),
                call_type: "function".to_string(),
                function: ToolCallFunction {
                    name: e.name.clone(),
                    arguments: e.arg_parts.concat(),
                },
                thought_signature: e.thought_signature.clone(),
                extra: BTreeMap::new(),
            })
            .collect()
    }
}
