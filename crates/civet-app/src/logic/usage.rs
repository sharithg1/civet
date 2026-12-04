//! Pure helpers for agent usage (lib/usage.ts; the usage model, the stats
//! view's usage panel, the sidebar's per-worktree spend): rolling sessions
//! up by local day, worktree and project, and formatting money and token
//! counts. Costs are the daemon's estimates (micro-dollars at its list
//! prices).
//!
//! Local days use the system time zone ([`chrono::Local`]); the `_in`
//! variants take any zone (tests use a fixed one).

use std::collections::HashMap;
use std::hash::Hash;

use chrono::{Days, NaiveTime, TimeZone};
use civet_proto::{AgentSessionUsage, RepoId, TokenCounts, WorktreeId};

use super::stats::round;

pub fn total_tokens(t: &TokenCounts) -> u64 {
    t.total()
}

pub fn add_tokens(a: &TokenCounts, b: &TokenCounts) -> TokenCounts {
    let mut out = *a;
    out.add(b);
    out
}

/// `1234567` → `1,234,567`.
fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Micro-dollars → "$0.42", "$12.30", "$1,234", "<$0.01", "$0".
pub fn format_usd(micros: u64) -> String {
    if micros == 0 {
        return "$0".into();
    }
    let usd = micros as f64 / 1e6;
    if usd < 0.01 {
        return "<$0.01".into();
    }
    if usd >= 1000.0 {
        return format!("${}", thousands(round(usd) as u64));
    }
    // toFixed(2), ties up.
    let cents = round(usd * 100.0) as u64;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// 950, 12.3K, 4.5M, 1.2B.
pub fn format_tokens(n: u64) -> String {
    let n = n as f64;
    for (size, unit) in [(1e9, "B"), (1e6, "M"), (1e3, "K")] {
        if n >= size {
            let v = n / size;
            let num = if v >= 100.0 {
                round(v).to_string()
            } else {
                super::stats::fixed1(v)
            };
            return format!("{num}{unit}");
        }
    }
    round(n).to_string()
}

/// Local midnight of the day containing `ms` (ms since epoch) in `tz`.
pub fn start_of_day_in<Tz: TimeZone>(tz: &Tz, ms: i64) -> i64 {
    let Some(at) = tz.timestamp_millis_opt(ms).earliest() else {
        return ms;
    };
    midnight(tz, at.date_naive()).unwrap_or(ms)
}

/// The first instant of `date` in `tz` (a DST gap at midnight moves it).
fn midnight<Tz: TimeZone>(tz: &Tz, date: chrono::NaiveDate) -> Option<i64> {
    let naive = date.and_time(NaiveTime::MIN);
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            // Midnight doesn't exist (a gap): the next hour does.
            tz.from_local_datetime(&(naive + chrono::Duration::hours(1)))
                .earliest()
        })
        .map(|d| d.timestamp_millis())
}

/// Local midnight of the day containing `ms`.
pub fn start_of_local_day(ms: i64) -> i64 {
    start_of_day_in(&chrono::Local, ms)
}

/// Totals of a set of sessions, counting only hours at or after `from_ms`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageTotals {
    pub cost_micros: u64,
    pub tokens: TokenCounts,
    pub unpriced_tokens: u64,
    /// Sessions with any usage in it.
    pub sessions: u64,
    pub last_ms: u64,
}

fn add_session(t: UsageTotals, s: &AgentSessionUsage, from_ms: u64) -> UsageTotals {
    let mut cost_micros = 0;
    let mut tokens = TokenCounts::default();
    for h in s.hours.iter().filter(|h| h.hour_ms >= from_ms) {
        cost_micros += h.cost_micros;
        tokens.add(&h.tokens);
    }
    let n = tokens.total();
    if n == 0 {
        return t;
    }
    // Unpriced tokens are per session: share them out by the hours counted.
    let all = s.tokens.total();
    let unpriced = if all > 0 {
        round(s.unpriced_tokens as f64 * n as f64 / all as f64) as u64
    } else {
        0
    };
    UsageTotals {
        cost_micros: t.cost_micros + cost_micros,
        tokens: add_tokens(&t.tokens, &tokens),
        unpriced_tokens: t.unpriced_tokens + unpriced,
        sessions: t.sessions + 1,
        last_ms: t.last_ms.max(s.last_ms),
    }
}

