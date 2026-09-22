use ratatui::buffer::CellWidth;
use unicode_segmentation::UnicodeSegmentation;

pub fn cell_width(value: &str) -> usize {
    value
        .graphemes(true)
        .filter(|cluster| !cluster.chars().any(char::is_control))
        .map(|cluster| usize::from(cluster.cell_width()))
        .sum()
}

pub fn truncate_end(value: &str, width: usize) -> String {
    if cell_width(value) <= width {
        return value.to_string();
    }
    if width == 0 {
        return String::new();
    }

    let mut output = String::new();
    let mut used = 0;
    let available = width.saturating_sub(1);
    for character in value.graphemes(true) {
        let character_width = cell_width(character);
        if used + character_width > available {
            break;
        }
        output.push_str(character);
        used += character_width;
    }
    output.push('…');
    output
}

pub fn truncate_start(value: &str, width: usize) -> String {
    if cell_width(value) <= width {
        return value.to_string();
    }
    if width == 0 {
        return String::new();
    }

    let mut start = value.len();
    let mut used = 0;
    let available = width.saturating_sub(1);
    for (index, character) in value.grapheme_indices(true).rev() {
        let character_width = cell_width(character);
        if used + character_width > available {
            break;
        }
        start = index;
        used += character_width;
    }
    format!("…{}", &value[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_preserves_graphemes_and_stays_within_cell_budget() {
        for cluster in ["❤️", "👩‍💻", "e\u{301}", "ｶﾞ"] {
            for width in 0..12 {
                assert!(cell_width(&truncate_end(&format!("{cluster}abcdef"), width)) <= width);
                assert!(cell_width(&truncate_start(&format!("abcdef{cluster}"), width)) <= width);
            }
            assert_eq!(
                truncate_end(&format!("{cluster}abcdef"), cell_width(cluster) + 1),
                format!("{cluster}…")
            );
            assert_eq!(
                truncate_start(&format!("abcdef{cluster}"), cell_width(cluster) + 1),
                format!("…{cluster}")
            );
        }
        assert_eq!(cell_width(&"x".repeat(70_000)), 70_000);
    }

    #[test]
    fn truncates_both_ends_on_unicode_width_boundaries() {
        assert_eq!(truncate_end("中文说明", 5), "中文…");
        assert_eq!(truncate_start("~/workspace/ash", 8), "…ace/ash");
    }
}
