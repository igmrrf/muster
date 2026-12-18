//! Monthly weighted cloud token budget (SPEC §10.2).
//!
//! `weighted = input + output + cache_read × ai.cache_read_weight` summed over the calendar
//! month (local time) for rows with `counts_toward_budget = 1`. Local providers (`ollama`,
//! `auth = "none"` custom endpoints) are logged but never counted or gated.
//!
//! - `< 80 %`: proceed.
//! - `>= 80 %`: proceed with a warning banner.
//! - `>= 100 %`: soft stop. Background calls pause; on-demand calls need **Allow once** (or a
//!   raised budget in Settings) and otherwise fall back to the template / decline.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use muster_store::AiUsageTotals;

/// Budget level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetLevel {
    Ok,
    /// `>= 80 %` (percent, rounded down).
    Warn(u32),
    /// `>= 100 %`.
    Exceeded(u32),
}

/// Usage of the current month against the budget.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BudgetStatus {
    /// Weighted tokens counted this month.
    pub used: u64,
    /// `ai.monthly_token_budget`.
    pub budget: u64,
    pub level: BudgetLevel,
}

impl BudgetStatus {
    /// Percent of the budget used (rounded down; budget 0 = 100 %).
    #[must_use]
    pub fn percent(&self) -> u32 {
        percent(self.used, self.budget)
    }

    /// Banner text for `>= 80 %` (`None` below).
    #[must_use]
    pub fn banner(&self) -> Option<String> {
        match self.level {
            BudgetLevel::Ok => None,
            BudgetLevel::Warn(p) => Some(format!(
                "AI budget {p}% used this month ({} / {} weighted tokens)",
                human_tokens(self.used),
                human_tokens(self.budget)
            )),
            BudgetLevel::Exceeded(p) => Some(format!(
                "AI budget reached ({p}%): {} / {} weighted tokens this month",
                human_tokens(self.used),
                human_tokens(self.budget)
            )),
        }
    }
}

fn percent(used: u64, budget: u64) -> u32 {
    if budget == 0 {
        return 100;
    }
    u32::try_from(u128::from(used) * 100 / u128::from(budget)).unwrap_or(u32::MAX)
}

/// Weighted tokens of one row / total.
#[must_use]
pub fn weighted(input: u64, output: u64, cache_read: u64, cache_read_weight: f64) -> u64 {
    let w = if cache_read_weight.is_finite() {
        cache_read_weight.clamp(0.0, 1.0)
    } else {
        0.1
    };
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let cache = (cache_read as f64 * w).round() as u64;
    input.saturating_add(output).saturating_add(cache)
}

/// Level for `used` of `budget`.
#[must_use]
pub fn level(used: u64, budget: u64) -> BudgetLevel {
    let p = percent(used, budget);
    if p >= 100 {
        BudgetLevel::Exceeded(p)
    } else if p >= 80 {
        BudgetLevel::Warn(p)
    } else {
        BudgetLevel::Ok
    }
}

/// Budget status from this month's totals (only counted rows).
#[must_use]
pub fn status(totals: &[AiUsageTotals], budget: u64, cache_read_weight: f64) -> BudgetStatus {
    let used = totals
        .iter()
        .filter(|t| t.counts_toward_budget)
        .map(|t| {
            weighted(
                t.input_tokens,
                t.output_tokens,
                t.cache_read_tokens,
                cache_read_weight,
            )
        })
        .fold(0_u64, u64::saturating_add);
    BudgetStatus {
        used,
        budget,
        level: level(used, budget),
    }
}

/// Start of the calendar month containing `now` in `tz`.
#[must_use]
pub fn month_start(now: Timestamp, tz: &TimeZone) -> Timestamp {
    let first = now.to_zoned_datetime(tz.clone()).date().first_of_month();
    muster_core::day_bounds(first, tz).map_or(now, |b| b.start)
}

/// What triggered a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Explicit user action.
    OnDemand,
    /// Automatic / background (`brief_on_launch`, `digest_auto`).
    Background,
}

