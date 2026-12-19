//! Group-join batches completions from parallel background sub-agents.
//!
//! When one assistant turn spawns several background sub-agents, the parent
//! receives one combined `<task-notification>` when the batch finishes instead
//! of separate notifications. The joiner holds completions until the group
//! finishes or hits the group timeout (120s by default), then re-batches
//! unfinished members for a 15s straggler window.
//!
//! **Single owner, one task.** All group state lives inside one `tokio::spawn`ed
//! joiner task ([`spawn_joiner`]); every mutation happens on that task, driven by
//! a command channel ([`JoinMsg`]) and `tokio::time` timers. There is no shared
//! lock between the timers and the completion path, so a straggler completing
//! *during* delivery can neither double-deliver (its group is removed from the
//! map before its sink call) nor get dropped (an unfinished member is carried
//! into the straggler group, and a late completion for an already-delivered id
//! falls through to a single `pass` delivery).
//!
//! **Batch detection.** The grouping signal is temporal: concurrent
//! `spawn_background` calls from one parallel `Agent` batch all send
//! [`JoinMsg::Register`] back-to-back (the runs then take seconds to finish), so
//! the first register opens a *forming* group and any register within
//! [`GROUP_FORM_WINDOW`] joins it. A lone background spawn forms a group of one
//! and behaves like the old `async` delivery (bar a sub-second seal delay).

use std::collections::HashSet;

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::{sleep_until, Duration, Instant};

use crate::manager::OnComplete;
use crate::record::SubagentRecord;

/// How long a group stays *forming* after its first register — the window in
/// which further registers from the same parallel spawn join it. Kept short
/// because concurrent spawns register within microseconds; the only cost is
/// delaying a genuinely fast solo completion's notification by up to this long.
pub const GROUP_FORM_WINDOW: Duration = Duration::from_millis(750);
/// Default for the group timeout: how long a sealed group waits for its
/// remaining members **after the first member completes** before delivering what
/// has finished and re-batching the rest as stragglers. Anchored to the first
/// completion, not to group formation, so a batch where nothing has finished yet
/// waits indefinitely. Overridable via the `subagentGroupTimeoutSecs` setting;
/// 120s suits sawyer's Explore/Plan agents, which routinely run 100–200s (a
/// tighter window splits sibling agents that are "morally" one fan-out).
pub const DEFAULT_GROUP_TIMEOUT: Duration = Duration::from_secs(120);
/// Re-batch window for unfinished members after the group timeout before each
/// remaining member is delivered on its own.
pub const STRAGGLER_WINDOW: Duration = Duration::from_secs(15);

/// Commands into the joiner task. `Register` announces a background spawn (sent
/// from `spawn_background`); `Completed` reports a terminal record (sent from the
/// manager's completion path in place of the direct sink call).
pub enum JoinMsg {
    Register(String),
    Completed(Box<SubagentRecord>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Membership still growing; waits for the seal timer even if all finish.
    Forming,
    /// Membership frozen. Delivers when all members finish or when the group
    /// timeout expires. The timeout starts on the first completion, so a slow
    /// batch with no completed members waits instead of splitting into singles.
    Waiting,
    /// Post-timeout re-batch of members that hadn't finished.
    Straggler,
}

/// One tracked batch of background sub-agents.
struct Group {
    members: HashSet<String>,
    /// Terminal records collected so far, in completion order (drives the
    /// consolidated notification's ordering).
    done: Vec<SubagentRecord>,
    done_ids: HashSet<String>,
    phase: Phase,
    /// When the next timer for this group fires. `None` = no active timer (a
    /// sealed group with zero completions waits indefinitely for the first one).
    deadline: Option<Instant>,
}

impl Group {
    fn forming(id: String) -> Self {
        Self {
            members: HashSet::from([id]),
            done: Vec::new(),
            done_ids: HashSet::new(),
            phase: Phase::Forming,
            deadline: Some(Instant::now() + GROUP_FORM_WINDOW),
        }
    }

    fn all_done(&self) -> bool {
        self.done_ids.len() >= self.members.len()
    }
}

/// Spawn the joiner task and return the sender the manager pushes [`JoinMsg`]s
/// onto. The task owns `sink` and calls it once per delivered batch; it exits
/// when the sender is dropped (manager teardown). `group_timeout` bounds how long
/// a sealed group waits for stragglers after its first completion (see
/// [`DEFAULT_GROUP_TIMEOUT`]).
pub fn spawn_joiner(sink: OnComplete, group_timeout: Duration) -> UnboundedSender<JoinMsg> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(joiner_loop(rx, sink, group_timeout));
    tx
}

