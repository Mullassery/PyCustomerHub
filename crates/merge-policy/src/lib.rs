//! Merge policy engine: resolves conflicting field values from different
//! sources into one profile value (Section 10): source priority, latest or
//! earliest observation, most trusted source, and per-field rules.

mod apply;
mod model;
mod repo;

pub use apply::{
    apply_policy, is_empty_value, strategy_for_field, validate_policy, MergePolicyError,
    RECTIFICATION_SOURCE,
};
pub use model::{source_group, FieldCandidate, MergePolicy, Strategy};
pub use repo::{MergePolicyRepo, MergePolicyRepoError, PgMergePolicyRepo};
