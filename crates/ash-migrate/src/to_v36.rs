//! Wrap native session configs and introduce ACP session state.

pub(super) const TARGET_VERSION: i64 = 36;
pub(super) const ACP_SESSIONS: &str = include_str!("v36/acp_sessions.sql");