/// Gate decision before sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Send (with a banner when `warn`).
    Proceed { warn: bool },
    /// Background call paused at 100 %.
    Paused,
    /// On-demand call at 100 %: offer "Allow once" / "Raise budget in Settings".
    NeedsAllowOnce,
}

/// Decide whether a call may proceed.
#[must_use]
pub fn gate(
    status: &BudgetStatus,
    counts_toward_budget: bool,
    trigger: Trigger,
    allow_once: bool,
) -> Gate {
    if !counts_toward_budget {
        return Gate::Proceed { warn: false };
    }
    match status.level {
        BudgetLevel::Ok => Gate::Proceed { warn: false },
        BudgetLevel::Warn(_) => Gate::Proceed { warn: true },
        BudgetLevel::Exceeded(_) => match trigger {
            Trigger::Background => Gate::Paused,
            Trigger::OnDemand if allow_once => Gate::Proceed { warn: true },
            Trigger::OnDemand => Gate::NeedsAllowOnce,
        },
    }
}

/// `1.2M` / `850k` / `12`.
#[must_use]
pub fn human_tokens(n: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let f = n as f64;
    if n >= 1_000_000 {
        let s = format!("{:.1}M", f / 1_000_000.0);
        s.replace(".0M", "M")
    } else if n >= 10_000 {
        format!("{}k", n / 1000)
    } else if n >= 1000 {
        let s = format!("{:.1}k", f / 1000.0);
        s.replace(".0k", "k")
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tot(provider: &str, i: u64, o: u64, c: u64, counted: bool) -> AiUsageTotals {
        AiUsageTotals {
            provider: provider.into(),
            model: "m".into(),
            requests: 1,
            input_tokens: i,
            output_tokens: o,
            cache_read_tokens: c,
            counts_toward_budget: counted,
        }
    }

    #[test]
    fn cache_reads_weigh_point_one_and_local_usage_is_excluded() {
        assert_eq!(weighted(100, 50, 1000, 0.1), 250);
        let totals = [
            tot("anthropic", 3_000_000, 500_000, 5_000_000, true),
            tot("ollama", 9_000_000, 9_000_000, 0, false),
        ];
        let s = status(&totals, 5_000_000, 0.1);
        assert_eq!(s.used, 4_000_000);
        assert_eq!(s.level, BudgetLevel::Warn(80));
        assert!(s.banner().unwrap().contains("80%"));
    }

    #[test]
    fn thresholds_and_gates() {
        assert_eq!(level(3_999_999, 5_000_000), BudgetLevel::Ok);
        assert_eq!(level(4_000_000, 5_000_000), BudgetLevel::Warn(80));
        assert_eq!(level(4_999_999, 5_000_000), BudgetLevel::Warn(99));
        assert_eq!(level(5_000_000, 5_000_000), BudgetLevel::Exceeded(100));
        let over = BudgetStatus {
            used: 6_000_000,
            budget: 5_000_000,
            level: level(6_000_000, 5_000_000),
        };
        assert_eq!(
            gate(&over, true, Trigger::OnDemand, false),
            Gate::NeedsAllowOnce
        );
        assert_eq!(
            gate(&over, true, Trigger::OnDemand, true),
            Gate::Proceed { warn: true }
        );
        assert_eq!(gate(&over, true, Trigger::Background, true), Gate::Paused);
        // Local providers are never gated.
        assert_eq!(
            gate(&over, false, Trigger::Background, false),
            Gate::Proceed { warn: false }
        );
        let warn = BudgetStatus {
            used: 4_100_000,
            budget: 5_000_000,
            level: level(4_100_000, 5_000_000),
        };
        assert_eq!(
            gate(&warn, true, Trigger::OnDemand, false),
            Gate::Proceed { warn: true }
        );
        assert_eq!(human_tokens(4_100_000), "4.1M");
        assert_eq!(human_tokens(5_000_000), "5M");
        assert_eq!(human_tokens(850_000), "850k");
    }

    #[test]
    fn month_start_is_local_first_of_month() {
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        let now: Timestamp = "2026-12-18T10:00:00Z".parse().unwrap();
        assert_eq!(month_start(now, &tz).to_string(), "2026-11-30T23:00:00Z");
    }
}
