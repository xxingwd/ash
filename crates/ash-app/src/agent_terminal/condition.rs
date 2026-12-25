use super::{CancellationToken, Deserialize, ToolError};
use regex::bytes::{Regex, RegexBuilder};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum WaitFor {
    Text(String),
    Pattern { regex: String },
}

pub(super) struct Condition {
    regex: Regex,
    window: Vec<u8>,
    pub matched: CancellationToken,
}

impl WaitFor {
    pub fn compile(self) -> Result<Condition, ToolError> {
        let pattern = match self {
            Self::Text(text) => regex::escape(&text),
            Self::Pattern { regex } => regex,
        };
        if pattern.is_empty() || pattern.len() > 4096 {
            return Err(ToolError::Execution(
                "wait_for must contain 1–4096 pattern bytes".into(),
            ));
        }
        let regex = RegexBuilder::new(&pattern)
            .size_limit(1024 * 1024)
            .build()
            .map_err(|error| ToolError::Execution(format!("invalid wait_for: {error}")))?;
        Ok(Condition {
            regex,
            window: Vec::new(),
            matched: CancellationToken::new(),
        })
    }
}

impl Condition {
    // Keep bounded overlap across reads. Never match across an omitted section.
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.matched.is_cancelled() {
            return;
        }
        self.window.extend_from_slice(bytes);
        if self.regex.is_match(&self.window) {
            self.matched.cancel();
        }
        let discard = self.window.len().saturating_sub(16 * 1024);
        self.window.drain(..discard);
    }

    pub fn gap(&mut self) {
        self.window.clear();
    }
}
