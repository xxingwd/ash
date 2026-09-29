use crate::{input::InputState, model_picker::ModelOption};
use ash_core::SessionSummary;

use crate::{
    fork_picker::ForkOption,
    picker::SearchPicker,
    slash_command::{CommandCompletion, CommandCompletionState},
};

#[derive(Clone, Copy, Debug, Default)]
pub enum MenuView<'a> {
    #[default]
    None,
    Models {
        items: &'a [ModelOption],
        selected: usize,
    },
    Commands {
        items: &'a [CommandCompletion],
        selected: usize,
    },
    Sessions {
        items: &'a [SessionSummary],
        selected: usize,
    },
    ForkPoints {
        items: &'a [ForkOption],
        selected: usize,
    },
}

impl MenuView<'_> {
    pub(crate) fn item_count(self) -> usize {
        match self {
            Self::None => 0,
            Self::Models { items, .. } => items.len().max(1),
            Self::Commands { items, .. } => items.len(),
            Self::Sessions { items, .. } => items.len().max(1),
            Self::ForkPoints { items, .. } => items.len().max(1),
        }
    }
}

#[derive(Debug)]
pub enum ComposerMenuState {
    Models(SearchPicker<ModelOption>),
    Commands(CommandCompletionState),
    Sessions(SearchPicker<SessionSummary>),
    ForkPoints(SearchPicker<ForkOption>),
}

impl Default for ComposerMenuState {
    fn default() -> Self {
        Self::Commands(CommandCompletionState::default())
    }
}

impl ComposerMenuState {
    pub(crate) fn sync_commands(&mut self, input: &str, cursor: usize) {
        if let Self::Commands(completion) = self {
            completion.sync(input, cursor);
        }
    }

    pub(crate) fn view(&self) -> MenuView<'_> {
        match self {
            Self::Models(models) => MenuView::Models {
                items: models.picker.items(),
                selected: models.picker.selected_index(),
            },
            Self::Commands(completion) if completion.is_visible() => MenuView::Commands {
                items: completion.items(),
                selected: completion.selected_index(),
            },
            Self::Sessions(search) => MenuView::Sessions {
                items: search.picker.items(),
                selected: search.picker.selected_index(),
            },
            Self::ForkPoints(search) => MenuView::ForkPoints {
                items: search.picker.items(),
                selected: search.picker.selected_index(),
            },
            Self::Commands(_) => MenuView::None,
        }
    }

    pub(crate) const fn visible_completion_mut(&mut self) -> Option<&mut CommandCompletionState> {
        match self {
            Self::Commands(completion) if completion.is_visible() => Some(completion),
            Self::Models(_) | Self::Commands(_) | Self::Sessions(_) | Self::ForkPoints(_) => None,
        }
    }

    pub(crate) const fn session_picker_is_visible(&self) -> bool {
        matches!(self, Self::Sessions(_))
    }

    pub(crate) const fn fork_picker_is_visible(&self) -> bool {
        matches!(self, Self::ForkPoints(_))
    }

    pub(crate) const fn picker_is_visible(&self) -> bool {
        matches!(self, Self::Models(_))
            || self.session_picker_is_visible()
            || self.fork_picker_is_visible()
    }

    pub(crate) fn open_sessions(&mut self, sessions: Vec<SessionSummary>) {
        *self = Self::Sessions(SearchPicker::new(sessions));
    }

    pub(crate) fn open_fork_points(&mut self, points: Vec<ForkOption>) {
        *self = Self::ForkPoints(SearchPicker::new(points));
    }

    pub(crate) fn search_input(&self) -> Option<&InputState> {
        match self {
            Self::Models(search) => Some(&search.input),
            Self::Sessions(search) => Some(&search.input),
            Self::ForkPoints(search) => Some(&search.input),
            Self::Commands(_) => None,
        }
    }

    pub(crate) fn search_input_mut(&mut self) -> Option<&mut InputState> {
        match self {
            Self::Models(search) => Some(&mut search.input),
            Self::Sessions(search) => Some(&mut search.input),
            Self::ForkPoints(search) => Some(&mut search.input),
            Self::Commands(_) => None,
        }
    }

    pub(crate) fn filter(&mut self) {
        match self {
            Self::Models(search) => search.filter(|item| format!("{} {}", item.name, item.id)),
            Self::Sessions(search) => {
                search.filter(|item| format!("{} {}", item.title, item.created_at))
            }
            Self::ForkPoints(search) => search.filter(|item| item.prompt.clone()),
            Self::Commands(_) => {}
        }
    }

    pub(crate) fn close_picker(&mut self) {
        if matches!(
            self,
            Self::Models(_) | Self::Sessions(_) | Self::ForkPoints(_)
        ) {
            *self = Self::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use ash_core::{SessionId, SessionSummary, TurnId};

    use super::*;

    #[test]
    fn opening_sessions_replaces_command_completion() {
        let mut menu = ComposerMenuState::default();
        menu.sync_commands("/", 1);
        assert!(matches!(menu.view(), MenuView::Commands { .. }));

        menu.open_sessions(vec![SessionSummary {
            session_id: SessionId::new(),
            title: "saved chat".to_string(),
            created_at: "2026-07-28 12:00".to_string(),
        }]);

        assert!(matches!(menu.view(), MenuView::Sessions { .. }));
        assert!(menu.visible_completion_mut().is_none());
    }

    #[test]
    fn opening_fork_points_replaces_command_completion() {
        let mut menu = ComposerMenuState::default();
        menu.sync_commands("/", 1);

        menu.open_fork_points(vec![ForkOption {
            turn_id: TurnId::new(),
            prompt: "saved prompt".to_string(),
        }]);

        assert!(matches!(menu.view(), MenuView::ForkPoints { .. }));
        assert!(menu.picker_is_visible());
    }
}