async fn joiner_loop(
    mut rx: UnboundedReceiver<JoinMsg>,
    sink: OnComplete,
    group_timeout: Duration,
) {
    let mut groups: Vec<Group> = Vec::new();
    loop {
        let next = groups.iter().filter_map(|g| g.deadline).min();
        tokio::select! {
            msg = rx.recv() => match msg {
                None => break, // manager dropped the sender — done.
                Some(JoinMsg::Register(id)) => register(&mut groups, id),
                Some(JoinMsg::Completed(rec)) => on_completed(&mut groups, *rec, &sink, group_timeout),
            },
            _ = sleep_until_opt(next) => on_timeout(&mut groups, &sink, group_timeout),
        }
    }
}

/// A sleep that never resolves when there is no deadline, so the `select!` just
/// waits on the channel.
async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(d) => sleep_until(d).await,
        None => std::future::pending::<()>().await,
    }
}

/// Register `id` into the open *forming* group, opening one if none is forming.
/// Idempotent: a repeated register never duplicates a member.
fn register(groups: &mut Vec<Group>, id: String) {
    if groups.iter().any(|g| g.members.contains(&id)) {
        return;
    }
    match groups.iter_mut().find(|g| g.phase == Phase::Forming) {
        Some(g) => {
            g.members.insert(id);
        }
        None => groups.push(Group::forming(id)),
    }
}

fn on_completed(
    groups: &mut Vec<Group>,
    rec: SubagentRecord,
    sink: &OnComplete,
    group_timeout: Duration,
) {
    let Some(i) = groups.iter().position(|g| g.members.contains(&rec.id)) else {
        // Untracked id (`pass`) — deliver on its own, preserving async semantics
        // for anything the joiner never saw a register for (incl. a late
        // completion for an already-delivered group).
        deliver(vec![rec], sink);
        return;
    };
    let g = &mut groups[i];
    if g.done_ids.insert(rec.id.clone()) {
        g.done.push(rec);
    }
    // A forming group holds until its seal timer even when every member is
    // already done (more registers may still arrive within the window).
    if g.phase == Phase::Forming {
        return;
    }
    if g.all_done() {
        let g = groups.remove(i);
        deliver(g.done, sink);
    } else if g.deadline.is_none() {
        // First completion of a sealed-but-idle group: now start the timeout
        // that bounds how long the finished agents wait on the stragglers
        // (anchored to the first completion, not to group formation — so a
        // uniformly-slow batch doesn't time out with nothing done).
        g.deadline = Some(Instant::now() + group_timeout);
    }
}

fn on_timeout(groups: &mut Vec<Group>, sink: &OnComplete, group_timeout: Duration) {
    let now = Instant::now();
    let mut i = 0;
    while i < groups.len() {
        match groups[i].deadline {
            Some(d) if d <= now => {}
            _ => {
                i += 1;
                continue;
            }
        }
        match groups[i].phase {
            Phase::Forming => {
                // Seal: freeze membership. If everything already finished during
                // the window, deliver now. Otherwise the group waits — armed only
                // if a first completion has already landed (else `None`, i.e.
                // wait indefinitely for the first one).
                groups[i].phase = Phase::Waiting;
                if groups[i].all_done() {
                    let g = groups.remove(i);
                    deliver(g.done, sink);
                } else {
                    groups[i].deadline = if groups[i].done_ids.is_empty() {
                        None
                    } else {
                        Some(now + group_timeout)
                    };
                    i += 1;
                }
            }
            Phase::Waiting => {
                // Group timeout: deliver what finished, re-batch the stragglers.
                let mut g = groups.remove(i);
                let unfinished: HashSet<String> =
                    g.members.difference(&g.done_ids).cloned().collect();
                deliver(std::mem::take(&mut g.done), sink);
                if !unfinished.is_empty() {
                    groups.push(Group {
                        members: unfinished,
                        done: Vec::new(),
                        done_ids: HashSet::new(),
                        phase: Phase::Straggler,
                        deadline: Some(now + STRAGGLER_WINDOW),
                    });
                }
            }
            Phase::Straggler => {
                // Re-batch window elapsed: deliver whatever arrived and drop the
                // group. Anything still outstanding delivers singly (via `pass`)
                // when it finally completes.
                let g = groups.remove(i);
                deliver(g.done, sink);
            }
        }
    }
}

