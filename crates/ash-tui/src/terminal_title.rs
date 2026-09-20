use std::{
    io::{self, IsTerminal},
    time::Instant,
};

use crossterm::{execute, terminal::SetTitle};

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub(crate) struct TerminalTitle {
    origin: Instant,
    last: Option<String>,
}

impl Default for TerminalTitle {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            last: None,
        }
    }
}

impl TerminalTitle {
    pub(crate) fn update(
        &mut self,
        name: Option<&str>,
        project: &str,
        active: bool,
    ) -> io::Result<()> {
        if !io::stdout().is_terminal() {
            return Ok(());
        }
        let title = format_title(name, project, active, self.origin.elapsed().as_millis());
        if self.last.as_ref() != Some(&title) {
            write_title(&title)?;
            self.last = Some(title);
        }
        Ok(())
    }
}

impl Drop for TerminalTitle {
    fn drop(&mut self) {
        if self.last.is_some() {
            let _ = write_title("");
        }
    }
}

fn write_title(title: &str) -> io::Result<()> {
    execute!(io::stdout().lock(), SetTitle(title))
}

fn format_title(name: Option<&str>, project: &str, active: bool, elapsed_ms: u128) -> String {
    let name = name
        .map(|name| sanitize(name, 48))
        .filter(|name| !name.is_empty());
    let project = sanitize(project, 32);
    let label = name.map_or_else(
        || format!("ash | {project}"),
        |name| format!("{name} | {project}"),
    );
    if active {
        let frame = FRAMES[((elapsed_ms / 100) % FRAMES.len() as u128) as usize];
        format!("{frame} {label}")
    } else {
        label
    }
}

fn sanitize(value: &str, limit: usize) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|ch| {
            !ch.is_control()
                && !matches!(ch,
            '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{180e}' |
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' |
            '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' |
            '\u{feff}' | '\u{fff9}'..='\u{fffb}' |
            '\u{1bca0}'..='\u{1bca3}' | '\u{e0100}'..='\u{e01ef}')
        })
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_animates_before_name_and_disappears_when_idle() {
        assert_eq!(
            format_title(Some("修复标题"), "ash", true, 0),
            "⠋ 修复标题 | ash"
        );
        assert_eq!(
            format_title(Some("修复标题"), "ash", true, 100),
            "⠙ 修复标题 | ash"
        );
        assert_eq!(
            format_title(Some("修复标题"), "ash", false, 100),
            "修复标题 | ash"
        );
        assert_eq!(format_title(None, "ash", false, 0), "ash | ash");
    }

    #[test]
    fn untrusted_names_cannot_emit_terminal_controls() {
        assert_eq!(sanitize("  修复\n标题\x1b\x07\u{202e} ", 48), "修复 标题");
        assert_eq!(sanitize(&"中".repeat(100), 48).chars().count(), 48);
    }
}
