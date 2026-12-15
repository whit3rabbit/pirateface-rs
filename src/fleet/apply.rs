//! What one plan asks the Smart Seeding directory to do: which models' missing files to fetch, and which
//! held files to evict. Pure decisions (no network, and the disk only to count held bytes), so the
//! budget and eviction rules are testable without a swarm. Eviction happens only when higher-priority
//! files need the space, and only for held files the plan's evict list names.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::plan::{Plan, PlanFile, PlanModel};
use super::store::{self, HeldFile};

/// One model's files the Smart Seeding directory does not hold yet.
#[derive(Debug, Clone, PartialEq)]
pub struct FetchJob {
    pub model: PlanModel,
    pub files: Vec<PlanFile>,
}

/// A file not fetched this cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub repo_id: String,
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decision {
    pub jobs: Vec<FetchJob>,
    pub evictions: Vec<HeldFile>,
    pub skipped: Vec<Skipped>,
}

/// The fetch jobs and evictions this plan needs, in plan order (the plan's priority order).
///
/// `held` is the manifest's entries with files that are gone already pruned. Bytes occupied by held
/// files count against the budget. Files are packed one at a time, the way the plan packs them: a
/// file is fetched only while the total stays within `budget_bytes`, evicting named held files first
/// when the space is not there. A file too big for the budget is skipped without evicting anything for
/// it. The plan's evict array is the set of eligible candidates, not a drop list: only the
/// least-priority candidates needed to free the space are dropped.
pub fn decide(plan: &Plan, held: &[HeldFile], budget_bytes: u64, fleet_dir: &Path) -> Decision {
    let budget = i128::from(budget_bytes);
    let mut decision = Decision::default();
    // Partials are on disk but unusable: the plan must still ask the node to fetch them.
    let held_keys: HashSet<(&str, &str)> = held
        .iter()
        .filter(|e| !e.partial)
        .map(|e| (e.infohash.as_str(), e.path.as_str()))
        .collect();
    let mut occupied = i128::from(store::occupied_bytes(fleet_dir, held));
    // Each candidate with the bytes it is counted as in `occupied`, so evicting it frees that much.
    let mut pool: Vec<(HeldFile, i128)> = store::evictable(held, &plan.evict)
        .into_iter()
        .map(|e| {
            let bytes = i128::from(store::held_bytes(fleet_dir, &e));
            (e, bytes)
        })
        .collect();
    // Least priority first: superseded files the plan no longer lists, then the last-ranked models.
    // Later models overwrite earlier ones for a shared key, and an unranked entry sorts by the number
    // of keys, exactly as the Python dict does.
    let mut ranks: HashMap<&str, usize> = HashMap::new();
    for (rank, model) in plan.models.iter().enumerate() {
        ranks.insert(model.infohash.as_str(), rank);
        ranks.insert(model.repo_id.as_str(), rank);
    }
    let unranked = ranks.len();
    let rank = |e: &HeldFile| {
        ranks
            .get(e.infohash.as_str())
            .or_else(|| ranks.get(e.repo_id.as_str()))
            .copied()
            .unwrap_or(unranked)
    };
    // A stable sort, highest rank first, keeps the evict list's order among equals (as Python's does).
    pool.sort_by_key(|(e, _)| std::cmp::Reverse(rank(e)));
    for (model_rank, model) in plan.models.iter().enumerate() {
        let mut fitting = Vec::new();
        for file in &model.files {
            if held_keys.contains(&(model.infohash.as_str(), file.path.as_str())) {
                continue;
            }
            let need = i128::from(file.size_bytes);
            // Evict only when the file fits after the evictions: a file too big for the budget is
            // skipped without taking anything held down with it.
            let mut room = occupied;
            let mut taken = Vec::new();
            for (i, (entry, bytes)) in pool.iter().enumerate() {
                if room + need <= budget {
                    break;
                }
                // A complete file at this model's priority or higher stays seeded (upstream #397):
                // only partials or lower-priority files make room.
                if !entry.partial && rank(entry) <= model_rank {
                    continue;
                }
                taken.push(i);
                room -= bytes;
            }
            if room + need > budget {
                let left = (budget - occupied).max(0);
                decision.skipped.push(Skipped {
                    repo_id: model.repo_id.clone(),
                    path: file.path.clone(),
                    reason: format!("needs {need} bytes and only {left} are left in the budget"),
                });
                continue;
            }
            // In pool order (least priority first); each removal shifts the later indices down by one.
            for (removed, i) in taken.into_iter().enumerate() {
                decision.evictions.push(pool.remove(i - removed).0);
            }
            occupied = room + need;
            fitting.push(file.clone());
        }
        if !fitting.is_empty() {
            decision.jobs.push(FetchJob {
                model: model.clone(),
                files: fitting,
            });
        }
    }
    decision
}
