//! Shutdown review step keys (SPEC §3.2, §6.7).
//!
//! 1. Incomplete today: `x` done, `>` tomorrow, `zt` / `zw` / `zm` / `zd` defer, `ss` someday.
//! 2. Stale rolled (`rollover_count >= 3`): `d` defer a week, `s` someday, `#` delete (`y`
//!    confirms), `→` / `l` keep (this review only; `rollover_count` is not reset), plus `x`
//!    and `z*`.
//! 3. Time & focus: `a` log time on the selected row's task, `e` / `enter` open its time
//!    entries (adjust / delete there).
//! 4. Daily summary of today (shared summary-step keys in `mod.rs`).
//! 5. Tomorrow: `P` opens the Planner for tomorrow.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use muster_core::{TaskId, TaskStatus};

use crate::model::{EffectCmd, Model, Overlay, Screen};
use crate::tasks_state::{InlinePromptKind, InlinePromptState, shift_days};

impl Model {
    /// Task id of the selected row on the current Shutdown step.
    fn shutdown_row_task(&self) -> Option<TaskId> {
        let w = self.review.wizard.as_ref()?;
        let d = w.shutdown()?;
        let i = w.cursor();
        match w.step {
            0 => d.incomplete.get(i).map(|t| t.id),
            1 => w.stale_rows().get(i).map(|t| t.id),
            2 => d.entries.get(i).map(|e| e.entry.task_id).or_else(|| {
                d.untracked
                    .get(i.checked_sub(d.entries.len())?)
                    .map(|t| t.id)
            }),
            4 => {
                let events = d.tomorrow_events.len();
                (i >= events)
                    .then(|| d.tomorrow_tasks.get(i - events).map(|t| t.id))
                    .flatten()
            }
            _ => None,
        }
    }

    /// Keys on a Shutdown step (`None` = not consumed).
    pub(super) fn shutdown_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        let w = self.review.wizard.as_mut()?;
        let step = w.step;
        let pending = w.pending.take();
        let id = self.shutdown_row_task();
        if let Some(prefix) = pending {
            self.dirty = true;
            let Some(id) = id else {
                return Some(Vec::new());
            };
            return Some(match (prefix, key.code) {
                ('z', KeyCode::Char('t')) => self.review_defer(id, 1, "until tomorrow"),
                ('z', KeyCode::Char('w')) => self.review_defer(id, 7, "until next week"),
                ('z', KeyCode::Char('m')) => self.review_defer(id, 30, "until next month"),
                ('z', KeyCode::Char('d')) => self.review_defer_custom(id),
                ('s', KeyCode::Char('s')) => {
                    self.review_status(id, TaskStatus::Someday, "Moved to someday")
                }
                _ => Vec::new(),
            });
        }
        match (step, key.code) {
            (0 | 1, KeyCode::Char('x')) => Some(match id {
                Some(id) => self.review_status(id, TaskStatus::Done, "Completed"),
                None => Vec::new(),
            }),
            (0, KeyCode::Char('>')) => {
                Some(id.map(|id| self.review_tomorrow(id)).unwrap_or_default())
            }
            (0 | 1, KeyCode::Char('z')) | (0, KeyCode::Char('s')) => {
                if id.is_some()
                    && let Some(w) = self.review.wizard.as_mut()
                    && let KeyCode::Char(c) = key.code
                {
                    w.pending = Some(c);
                    self.dirty = true;
                }
                Some(Vec::new())
            }
            (1, KeyCode::Char('d')) => Some(
                id.map(|id| self.review_defer(id, 7, "a week"))
                    .unwrap_or_default(),
            ),
            (1, KeyCode::Char('s')) => Some(match id {
                Some(id) => self.review_status(id, TaskStatus::Someday, "Moved to someday"),
                None => Vec::new(),
            }),
            (1, KeyCode::Char('#')) => Some(match id {
                Some(id) => self.review_confirm_delete(id, now),
                None => Vec::new(),
            }),
            (1, KeyCode::Right | KeyCode::Char('l')) => {
                if let Some(id) = id
                    && let Some(w) = self.review.wizard.as_mut()
                {
                    w.kept.insert(id);
                    self.dirty = true;
                    let label = self.review_task_label(id);
                    self.push_toast(
                        crate::model::ToastLevel::Info,
                        format!("Kept {label} for now"),
                        now,
                    );
                }
                Some(Vec::new())
            }
            (2, KeyCode::Char('a')) => Some(match id {
                Some(id) => {
                    self.overlay = Overlay::InlinePrompt(InlinePromptState {
                        kind: InlinePromptKind::AddTimeEntry,
                        target_ids: vec![id],
                        input: String::new(),
                        hint: "45m note | 09:00-10:30 note | 2026-12-14 09:00 45m".to_owned(),
                    });
                    self.dirty = true;
                    Vec::new()
                }
                None => Vec::new(),
            }),
            (2, KeyCode::Char('e') | KeyCode::Enter) => {
                Some(id.map(|id| self.open_time_entries(id)).unwrap_or_default())
            }
            (4, KeyCode::Char('P')) => Some(self.review_plan_tomorrow(now)),
            _ => None,
        }
    }

    /// `P` on the Tomorrow step: the Today screen on tomorrow with the Planner's proposal.
    fn review_plan_tomorrow(&mut self, now: Instant) -> Vec<EffectCmd> {
        let Some(tomorrow) = shift_days(self.cal_today(), 1) else {
            return Vec::new();
        };
        let mut cmds = self.navigate_to(Screen::Today);
        self.calendar.today_date = Some(tomorrow);
        self.calendar.today_minute = None;
        cmds.extend(self.run_planner(now));
        cmds
    }
}