/// Delivers a batch to the sink and filters out records already read through
/// `get_subagent_result`. An empty or fully consumed batch delivers nothing.
fn deliver(records: Vec<SubagentRecord>, sink: &OnComplete) {
    let batch: Vec<SubagentRecord> = records.into_iter().filter(|r| !r.result_consumed).collect();
    if !batch.is_empty() {
        sink(batch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{AgentInvocation, SubagentStatus};
    use std::sync::{Arc, Mutex};

    /// Group timeout used by these tests (the shipped default).
    const GROUP_TIMEOUT: Duration = DEFAULT_GROUP_TIMEOUT;

    fn rec(id: &str) -> SubagentRecord {
        SubagentRecord::new(
            id.to_string(),
            "general-purpose".to_string(),
            "general-purpose".to_string(),
            format!("task {id}"),
            SubagentStatus::Completed,
            AgentInvocation::default(),
            0,
        )
    }

    fn consumed(id: &str) -> SubagentRecord {
        let mut r = rec(id);
        r.result_consumed = true;
        r
    }

    /// A sink that records each delivered batch as a Vec of ids.
    fn collector() -> (OnComplete, Arc<Mutex<Vec<Vec<String>>>>) {
        let log: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        let sink: OnComplete = Box::new(move |batch: Vec<SubagentRecord>| {
            l.lock()
                .unwrap()
                .push(batch.into_iter().map(|r| r.id).collect());
        });
        (sink, log)
    }

    #[tokio::test(start_paused = true)]
    async fn parallel_batch_delivers_once() {
        let (sink, log) = collector();
        let tx = spawn_joiner(sink, GROUP_TIMEOUT);
        tx.send(JoinMsg::Register("a".into())).unwrap();
        tx.send(JoinMsg::Register("b".into())).unwrap();
        // Both finish after the seal, so the second completion delivers the pair.
        tokio::time::sleep(GROUP_FORM_WINDOW + Duration::from_millis(10)).await;
        tx.send(JoinMsg::Completed(Box::new(rec("a")))).unwrap();
        tx.send(JoinMsg::Completed(Box::new(rec("b")))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        let batches = log.lock().unwrap().clone();
        assert_eq!(batches.len(), 1, "one consolidated delivery");
        let mut ids = batches[0].clone();
        ids.sort();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[tokio::test(start_paused = true)]
    async fn all_finish_during_forming_window_still_batches() {
        let (sink, log) = collector();
        let tx = spawn_joiner(sink, GROUP_TIMEOUT);
        tx.send(JoinMsg::Register("a".into())).unwrap();
        tx.send(JoinMsg::Register("b".into())).unwrap();
        // Both complete before the seal — held, then delivered together at seal.
        tx.send(JoinMsg::Completed(Box::new(rec("a")))).unwrap();
        tx.send(JoinMsg::Completed(Box::new(rec("b")))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(log.lock().unwrap().is_empty(), "held until seal");

        tokio::time::sleep(GROUP_FORM_WINDOW).await;
        let batches = log.lock().unwrap().clone();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn solo_spawn_delivers_like_async() {
        let (sink, log) = collector();
        let tx = spawn_joiner(sink, GROUP_TIMEOUT);
        tx.send(JoinMsg::Register("a".into())).unwrap();
        tokio::time::sleep(GROUP_FORM_WINDOW + Duration::from_millis(10)).await;
        tx.send(JoinMsg::Completed(Box::new(rec("a")))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        let batches = log.lock().unwrap().clone();
        assert_eq!(batches, vec![vec!["a".to_string()]]);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_uniform_batch_still_consolidates() {
        // Three slow Explore agents finish close together after running longer
        // than GROUP_TIMEOUT. The timeout must start on the first completion,
        // so all three deliver as one batch instead of three singles.
        let (sink, log) = collector();
        let tx = spawn_joiner(sink, GROUP_TIMEOUT);
        tx.send(JoinMsg::Register("a".into())).unwrap();
        tx.send(JoinMsg::Register("b".into())).unwrap();
        tx.send(JoinMsg::Register("c".into())).unwrap();
        // Seal, then a long idle stretch far exceeding GROUP_TIMEOUT with nothing
        // done (the agents are still running).
        tokio::time::sleep(
            GROUP_FORM_WINDOW + GROUP_TIMEOUT + STRAGGLER_WINDOW + Duration::from_secs(60),
        )
        .await;
        assert!(
            log.lock().unwrap().is_empty(),
            "nothing delivered while all still running"
        );
        // Now all three finish within a few seconds of each other.
        tx.send(JoinMsg::Completed(Box::new(rec("a")))).unwrap();
        tx.send(JoinMsg::Completed(Box::new(rec("b")))).unwrap();
        tx.send(JoinMsg::Completed(Box::new(rec("c")))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        let batches = log.lock().unwrap().clone();
        assert_eq!(
            batches.len(),
            1,
            "one consolidated delivery, not three singles"
        );
        assert_eq!(batches[0].len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn group_timeout_delivers_finished_then_rebatches_straggler() {
        let (sink, log) = collector();
        let tx = spawn_joiner(sink, GROUP_TIMEOUT);
        tx.send(JoinMsg::Register("a".into())).unwrap();
        tx.send(JoinMsg::Register("b".into())).unwrap();
        tx.send(JoinMsg::Register("c".into())).unwrap();
        tokio::time::sleep(GROUP_FORM_WINDOW).await;
        // Two finish; the third stalls past the group timeout.
        tx.send(JoinMsg::Completed(Box::new(rec("a")))).unwrap();
        tx.send(JoinMsg::Completed(Box::new(rec("b")))).unwrap();
        tokio::time::sleep(GROUP_TIMEOUT + Duration::from_millis(10)).await;

        {
            let batches = log.lock().unwrap().clone();
            assert_eq!(batches.len(), 1, "the two finished delivered at timeout");
            let mut ids = batches[0].clone();
            ids.sort();
            assert_eq!(ids, vec!["a", "b"]);
        }

        // The straggler finishes within the re-batch window → its own delivery.
        tx.send(JoinMsg::Completed(Box::new(rec("c")))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        let batches = log.lock().unwrap().clone();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[1], vec!["c".to_string()]);
    }

    #[tokio::test(start_paused = true)]
    async fn straggler_never_finishing_is_dropped_after_window() {
        let (sink, log) = collector();
        let tx = spawn_joiner(sink, GROUP_TIMEOUT);
        tx.send(JoinMsg::Register("a".into())).unwrap();
        tx.send(JoinMsg::Register("b".into())).unwrap();
        tokio::time::sleep(GROUP_FORM_WINDOW).await;
        tx.send(JoinMsg::Completed(Box::new(rec("a")))).unwrap();
        // `b` never completes. Advance past the group timeout + straggler window.
        tokio::time::sleep(GROUP_TIMEOUT + STRAGGLER_WINDOW + Duration::from_millis(10)).await;

        let batches = log.lock().unwrap().clone();
        assert_eq!(batches, vec![vec!["a".to_string()]], "no drop, no hang");
    }

    #[tokio::test(start_paused = true)]
    async fn late_completion_after_delivery_passes_singly() {
        let (sink, log) = collector();
        let tx = spawn_joiner(sink, GROUP_TIMEOUT);
        tx.send(JoinMsg::Register("a".into())).unwrap();
        tokio::time::sleep(GROUP_FORM_WINDOW + Duration::from_millis(10)).await;
        tx.send(JoinMsg::Completed(Box::new(rec("a")))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        // A duplicate completion for the same id after its group is gone.
        tx.send(JoinMsg::Completed(Box::new(rec("a")))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        let batches = log.lock().unwrap().clone();
        assert_eq!(batches, vec![vec!["a".to_string()], vec!["a".to_string()]]);
    }

    #[tokio::test(start_paused = true)]
    async fn consumed_results_are_filtered_out() {
        let (sink, log) = collector();
        let tx = spawn_joiner(sink, GROUP_TIMEOUT);
        tx.send(JoinMsg::Register("a".into())).unwrap();
        tx.send(JoinMsg::Register("b".into())).unwrap();
        tokio::time::sleep(GROUP_FORM_WINDOW + Duration::from_millis(10)).await;
        tx.send(JoinMsg::Completed(Box::new(consumed("a"))))
            .unwrap();
        tx.send(JoinMsg::Completed(Box::new(rec("b")))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;

        // `a` was already consumed inline → only `b` is delivered.
        let batches = log.lock().unwrap().clone();
        assert_eq!(batches, vec![vec!["b".to_string()]]);
    }
}
