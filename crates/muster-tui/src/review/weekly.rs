//! Weekly review step keys (SPEC §3.2).
//!
//! 1. Inbox sweep: `T` / `enter` jump to Triage on the Inbox screen.
//! 2. Waiting & someday: `f` follow up (schedule today), `o` reopen (status `next`), `c`
//!    archive (status `cancelled`), `x` done.
//! 3. Project health: `enter` opens the project's tasks.
//! 4. Weekly stats (read-only).
//! 5. Weekly summary (shared summary-step keys in `mod.rs`).

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use muster_core::{TaskId, TaskStatus};

use crate::model::{EffectCmd, Model, Screen, ToastLevel};

impl Model {
    /// Task id of the selected Waiting / Someday row.
    fn weekly_row_task(&self) -> Option<TaskId> {
        let w = self.review.wizard.as_ref()?;
        let d = w.weekly()?;
        let i = w.cursor();
        d.waiting
            .get(i)
            .or_else(|| d.stale_someday.get(i.checked_sub(d.waiting.len())?))
            .map(|a| a.task.id)
    }

    /// Keys on a Weekly step (`None` = not consumed).
    pub(super) fn weekly_key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<EffectCmd>> {
        let step = self.review.wizard.as_ref()?.step;
        match (step, key.code) {
            (0, KeyCode::Char('T') | KeyCode::Enter) => {
                let mut cmds = self.navigate_to(Screen::Inbox);
                cmds.extend(self.enter_triage(now));
                Some(cmds)
            }
            (1, KeyCode::Char('x' | 'o' | 'c' | 'f')) => {
                let Some(id) = self.weekly_row_task() else {
                    return Some(Vec::new());
                };
                Some(match key.code {
                    KeyCode::Char('x') => self.review_status(id, TaskStatus::Done, "Completed"),
                    KeyCode::Char('o') => self.review_status(id, TaskStatus::Next, "Reopened"),
                    KeyCode::Char('c') => self.review_status(id, TaskStatus::Cancelled, "Archived"),
                    _ => {
                        let today = self.today_date();
                        self.review_update(id, "Follow up today:", |t| {
                            t.scheduled_for = Some(today);
                        })
                    }
                })
            }
            (2, KeyCode::Enter) => {
                let w = self.review.wizard.as_ref()?;
                let p = w.weekly()?.projects.get(w.cursor())?.project.clone();
                self.project_filter = Some(p.id);
                let cmds = self.navigate_to(Screen::Tasks);
                self.push_toast(ToastLevel::Info, format!("Project: +{}", p.name), now);
                Some(cmds)
            }
            _ => None,
        }
    }
}
