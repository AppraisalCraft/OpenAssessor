// Adapted from CompLocker crates/complocker-core/src/problem.rs (same owner).
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProblemCode {
    MissingRequired,
    InvalidValue,
    NotFound,
    Unauthorized,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Problem {
    pub code: ProblemCode,
    pub path: String,
    pub message: String,
    pub expected: Option<String>,
    pub received: Option<Value>,
    pub hint: Option<String>,
}

impl Problem {
    pub fn new(code: ProblemCode, path: &str, message: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
            message: message.into(),
            expected: None,
            received: None,
            hint: None,
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.path.is_empty() {
            write!(formatter, "{}: ", self.path)?;
        }
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Problem {}

/// A request that was refused before anything was sent, with everything that is wrong with it.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("invalid request: {}", .problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
pub struct InvalidRequest {
    pub problems: Vec<Problem>,
}

impl From<Vec<Problem>> for InvalidRequest {
    fn from(problems: Vec<Problem>) -> Self {
        InvalidRequest { problems }
    }
}