pub fn totals(sessions: &[AgentSessionUsage], from_ms: u64) -> UsageTotals {
    sessions
        .iter()
        .fold(UsageTotals::default(), |t, s| add_session(t, s, from_ms))
}

/// One row per key (worktree, project...), most spent first, then most
/// tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRow<K> {
    pub key: K,
    pub totals: UsageTotals,
}

fn group_by<K: Clone + Eq + Hash>(
    sessions: &[AgentSessionUsage],
    key: impl Fn(&AgentSessionUsage) -> K,
    from_ms: u64,
) -> Vec<UsageRow<K>> {
    let mut order: Vec<K> = Vec::new();
    let mut m: HashMap<K, UsageTotals> = HashMap::new();
    for s in sessions {
        let k = key(s);
        let t = m.entry(k.clone()).or_insert_with(|| {
            order.push(k.clone());
            UsageTotals::default()
        });
        *t = add_session(*t, s, from_ms);
    }
    let mut rows: Vec<UsageRow<K>> = order
        .into_iter()
        .filter_map(|k| {
            let totals = m.remove(&k)?;
            (totals.sessions > 0).then_some(UsageRow { key: k, totals })
        })
        .collect();
    rows.sort_by(|a, b| {
        let (a, b) = (&a.totals, &b.totals);
        b.cost_micros
            .cmp(&a.cost_micros)
            .then(b.tokens.total().cmp(&a.tokens.total()))
            .then(b.last_ms.cmp(&a.last_ms))
    });
    rows
}

/// By worktree; None collects sessions in no project's worktree.
pub fn by_worktree(
    sessions: &[AgentSessionUsage],
    from_ms: u64,
) -> Vec<UsageRow<Option<WorktreeId>>> {
    group_by(sessions, |s| s.worktree.clone(), from_ms)
}

/// By project; None collects sessions in no project.
pub fn by_project(sessions: &[AgentSessionUsage], from_ms: u64) -> Vec<UsageRow<Option<RepoId>>> {
    group_by(sessions, |s| s.repo.clone(), from_ms)
}

/// Spend and tokens of one local day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageDay {
    /// Local midnight, ms since epoch.
    pub day_ms: i64,
    pub cost_micros: u64,
    pub tokens: u64,
}

/// The last `days` local days up to the one containing `now_ms`, oldest
/// first, days without usage included.
pub fn daily_usage(sessions: &[AgentSessionUsage], days: u32, now_ms: i64) -> Vec<UsageDay> {
    daily_usage_in(&chrono::Local, sessions, days, now_ms)
}

/// [`daily_usage`] in the zone `tz`.
pub fn daily_usage_in<Tz: TimeZone>(
    tz: &Tz,
    sessions: &[AgentSessionUsage],
    days: u32,
    now_ms: i64,
) -> Vec<UsageDay> {
    let today = start_of_day_in(tz, now_ms);
    let Some(today_date) = tz
        .timestamp_millis_opt(today)
        .earliest()
        .map(|d| d.date_naive())
    else {
        return Vec::new();
    };
    // Step back by calendar days (DST days are 23 or 25 hours long).
    let mut out: Vec<UsageDay> = (0..days)
        .rev()
        .filter_map(|i| {
            let date = today_date.checked_sub_days(Days::new(u64::from(i)))?;
            Some(UsageDay {
                day_ms: midnight(tz, date)?,
                cost_micros: 0,
                tokens: 0,
            })
        })
        .collect();
    let first = out.first().map_or(today, |d| d.day_ms);
    let tomorrow = today_date
        .checked_add_days(Days::new(1))
        .and_then(|d| midnight(tz, d))
        .unwrap_or(i64::MAX);
    for h in sessions.iter().flat_map(|s| &s.hours) {
        let at = i64::try_from(h.hour_ms).unwrap_or(i64::MAX);
        if at < first || at >= tomorrow {
            continue;
        }
        if let Some(day) = out.iter_mut().rev().find(|d| d.day_ms <= at) {
            day.cost_micros += h.cost_micros;
            day.tokens += h.tokens.total();
        }
    }
    out
}

