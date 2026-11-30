//! Move ACP session bindings to their selected branches and add fork points.

pub(super) const TARGET_VERSION: i64 = 37;
pub(super) const ACP_BRANCHES: &str = include_str!("v37/acp_branches.sql");
pub(super) const ACP_FORK_POINTS: &str = include_str!("v37/acp_fork_points.sql");
