//! Analysis modules — pure heuristics that turn indexed data into signals
//! consumed by the daemon's endpoints and scheduled jobs. Kept separate
//! from `indexer` (which owns *what* to index) and `tasks` (which owns
//! *when* to run things) so the heuristics stay unit-testable.

pub mod codemap;
pub mod fusion;
pub mod metric_day_explainer;
pub mod metric_narrative;
pub mod narration_cache;
pub mod rule_consolidation;
pub mod schema_model;
pub mod session_metric_note;
pub mod workspace_icon;