/// "claude-opus-5-5" → "Opus 5.5", "gpt-5-codex" → "gpt-5-codex".
pub fn model_label(model: &str) -> String {
    let Some(rest) = model.strip_prefix("claude-") else {
        return model.to_owned();
    };
    let family: String = rest.chars().take_while(char::is_ascii_lowercase).collect();
    let rest = &rest[family.len()..];
    let Some(rest) = rest.strip_prefix('-') else {
        return model.to_owned();
    };
    let major: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if family.is_empty() || major.is_empty() {
        return model.to_owned();
    }
    let minor: String = rest[major.len()..]
        .strip_prefix('-')
        .map(|r| r.chars().take_while(char::is_ascii_digit).collect())
        .unwrap_or_default();
    let mut name = family;
    name[..1].make_ascii_uppercase();
    if !minor.is_empty() && minor.len() <= 2 {
        format!("{name} {major}.{minor}")
    } else {
        format!("{name} {major}")
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use civet_proto::{UsageAgent, UsageHour};

    use super::*;

    const HOUR: u64 = 3_600_000;

    fn hour(hour_ms: u64, cost_micros: u64, output: u64) -> UsageHour {
        UsageHour {
            hour_ms,
            cost_micros,
            tokens: TokenCounts {
                input: 1,
                output,
                cache_write: 0,
                cache_read: 0,
            },
        }
    }

    fn session(id: &str, hours: Vec<UsageHour>) -> AgentSessionUsage {
        let mut tokens = TokenCounts::default();
        for h in &hours {
            tokens.add(&h.tokens);
        }
        AgentSessionUsage {
            agent: UsageAgent::Claude,
            session_id: id.into(),
            cwd: "/w".into(),
            worktree: Some(WorktreeId("/w".into())),
            repo: Some(RepoId("r".into())),
            models: vec!["claude-opus-5-5".into()],
            first_ms: hours.first().map_or(0, |h| h.hour_ms),
            last_ms: hours.last().map_or(0, |h| h.hour_ms),
            tokens,
            cost_micros: hours.iter().map(|h| h.cost_micros).sum(),
            unpriced_tokens: 0,
            hours,
        }
    }

    #[test]
    fn formats_dollars_from_micro_dollars() {
        assert_eq!(format_usd(0), "$0");
        assert_eq!(format_usd(4_000), "<$0.01");
        assert_eq!(format_usd(420_000), "$0.42");
        assert_eq!(format_usd(12_300_000), "$12.30");
        assert_eq!(format_usd(1_234_567_890), "$1,235");
        assert_eq!(format_usd(999_999_000_000), "$999,999");
    }

    #[test]
    fn formats_token_counts() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(12_345), "12.3K");
        assert_eq!(format_tokens(4_500_000), "4.5M");
        assert_eq!(format_tokens(298_472_864), "298M");
        assert_eq!(format_tokens(1_200_000_000), "1.2B");
    }

    #[test]
    fn names_claude_models() {
        assert_eq!(model_label("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_label("claude-sonnet-5"), "Sonnet 5");
        assert_eq!(model_label("claude-sonnet-4-5-20250929"), "Sonnet 4.5");
        assert_eq!(model_label("claude-opus-4-20250514"), "Opus 4");
        assert_eq!(model_label("gpt-5-codex"), "gpt-5-codex");
        assert_eq!(model_label("claude-"), "claude-");
    }

    /// The TS fixtures, in a fixed zone (UTC−7) so the test doesn't depend on
    /// the machine's.
    struct Fixture {
        tz: FixedOffset,
        now: i64,
        today: u64,
        sessions: [AgentSessionUsage; 3],
    }

    fn fixture() -> Fixture {
        let tz = FixedOffset::west_opt(7 * 3600).unwrap();
        let now = tz
            .with_ymd_and_hms(2026, 10, 27, 15, 30, 0)
            .unwrap()
            .timestamp_millis();
        let today = start_of_day_in(&tz, now) as u64;
        let a = session(
            "a",
            vec![
                hour(today - 2 * 24 * HOUR, 1_000_000, 100),
                hour(today + 10 * HOUR, 2_000_000, 100),
            ],
        );
        let mut b = session("b", vec![hour(today + 11 * HOUR, 500_000, 100)]);
        b.worktree = Some(WorktreeId("/w2".into()));
        let mut c = session("c", vec![hour(today + 12 * HOUR, 0, 999)]);
        c.worktree = None;
        c.repo = None;
        c.agent = UsageAgent::Codex;
        c.models = vec!["gpt-6-astra".into()];
        c.unpriced_tokens = 1000;
        Fixture {
            tz,
            now,
            today,
            sessions: [a, b, c],
        }
    }

    #[test]
    fn totals_from_a_time() {
        let f = fixture();
        let all = totals(&f.sessions, 0);
        assert_eq!(all.cost_micros, 3_500_000);
        assert_eq!(all.sessions, 3);
        assert_eq!(all.unpriced_tokens, 1000);
        let t = totals(&f.sessions, f.today);
        assert_eq!(t.cost_micros, 2_500_000);
        assert_eq!(t.tokens.total(), 101 + 101 + 1000);
        // Only part of a's tokens count: nothing unpriced from it.
        assert_eq!(t.unpriced_tokens, 1000);
        assert_eq!(totals(&f.sessions[..1], f.today + 20 * HOUR).sessions, 0);
    }

    #[test]
    fn groups_by_worktree_and_project_most_spent_first() {
        let f = fixture();
        let wt = |s: &str| Some(WorktreeId(s.into()));
        let rows: Vec<_> = by_worktree(&f.sessions, 0)
            .into_iter()
            .map(|r| (r.key, r.totals.cost_micros))
            .collect();
        assert_eq!(
            rows,
            [(wt("/w"), 3_000_000), (wt("/w2"), 500_000), (None, 0)]
        );
        let rows: Vec<_> = by_project(&f.sessions, 0)
            .into_iter()
            .map(|r| (r.key, r.totals.cost_micros, r.totals.sessions))
            .collect();
        assert_eq!(
            rows,
            [(Some(RepoId("r".into())), 3_500_000, 2), (None, 0, 1)]
        );
        let keys: Vec<_> = by_worktree(&f.sessions[..2], f.today + 11 * HOUR)
            .into_iter()
            .map(|r| r.key)
            .collect();
        assert_eq!(keys, [wt("/w2")]);
    }

    #[test]
    fn buckets_hours_into_local_days_empty_days_included() {
        let f = fixture();
        let days = daily_usage_in(&f.tz, &f.sessions, 7, f.now);
        assert_eq!(days.len(), 7);
        let last = days[6];
        assert_eq!(last.day_ms, f.today as i64);
        assert_eq!(last.cost_micros, 2_500_000);
        assert_eq!(days[4].cost_micros, 1_000_000);
        assert_eq!(days[5].cost_micros, 0);
        assert_eq!(last.tokens, 101 + 101 + 1000);
        // Older than the window: left out.
        let two: u64 = daily_usage_in(&f.tz, &f.sessions[..1], 2, f.now)
            .iter()
            .map(|d| d.cost_micros)
            .sum();
        assert_eq!(two, 2_000_000);
        // The system zone works too.
        assert_eq!(daily_usage(&f.sessions, 3, f.now).len(), 3);
    }

    #[test]
    fn days_follow_the_calendar_across_dst() {
        // 2026-03-08 is 23 hours long in New York; a fixed-offset zone has
        // no DST, so check the step is by calendar day there instead.
        let tz = FixedOffset::east_opt(5 * 3600 + 1800).unwrap();
        let now = tz
            .with_ymd_and_hms(2026, 3, 9, 0, 10, 0)
            .unwrap()
            .timestamp_millis();
        let days = daily_usage_in(&tz, &[], 2, now);
        assert_eq!(days[1].day_ms - days[0].day_ms, 24 * HOUR as i64);
        assert_eq!(start_of_day_in(&tz, now), days[1].day_ms);
    }
}
