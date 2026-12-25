use super::{condition::Condition, CancellationToken, Status, ToolError};
use alacritty_terminal::vte::{Params, Perform};
use ash_core::ToolOutput;
use serde::Serialize;
use std::{collections::VecDeque, io, path::Path, time::Duration};
use tokio::fs::{self, File};

const HALF: usize = 512 * 1024;

pub(super) async fn create(path: &Path) -> io::Result<File> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory.parent().ok_or(io::ErrorKind::InvalidInput)?).await?;
    fs::DirBuilder::new().mode(0o700).create(directory).await?;
    File::create_new(path).await
}

// Web reads a rolling suffix. Only tool calls advance the incremental buffer.
#[derive(Default)]
pub(super) struct Output {
    pending: Pending,
    recent: VecDeque<u8>,
    condition: Option<Condition>,
}

impl Output {
    pub(super) fn append(&mut self, bytes: &[u8]) {
        if let Some(condition) = &mut self.condition {
            condition.feed(bytes);
        }
        self.pending.append(bytes);
        retain_tail(&mut self.recent, bytes, 4096);
    }

    pub(super) fn preview(&mut self) -> String {
        String::from_utf8_lossy(self.recent.make_contiguous()).into_owned()
    }

    pub(super) fn watch(&mut self, condition: Option<Condition>) -> Option<CancellationToken> {
        self.condition = condition;
        let condition = self.condition.as_mut()?;
        let pending = &mut self.pending;
        condition.feed(&pending.head);
        if pending.total > pending.head.len() + pending.tail.len() {
            condition.gap();
        }
        condition.feed(pending.tail.make_contiguous());
        Some(condition.matched.clone())
    }

    pub(super) fn take(&mut self) -> Pending {
        self.pending.matched = self.condition.take().map(|c| c.matched.is_cancelled());
        let chunk = std::mem::take(&mut self.pending);
        self.pending.start = chunk.start + chunk.total;
        chunk
    }
}

fn retain_tail(tail: &mut VecDeque<u8>, bytes: &[u8], capacity: usize) {
    let bytes = &bytes[bytes.len().saturating_sub(capacity)..];
    tail.drain(..(tail.len() + bytes.len()).saturating_sub(capacity));
    tail.extend(bytes);
}

#[derive(Default)]
pub(super) struct Pending {
    start: usize,
    matched: Option<bool>,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
}

#[derive(Serialize, schemars::JsonSchema)]
pub(super) struct Observation<'a> {
    #[serde(flatten)]
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Present when wait_for was supplied.
    #[schemars(with = "bool")]
    matched: Option<bool>,
    /// Incremental preview. Use output_path to retrieve omitted bytes.
    output: String,
    output_path: &'a Path,
    /// Inclusive log offset for this observation.
    start_byte: usize,
    /// Exclusive log offset, including truncated bytes.
    end_byte: usize,
    original_token_count: usize,
    truncated: bool,
    wall_time_seconds: f64,
}

impl Pending {
    fn append(&mut self, bytes: &[u8]) {
        self.total += bytes.len();
        let (head, rest) = bytes.split_at((HALF - self.head.len()).min(bytes.len()));
        self.head.extend_from_slice(head);
        retain_tail(&mut self.tail, rest, HALF);
    }

    pub(super) fn render(
        self,
        status: Status,
        output_path: &Path,
        elapsed: Duration,
        tokens: usize,
    ) -> Result<ToolOutput, ToolError> {
        let mut bytes = self.head;
        bytes.extend(self.tail);
        let mut budget = tokens.saturating_mul(4).min(bytes.len());
        loop {
            let truncated = self.total > budget;
            let output = if !truncated {
                String::from_utf8_lossy(&bytes).into_owned()
            } else if budget == 0 {
                String::new()
            } else {
                let head = &bytes[..budget.div_ceil(2)];
                let tail = &bytes[bytes.len() - budget / 2..];
                let head = match std::str::from_utf8(head) {
                    Err(e) if e.error_len().is_none() => &head[..e.valid_up_to()],
                    _ => head,
                };
                let mut tail = tail;
                while matches!(tail.first(), Some(0x80..=0xbf)) {
                    tail = &tail[1..];
                }
                format!(
                    "{}\n…[truncated]…\n{}",
                    String::from_utf8_lossy(head),
                    String::from_utf8_lossy(tail)
                )
            };
            let json = ToolOutput::json(&Observation {
                status,
                matched: self.matched,
                output,
                output_path,
                truncated,
                start_byte: self.start,
                end_byte: self.start + self.total,
                original_token_count: self.total.div_ceil(4),
                wall_time_seconds: elapsed.as_secs_f64(),
            })?;
            // The agent applies a final byte cap after JSON escaping. Never split JSON.
            if json.text.len() <= ash_agent::engine::MAX_AGENT_OUTPUT_BYTES {
                return Ok(json);
            }
            if budget == 0 {
                return Err(ToolError::Execution(
                    "command metadata exceeds output limit".into(),
                ));
            }
            budget /= 2;
        }
    }
}

// Streaming VT parser only. No screen, cursor model, scrollback or terminal replies.
#[derive(Default)]
pub(super) struct Transcript {
    alternate: bool,
    pub text: String,
}

impl Perform for Transcript {
    fn print(&mut self, c: char) {
        if !self.alternate {
            self.text.push(c);
        }
    }
    fn execute(&mut self, byte: u8) {
        if !self.alternate && matches!(byte, b'\r' | b'\n' | b'\t') {
            self.text.push(char::from(byte));
        }
    }
    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _: bool, action: char) {
        if intermediates == b"?"
            && matches!(action, 'h' | 'l')
            && params
                .iter()
                .any(|mode| matches!(mode, [47] | [1047] | [1049]))
        {
            self.alternate = action == 'h';
        }
    }
}
