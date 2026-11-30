//! Pure progression decisions. Runtime owns permission changes; Store owns facts.
//! Neither an input mode nor a notification alone is scheduling authority.
use ash_core::{InputMode, TurnResult};

#[derive(Clone, Copy)]
pub(crate) enum InputCause {
    User(InputMode),
    Agent(InputMode),
    CompletionReport(InputMode),
    Channel,
    Scheduled(InputMode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Intent {
    QueueOnly,
    StartQueued,
    WakeEnabledBot,
}

pub(crate) fn input_intent(cause: InputCause) -> Intent {
    match cause {
        InputCause::User(InputMode::Followup | InputMode::Steer)
        | InputCause::Agent(InputMode::Followup) => Intent::StartQueued,
        InputCause::CompletionReport(InputMode::Followup)
        | InputCause::Scheduled(InputMode::Followup)
        | InputCause::Channel => Intent::WakeEnabledBot,
        InputCause::User(InputMode::Inject)
        | InputCause::Agent(InputMode::Steer | InputMode::Inject)
        | InputCause::CompletionReport(InputMode::Steer | InputMode::Inject)
        | InputCause::Scheduled(InputMode::Steer | InputMode::Inject) => Intent::QueueOnly,
    }
}

/// A current Runtime snapshot, never persisted or supplied by model input.
#[derive(Clone, Copy)]
pub(crate) struct Eligibility {
    pub bot_enabled: Option<bool>,
    pub paused: bool,
    pub stopping: bool,
}

impl Eligibility {
    /// Dispatch still needs an existing Scheduler permission and atomic Store claim.
    pub fn dispatchable(self) -> bool {
        self.bot_enabled != Some(false) && !self.stopping
    }

    /// Automatic traffic cannot grant permission to an ordinary Session or lift pause.
    pub fn automatically_wakeable(self) -> bool {
        self.bot_enabled == Some(true) && !self.paused && self.dispatchable()
    }
}

pub(crate) fn completion_mode(parent_is_bot: bool) -> InputMode {
    if parent_is_bot {
        InputMode::Followup
    } else {
        InputMode::Inject
    }
}

pub(crate) fn pause_after_completion(result: &TurnResult, is_bot: bool) -> bool {
    !is_bot && matches!(result, TurnResult::Failed(_) | TurnResult::Interrupted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::StopReason;

    #[test]
    fn input_modes_and_automatic_causes_do_not_share_authority() {
        for mode in [InputMode::Followup, InputMode::Steer, InputMode::Inject] {
            assert_eq!(
                input_intent(InputCause::User(mode)),
                if mode == InputMode::Inject {
                    Intent::QueueOnly
                } else {
                    Intent::StartQueued
                }
            );
            assert_eq!(
                input_intent(InputCause::Agent(mode)),
                if mode == InputMode::Followup {
                    Intent::StartQueued
                } else {
                    Intent::QueueOnly
                }
            );
            assert_eq!(
                input_intent(InputCause::CompletionReport(mode)),
                if mode == InputMode::Followup {
                    Intent::WakeEnabledBot
                } else {
                    Intent::QueueOnly
                }
            );
        }
        assert_eq!(input_intent(InputCause::Channel), Intent::WakeEnabledBot);
    }

    #[test]
    fn automatic_wake_requires_durable_enablement_and_no_runtime_barrier() {
        for bot_enabled in [None, Some(false), Some(true)] {
            for paused in [false, true] {
                for stopping in [false, true] {
                    let state = Eligibility {
                        bot_enabled,
                        paused,
                        stopping,
                    };
                    assert_eq!(
                        state.automatically_wakeable(),
                        bot_enabled == Some(true) && !paused && !stopping
                    );
                    assert_eq!(
                        state.dispatchable(),
                        bot_enabled != Some(false) && !stopping
                    );
                }
            }
        }
    }

    #[test]
    fn completion_reports_keep_mode_separate_from_wake_permission() {
        assert_eq!(completion_mode(false), InputMode::Inject);
        assert_eq!(completion_mode(true), InputMode::Followup);
        assert_eq!(
            input_intent(InputCause::CompletionReport(completion_mode(false))),
            Intent::QueueOnly
        );
        assert_eq!(
            input_intent(InputCause::CompletionReport(completion_mode(true))),
            Intent::WakeEnabledBot
        );
    }

    #[test]
    fn a_failed_turn_pauses_ordinary_sessions_but_not_bots() {
        let outcomes = [
            (TurnResult::Stopped(StopReason::EndTurn), false, false),
            (TurnResult::Stopped(StopReason::MaxTokens), false, false),
            (
                TurnResult::Stopped(StopReason::Other("provider".into())),
                false,
                false,
            ),
            (TurnResult::Yielded, false, false),
            (TurnResult::Cancelled, false, false),
            (TurnResult::Interrupted, true, false),
            (TurnResult::Truncated, false, false),
            (TurnResult::Failed("failure".into()), true, false),
        ];
        for (outcome, ordinary_pauses, bot_pauses) in outcomes {
            assert_eq!(
                pause_after_completion(&outcome, false),
                ordinary_pauses,
                "ordinary {outcome:?}"
            );
            assert_eq!(
                pause_after_completion(&outcome, true),
                bot_pauses,
                "Bot {outcome:?}"
            );
        }
    }
}
