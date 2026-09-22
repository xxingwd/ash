use std::path::Path;

use crate::{
    scrollback::sanitize_single_line,
    status_line::compact_path,
    text_width::{cell_width, truncate_end, truncate_start},
};

const MIN_CARD_WIDTH: u16 = 20;
const MODEL_HINT: &str = "  /model to change";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WelcomeStyle {
    Frame,
    Title,
    Detail,
}

#[derive(Debug, Eq, PartialEq)]
pub struct WelcomeLine {
    pub(crate) text: String,
    pub(crate) style: WelcomeStyle,
}

pub fn welcome_card(
    available_width: u16,
    working_dir: &Path,
    model: &str,
    provider: &str,
    protocol: &str,
) -> Vec<WelcomeLine> {
    let title = format!(">_ Ash (v{})", env!("CARGO_PKG_VERSION"));
    let model = sanitize_single_line(model);
    let provider = sanitize_single_line(provider);
    let directory = sanitize_single_line(&compact_path(working_dir));
    let protocol = sanitize_single_line(protocol);
    if available_width < MIN_CARD_WIDTH {
        return vec![WelcomeLine {
            text: truncate_end(&title, usize::from(available_width)),
            style: WelcomeStyle::Title,
        }];
    }

    let preferred_width = [
        cell_width(&title),
        11 + cell_width(&model) + cell_width(MODEL_HINT),
        11 + cell_width(&directory),
        11 + cell_width(&provider),
        11 + cell_width(&protocol),
    ]
    .into_iter()
    .max()
    .unwrap_or_default()
    .saturating_add(4)
    .clamp(54, 80);
    let width = usize::from(available_width).min(preferred_width);
    let content_width = width - 4;
    let value_width = content_width.saturating_sub(11);
    let model = if cell_width(&model) + cell_width(MODEL_HINT) <= value_width {
        format!("{model}{MODEL_HINT}")
    } else {
        truncate_end(&model, value_width)
    };

    vec![
        border(width, '╭', '╮'),
        framed_row(content_width, &title, WelcomeStyle::Title),
        framed_row(content_width, "", WelcomeStyle::Frame),
        framed_row(
            content_width,
            &format!("model:     {model}"),
            WelcomeStyle::Detail,
        ),
        framed_row(
            content_width,
            &format!("provider:  {provider}"),
            WelcomeStyle::Detail,
        ),
        framed_row(
            content_width,
            &format!("protocol:  {protocol}"),
            WelcomeStyle::Detail,
        ),
        framed_row(
            content_width,
            &format!("directory: {}", truncate_start(&directory, value_width)),
            WelcomeStyle::Detail,
        ),
        border(width, '╰', '╯'),
    ]
}

fn border(width: usize, left: char, right: char) -> WelcomeLine {
    WelcomeLine {
        text: format!("{left}{}{right}", "─".repeat(width - 2)),
        style: WelcomeStyle::Frame,
    }
}

fn framed_row(width: usize, content: &str, style: WelcomeStyle) -> WelcomeLine {
    let content = truncate_end(content, width);
    WelcomeLine {
        text: format!("│ {content}{} │", " ".repeat(width - cell_width(&content))),
        style,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_compact_session_details() {
        let lines = welcome_card(
            120,
            Path::new("/workspace/ash"),
            "gpt-6",
            "openai",
            "responses",
        );
        assert_eq!(lines.len(), 8);
        assert!(lines[1].text.starts_with("│ >_ Ash (v"));
        assert!(lines[3].text.contains("model:     gpt-6  /model to change"));
        assert!(lines[4].text.contains("provider:  openai"));
        assert!(lines[6].text.contains("directory: /workspace/ash"));
        assert!(lines[5].text.contains("protocol:  responses"));
        assert!(lines.iter().all(|line| cell_width(&line.text) == 54));
    }

    #[test]
    fn fits_narrow_terminals_and_unicode_values() {
        for width in 0..100 {
            let lines = welcome_card(
                width,
                Path::new("/very/long/工作目录/项目/ash"),
                "模型👩‍💻-with-a-long-name",
                "供应商-with-a-long-name",
                "openai-responses",
            );
            assert!(lines
                .iter()
                .all(|line| cell_width(&line.text) <= usize::from(width)));
            if width >= MIN_CARD_WIDTH {
                assert!(lines[6].text.contains("ash"));
            }
        }
    }

    #[test]
    fn keeps_details_on_one_line() {
        let lines = welcome_card(
            80,
            Path::new("/workspace/\nash"),
            "model\nname",
            "provider\nname",
            "test\tprotocol",
        );
        assert!(lines
            .iter()
            .all(|line| !line.text.chars().any(char::is_control)));
    }
}
