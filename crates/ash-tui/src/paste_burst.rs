use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tokio::time::Instant;

const MIN_CHARS: u8 = 8;
const CHAR_INTERVAL: Duration = Duration::from_millis(8);
const ENTER_WINDOW: Duration = Duration::from_millis(120);

/// Detect unbracketed paste without buffering text or scheduling timers.
#[derive(Default)]
pub(crate) struct PasteBurst {
    last_char: Option<Instant>,
    consecutive_chars: u8,
    newline_until: Option<Instant>,
}

impl PasteBurst {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn inserts_newline(&mut self, key: KeyEvent, now: Instant) -> bool {
        if key.kind != KeyEventKind::Press {
            self.reset();
            return false;
        }
        let active = self.newline_until.is_some_and(|until| now <= until);
        match (key.code, key.modifiers) {
            (KeyCode::Char(_), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                self.consecutive_chars = if self
                    .last_char
                    .is_some_and(|last| now.duration_since(last) <= CHAR_INTERVAL)
                {
                    self.consecutive_chars.saturating_add(1)
                } else {
                    1
                };
                self.last_char = Some(now);
                if self.consecutive_chars >= MIN_CHARS || active {
                    self.newline_until = Some(now + ENTER_WINDOW);
                }
                false
            }
            (KeyCode::Enter | KeyCode::Tab, KeyModifiers::NONE)
            | (KeyCode::Char('j'), KeyModifiers::CONTROL)
                if active =>
            {
                self.newline_until = Some(now + ENTER_WINDOW);
                key.code == KeyCode::Enter
            }
            _ => {
                self.reset();
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn feed(burst: &mut PasteBurst, now: Instant, text: &str) {
        for (index, character) in text.chars().enumerate() {
            assert!(!burst.inserts_newline(
                key(KeyCode::Char(character)),
                now + Duration::from_millis(index as u64),
            ));
        }
    }

    #[test]
    fn rapid_text_turns_enter_into_newline_until_window_expires() {
        let mut burst = PasteBurst::default();
        let now = Instant::now();
        feed(&mut burst, now, "中文abcdef");
        assert!(burst.inserts_newline(key(KeyCode::Enter), now + Duration::from_millis(20)));
        assert!(!burst.inserts_newline(key(KeyCode::Enter), now + Duration::from_millis(141)));
    }

    #[test]
    fn normal_typing_short_input_and_bare_enter_can_submit() {
        let mut burst = PasteBurst::default();
        let now = Instant::now();
        assert!(!burst.inserts_newline(key(KeyCode::Enter), now));
        feed(&mut burst, now, "short");
        assert!(!burst.inserts_newline(key(KeyCode::Enter), now + Duration::from_millis(6)));
        for index in 0..12 {
            assert!(!burst.inserts_newline(
                key(KeyCode::Char('a')),
                now + Duration::from_millis(index * 50),
            ));
        }
        assert!(!burst.inserts_newline(key(KeyCode::Enter), now + Duration::from_millis(600)));
    }

    #[test]
    fn short_following_lines_tabs_and_blank_lines_extend_paste_window() {
        let mut burst = PasteBurst::default();
        let now = Instant::now();
        feed(&mut burst, now, "abcdefgh");
        assert!(burst.inserts_newline(key(KeyCode::Enter), now + Duration::from_millis(100)));
        feed(&mut burst, now + Duration::from_millis(200), "中");
        assert!(!burst.inserts_newline(key(KeyCode::Tab), now + Duration::from_millis(300)));
        assert!(!burst.inserts_newline(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            now + Duration::from_millis(400),
        ));
        for time in [500, 600] {
            assert!(burst.inserts_newline(key(KeyCode::Enter), now + Duration::from_millis(time)));
        }
    }

    #[test]
    fn shortcuts_cursor_movement_and_key_repeat_clear_detection() {
        let now = Instant::now();
        for event in [
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            key(KeyCode::Left),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
            KeyEvent::new_with_kind(KeyCode::Char('a'), KeyModifiers::NONE, KeyEventKind::Repeat),
        ] {
            let mut burst = PasteBurst::default();
            feed(&mut burst, now, "abcdefgh");
            assert!(!burst.inserts_newline(event, now + Duration::from_millis(8)));
            assert!(!burst.inserts_newline(key(KeyCode::Enter), now + Duration::from_millis(9)));
        }
    }
}
