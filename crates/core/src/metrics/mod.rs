use serde::{Deserialize, Serialize};

use crate::review::ReviewVerdict;

/// Minimal outcome-only telemetry record written on delivery finish.
/// Intentionally agnostic of any LLM provider's private transcript format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub delivered_at: String,
    pub work_item: String,
    pub lane: String,
    pub impl_model: Option<String>,
    pub reviewer_model: Option<String>,
    pub review_verdict: Option<ReviewVerdict>,
    pub review_rounds: u32,
    pub elapsed_minutes: Option<u32>,
    pub prod_lines_added: u32,
    pub prod_lines_deleted: u32,
    pub test_lines_added: u32,
    pub test_lines_deleted: u32,
    pub commit: String,
}
