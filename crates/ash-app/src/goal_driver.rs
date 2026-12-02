//! Process-local, explicitly authorized Goal continuation. Runtime remains the only dispatcher.
use crate::{
    harness::{ExecutionEnvironment, ExecutionRole},
    runtime::Runtime,
    storage::Result,
    App, Change, GoalRecord, GoalState,
};
use ash_core::{
    AppError, AshError, BranchId, SessionId, StopReason, Turn, TurnId, TurnResult, TurnState,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalPolicy {
    pub max_rounds: u16,
    pub max_stalled_rounds: u16,
    pub max_seconds: u32,
}
impl GoalPolicy {
    fn validate(self) -> Result<()> {
        if !(1..=16).contains(&self.max_rounds)
            || !(1..=self.max_rounds).contains(&self.max_stalled_rounds)
            || !(1..=3600).contains(&self.max_seconds)
        {
            return Err(AshError::Config(
                "Goal policy requires 1–16 rounds, 1–max_rounds stalled rounds, and 1–3600 seconds"
                    .into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalDisarmReason {
    Explicit,
    Input,
    Stop,
    Branch,
    GoalChanged,
    Inactive,
    RoundLimit,
    NoProgress,
    Deadline,
    ExecutionEnded,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GoalContinuationStatus {
    Armed,
    Disarmed { reason: GoalDisarmReason },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalContinuation {
    pub session_id: SessionId,
    pub goal_revision: u64,
    pub policy: GoalPolicy,
    pub rounds_started: u16,
    pub stalled_rounds: u16,
    pub in_flight: Option<TurnId>,
    pub status: GoalContinuationStatus,
}
struct Round {
    turn_id: TurnId,
    progress: String,
}

struct Grant {
    goal_revision: u64,
    policy: GoalPolicy,
    rounds_started: u16,
    stalled_rounds: u16,
    status: GoalContinuationStatus,
    branch: BranchId,
    deadline: Instant,
    round: Option<Round>,
}

impl Grant {
    fn new(goal_revision: u64, policy: GoalPolicy, branch: BranchId) -> Self {
        Self {
            goal_revision,
            policy,
            rounds_started: 0,
            stalled_rounds: 0,
            status: GoalContinuationStatus::Armed,
            branch,
            deadline: Instant::now() + Duration::from_secs(u64::from(policy.max_seconds)),
            round: None,
        }
    }

    fn view(&self, session_id: SessionId) -> GoalContinuation {
        GoalContinuation {
            session_id,
            goal_revision: self.goal_revision,
            policy: self.policy,
            rounds_started: self.rounds_started,
            stalled_rounds: self.stalled_rounds,
            in_flight: self.round.as_ref().map(|round| round.turn_id),
            status: self.status,
        }
    }

    fn armed(&self) -> bool {
        self.status == GoalContinuationStatus::Armed
    }

    fn disarm(&mut self, reason: GoalDisarmReason) {
        if self.armed() {
            self.status = GoalContinuationStatus::Disarmed { reason };
        }
    }

    fn owns_round(&self, turn_id: TurnId) -> bool {
        self.round
            .as_ref()
            .is_some_and(|round| round.turn_id == turn_id)
    }

    fn start_round(&mut self, turn_id: TurnId, progress: String) {
        self.rounds_started += 1;
        self.round = Some(Round { turn_id, progress });
    }

    fn take_round(&mut self, turn_id: TurnId) -> Option<Round> {
        if self.owns_round(turn_id) {
            self.round.take()
        } else {
            None
        }
    }
}
#[derive(Default)]
pub(crate) struct GoalDrivers {
    grants: BTreeMap<SessionId, Grant>,
    pending: bool,
}
impl GoalDrivers {
    pub(crate) fn wake(&mut self) {
        self.pending |= self.grants.values().any(Grant::armed);
    }
    pub(crate) fn take_pending(&mut self) -> bool {
        std::mem::take(&mut self.pending)
    }
    pub(crate) fn armed(&self, root: SessionId) -> bool {
        self.grants.get(&root).is_some_and(Grant::armed)
    }
    pub(crate) fn armed_roots(&self) -> Vec<SessionId> {
        self.grants
            .iter()
            .filter_map(|(root, grant)| grant.armed().then_some(*root))
            .collect()
    }
    pub(crate) fn arm(
        &mut self,
        root: SessionId,
        revision: u64,
        policy: GoalPolicy,
        branch: BranchId,
    ) -> Result<GoalContinuation> {
        self.expire();
        if let Some(previous) = self.grants.get(&root) {
            if previous.round.is_some() {
                return Err(AppError::Busy.into());
            }
            if previous.armed() {
                return Err(AppError::Conflict.into());
            }
        }
        let grant = Grant::new(revision, policy, branch);
        let view = grant.view(root);
        self.grants.insert(root, grant);
        self.wake();
        Ok(view)
    }
    pub(crate) fn candidate(&self, root: SessionId) -> Option<(u64, BranchId, Instant)> {
        let grant = self.grants.get(&root)?;
        (grant.armed() && grant.round.is_none()).then_some((
            grant.goal_revision,
            grant.branch,
            grant.deadline,
        ))
    }
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.grants
            .values()
            .filter(|grant| grant.armed())
            .map(|grant| grant.deadline)
            .min()
    }
    pub(crate) fn expire(&mut self) -> bool {
        let mut changed = false;
        for grant in self.grants.values_mut() {
            if grant.armed() && Instant::now() >= grant.deadline {
                grant.disarm(GoalDisarmReason::Deadline);
                changed = true;
            }
        }
        changed
    }
    pub(crate) fn disarm(&mut self, root: SessionId, reason: GoalDisarmReason) {
        if let Some(grant) = self.grants.get_mut(&root) {
            grant.disarm(reason);
        }
    }
    /// Only progress from this exact admitted round may advance the grant's revision.
    pub(crate) fn goal_updated(
        &mut self,
        record: &GoalRecord,
        source: Option<TurnId>,
        progress: bool,
    ) {
        if let Some(grant) = self.grants.get_mut(&record.session_id) {
            if !grant.armed() {
                return;
            }
            if progress
                && source.is_some_and(|turn_id| grant.owns_round(turn_id))
                && matches!(
                    record.goal.as_ref().map(|goal| &goal.state),
                    Some(GoalState::Active)
                )
            {
                grant.goal_revision = record.revision;
            } else {
                grant.disarm(GoalDisarmReason::GoalChanged);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.grants.clear();
        self.pending = false;
    }
    pub(crate) fn forget(&mut self, root: SessionId) {
        self.grants.remove(&root);
    }
    pub(crate) fn view(&self, root: SessionId) -> Option<GoalContinuation> {
        self.grants.get(&root).map(|grant| grant.view(root))
    }
}

impl App {
    /// Explicitly authorize bounded automatic rounds. Active state alone never authorizes work.
    pub async fn arm_goal(
        &self,
        root: SessionId,
        expected_revision: u64,
        policy: GoalPolicy,
    ) -> Result<GoalContinuation> {
        self.ensure_open()?;
        policy.validate()?;
        self.store.arm_goal(root, expected_revision, policy).await
    }
    /// Revoke future rounds without cancelling an already admitted execution.
    pub async fn disarm_goal(&self, root: SessionId) -> Result<Option<GoalContinuation>> {
        self.ensure_open()?;
        self.store.disarm_goal(root).await
    }
    pub async fn goal_continuation(&self, root: SessionId) -> Result<Option<GoalContinuation>> {
        self.ensure_open()?;
        self.store.read_goal_continuation(root).await
    }
}

impl Runtime {
    pub(crate) async fn goal_round_finished(&mut self, turn: &Turn) -> Result<()> {
        let root = turn.session_id;
        let round = {
            let mut goals = self.store.goal_drivers.lock();
            let Some(grant) = goals.grants.get_mut(&root) else {
                return Ok(());
            };
            let Some(round) = grant.take_round(turn.id) else {
                return Ok(());
            };
            if !grant.armed() {
                return Ok(());
            }
            if !matches!(
                &turn.state,
                TurnState::Finished {
                    result: TurnResult::Stopped(StopReason::EndTurn) | TurnResult::Yielded,
                    ..
                }
            ) {
                grant.disarm(GoalDisarmReason::ExecutionEnded);
                return Ok(());
            }
            round
        };
        let record = self.store.goal(root).await?;
        let mut goals = self.store.goal_drivers.lock();
        let Some(grant) = goals.grants.get_mut(&root).filter(|grant| grant.armed()) else {
            return Ok(());
        };
        let Some(goal) = record.goal else {
            grant.disarm(GoalDisarmReason::Inactive);
            return Ok(());
        };
        if record.revision != grant.goal_revision || goal.state != GoalState::Active {
            grant.disarm(GoalDisarmReason::GoalChanged);
            return Ok(());
        }
        grant.stalled_rounds = if round.progress == goal.progress {
            grant.stalled_rounds + 1
        } else {
            0
        };
        if grant.stalled_rounds >= grant.policy.max_stalled_rounds {
            grant.disarm(GoalDisarmReason::NoProgress);
        } else if grant.rounds_started >= grant.policy.max_rounds {
            grant.disarm(GoalDisarmReason::RoundLimit);
        }
        goals.wake();
        Ok(())
    }

    pub(crate) async fn drive_goals(
        &mut self,
        commands: &tokio::sync::mpsc::Receiver<crate::runtime::Queued>,
        controls: &tokio::sync::mpsc::Receiver<crate::runtime::Queued>,
    ) -> Result<()> {
        self.store.goal_drivers.lock().expire();
        let roots = self
            .store
            .goal_drivers
            .lock()
            .grants
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for root in roots {
            if !commands.is_empty() || !controls.is_empty() {
                self.store.goal_drivers.lock().wake();
                break;
            }
            if self.at_capacity() {
                break;
            }
            let Some((revision, branch, deadline)) = self.store.goal_drivers.lock().candidate(root)
            else {
                continue;
            };
            if self
                .active
                .values()
                .any(|active| active.session.root_id == root)
            {
                continue;
            }
            let session = self.store.session(root).await?;
            if self.is_stopping(&session) || self.store.dispatch_state(root).await?.is_paused() {
                self.store
                    .goal_drivers
                    .lock()
                    .disarm(root, GoalDisarmReason::Stop);
                continue;
            }
            let record = self.store.goal(root).await?;
            let Some(goal) = record
                .goal
                .filter(|goal| record.revision == revision && goal.state == GoalState::Active)
            else {
                self.store
                    .goal_drivers
                    .lock()
                    .disarm(root, GoalDisarmReason::GoalChanged);
                continue;
            };
            let (session, models) = match self.resolve_model(session, false, None).await {
                Ok(value) => value,
                Err(AshError::App(AppError::Busy)) => continue,
                Err(error) => return Err(error),
            };
            let workspace = self.store.workspace(root).await?;
            if !commands.is_empty() || !controls.is_empty() {
                self.store.goal_drivers.lock().wake();
                break;
            }
            let claimed = self
                .store
                .claim_goal(root, branch, revision, deadline, session.config.model)
                .await;
            self.store.goal_drivers.lock().expire();
            let (session, input, turn) = match claimed {
                Ok(Some(claimed)) => claimed,
                Ok(None) => continue,
                Err(AshError::App(AppError::Conflict | AppError::Forbidden)) => {
                    self.store
                        .goal_drivers
                        .lock()
                        .disarm(root, GoalDisarmReason::GoalChanged);
                    continue;
                }
                Err(error) => return Err(error),
            };
            self.store
                .goal_drivers
                .lock()
                .grants
                .get_mut(&root)
                .ok_or(AppError::Conflict)?
                .start_round(turn.id, goal.progress);
            self.start(
                &session,
                &turn,
                vec![(*input).clone()],
                ExecutionEnvironment {
                    workspace,
                    role: ExecutionRole::Ordinary,
                },
                models,
                None,
            );
            self.publish_history_changed(&session);
            self.publish(
                Change::BranchesChanged {
                    session_id: session.id,
                },
                Some(&session),
            );
            self.publish_session(root).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disarmed_grant_keeps_the_round_until_its_own_turn_finishes() {
        let root = SessionId::new();
        let turn = TurnId::new();
        let policy = GoalPolicy {
            max_rounds: 2,
            max_stalled_rounds: 1,
            max_seconds: 10,
        };
        let mut grant = Grant::new(1, policy, BranchId::new());
        grant.start_round(turn, "starting progress".into());
        grant.disarm(GoalDisarmReason::Deadline);
        grant.disarm(GoalDisarmReason::Stop);

        assert!(grant.take_round(TurnId::new()).is_none());
        assert_eq!(grant.view(root).in_flight, Some(turn));
        let round = grant.take_round(turn).unwrap();
        assert_eq!(round.progress, "starting progress");
        let view = grant.view(root);
        assert_eq!(view.in_flight, None);
        assert_eq!(view.rounds_started, 1);
        assert_eq!(
            view.status,
            GoalContinuationStatus::Disarmed {
                reason: GoalDisarmReason::Deadline,
            }
        );
    }
}
