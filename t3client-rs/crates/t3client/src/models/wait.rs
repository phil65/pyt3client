//! Result of [`T3Client::wait_for_thread`](crate::T3Client::wait_for_thread).

use std::ops::Deref;

use serde::{Deserialize, Serialize};

use super::tools::ThreadWaitOutput;

/// [`ThreadWaitOutput`] plus whether the wait stopped because the thread needs human input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadWaitResult {
    #[serde(flatten)]
    pub wait: ThreadWaitOutput,
    /// True when `t3_thread_read` reported pending requests blocking the thread.
    #[serde(default)]
    pub needs_input: bool,
}

impl ThreadWaitResult {
    pub(crate) fn settled(wait: ThreadWaitOutput) -> Self {
        Self {
            wait,
            needs_input: false,
        }
    }
}

impl Deref for ThreadWaitResult {
    type Target = ThreadWaitOutput;

    fn deref(&self) -> &Self::Target {
        &self.wait
    }
}
