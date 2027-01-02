//! The `/model` list is a view of the full effort-aware catalog. Selecting a
//! result still uses the original entry, including its exact credential route.

use super::helpers::model_entry_base_name_ref;
use crate::tui::PickerEntry;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Effort {
    Compact,
    All,
    Only(&'static str),
}

/// Only whole words are selectors. In particular, `codex-max` is a model ID,
/// and `(med)` is the spelling inserted by picker tab completion.
fn parse_query(filter: &str) -> Option<(String, Effort)> {
    let mut words = Vec::new();
    let mut effort = Effort::Compact;
    for word in filter.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        let explicit = lower.strip_prefix("effort:");
        let level = explicit
            .or_else(|| lower.strip_prefix('(')?.strip_suffix(')'))
            .unwrap_or(&lower);
        let selector = match level {
            "all" | "" if explicit.is_some() => Effort::All,
            "med" => Effort::Only("medium"),
            "persistent" => Effort::Only("persistent"),
            _ => match jcode_provider_core::reasoning::canonical_reasoning_effort(level) {
                Some(level) => Effort::Only(level),
                None if explicit.is_some() => return None,
                None => {
                    words.push(word);
                    continue;
                }
            },
        };
        if effort != Effort::Compact && effort != selector {
            return None;
        }
        effort = selector;
    }
    Some((words.join(" "), effort))
}

pub(super) fn requested_level(filter: &str) -> Option<&'static str> {
    match parse_query(filter)?.1 {
        Effort::Only(level) => Some(level),
        _ => None,
    }
}

fn compact_rows(entries: &[PickerEntry]) -> Vec<usize> {
    // Entries are already ranked, but variants of one route need not be
    // adjacent. Keep the route's position even if its saved effort comes later.
    let mut slots = HashMap::new();
    let mut rows: Vec<usize> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let (Some(_), Some(route)) = (&entry.effort, entry.active_option()) else {
            rows.push(i);
            continue;
        };
        let key = (
            model_entry_base_name_ref(entry),
            route.provider.as_str(),
            route.api_method.as_str(),
        );
        let slot = *slots.entry(key).or_insert(rows.len());
        if slot == rows.len() {
            rows.push(i);
            continue;
        }
        let first = &entries[rows[slot]];
        if first.is_current || first.is_favorite {
            // Favorites are effort-specific. Shift+Tab must reach every pin.
            if entry.is_current || entry.is_favorite {
                rows.push(i);
            }
        } else if entry.is_current || entry.is_favorite || (entry.is_default && !first.is_default) {
            rows[slot] = i;
        }
    }
    rows
}

pub(super) fn filtered_rows(entries: &[PickerEntry], filter: &str) -> Vec<usize> {
    let Some((query, effort)) = parse_query(filter) else {
        return Vec::new();
    };
    let rows = match effort {
        Effort::Compact => compact_rows(entries),
        Effort::All => (0..entries.len()).collect(),
        Effort::Only(level) => entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                let matches = entry.effort.as_deref().map_or_else(
                    || {
                        entry.active_option().is_some_and(|route| {
                            super::model_route_effort_levels(&entry.name, route).contains(&level)
                        })
                    },
                    |effort| effort == level,
                );
                matches.then_some(i)
            })
            .collect(),
    };
    if query.is_empty() {
        return rows;
    }

    // Score the model and route, not the `(effort)` suffix. The stable sort
    // preserves release order for equal-quality hits, including expanded rows.
    let prepared = jcode_fuzzy::PreparedTokenQuery::new(&query);
    let lower = query.to_lowercase();
    let mut scored: Vec<_> = rows
        .into_iter()
        .filter_map(|i| {
            let entry = &entries[i];
            let name = model_entry_base_name_ref(entry);
            let score = prepared.score(&entry.model_filter_text(name))?;
            let exact = name.eq_ignore_ascii_case(&query);
            let name_lower = name.to_lowercase();
            let literal = lower
                .split_whitespace()
                .all(|word| name_lower.contains(word));
            Some((i, (exact, literal, score)))
        })
        .collect();
    scored.sort_by_key(|&(_, quality)| std::cmp::Reverse(quality));
    scored.into_iter().map(|(i, _)| i).collect()
}
