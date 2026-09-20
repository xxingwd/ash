//! Best-effort terminal notifications, with no external process or service.
use std::io::{self, IsTerminal, Write};

use crate::{scrollback::sanitize_single_line, text_width::truncate_end};

pub(crate) fn completed(name: Option<&str>) {
    if !io::stdout().is_terminal() {
        return;
    }
    let sequence = completion_sequence(name);
    // Notification failure must not interrupt the conversation.
    let mut stdout = io::stdout().lock();
    let _ = stdout
        .write_all(sequence.as_bytes())
        .and_then(|()| stdout.flush());
}

fn completion_sequence(name: Option<&str>) -> String {
    let name = name.map(sanitize_single_line).unwrap_or_default();
    let name = name.trim();
    let name = if name.is_empty() { "Ash" } else { name };
    let message = format!("{} · 已完成", truncate_end(name, 80));
    format!("\x1b]9;{message}\x07")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_safe_bounded_osc9_notifications() {
        assert_eq!(completion_sequence(None), "\x1b]9;Ash · 已完成\x07");
        assert_eq!(
            completion_sequence(Some("修复标题")),
            "\x1b]9;修复标题 · 已完成\x07"
        );
        assert_eq!(
            completion_sequence(Some("\x1b[31m修复\x07\n标题")),
            "\x1b]9;修复 标题 · 已完成\x07"
        );
        let sequence = completion_sequence(Some(&"中".repeat(1000)));
        assert!(sequence.len() < 256);
    }
}
