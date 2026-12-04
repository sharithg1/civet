//! Pure helpers for host stats (lib/stats.ts; the stats model, StatsView
//! and the title bar's stats indicator): merging polled samples into a
//! history, formatting, and grouping processes by worktree.

use std::collections::HashMap;

use civet_proto::{HostStats, PaneId, ProcessUsage, WorktreeId};

/// Samples kept per host (the daemon's 10 minutes at 2 s).
pub const MAX_SAMPLES: usize = civet_proto::MAX_STATS_SAMPLES;

/// Memory / disk use from which the indicator warns.
pub const WARN_FRACTION: f64 = 0.9;

/// Fold a poll into what we had: its samples continue the history when
/// they follow on from it, else (daemon restarted, or we were away longer
/// than its history) they replace it.
pub fn merge_stats(prev: Option<&HostStats>, next: HostStats) -> HostStats {
    let had = prev.map_or(&[][..], |p| &p.samples[..]);
    let last = had.last().map(|s| s.seq);
    let first = next.samples.first().map(|s| s.seq);
    let mut samples = match (first, last) {
        (None, _) => had.to_vec(),
        (Some(f), Some(l)) if f == l + 1 => {
            let mut all = had.to_vec();
            all.extend(next.samples.iter().cloned());
            all
        }
        _ => next.samples.clone(),
    };
    if samples.len() > MAX_SAMPLES {
        samples.drain(..samples.len() - MAX_SAMPLES);
    }
    HostStats { samples, ..next }
}

/// Newest seq we have, for the next poll's `since`.
pub fn newest_seq(s: Option<&HostStats>) -> Option<u64> {
    s?.samples.last().map(|x| x.seq)
}

/// `toFixed(1)` of a positive value: a tie rounds up (Rust's `{:.1}` rounds
/// it to even, so 41.25 would print 41.2).
pub(crate) fn fixed1(v: f64) -> String {
    let tenths = round(v * 10.0) as u64;
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// JS `Math.round` (halves up).
pub(crate) fn round(v: f64) -> f64 {
    (v + 0.5).floor()
}

/// Binary units, short: 512B, 3.4K, 41.2G, 1.0T.
pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "K", "M", "G", "T", "P"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        return format!("{}B", round(v));
    }
    let num = if v >= 100.0 {
        round(v).to_string()
    } else {
        fixed1(v)
    };
    format!("{num}{}", UNITS[i])
}

/// Bytes per second: 0 B/s, 12.3 MB/s (decimal, like network tools).
pub fn format_rate(n: u64) -> String {
    const UNITS: [&str; 4] = ["B/s", "KB/s", "MB/s", "GB/s"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    let num = if i == 0 || v >= 100.0 {
        round(v).to_string()
    } else {
        fixed1(v)
    };
    format!("{num} {}", UNITS[i])
}

/// Permille → "62%".
pub fn format_permille(p: u32) -> String {
    format!("{}%", round(f64::from(p) / 10.0))
}

/// 93784 → "1d 2h", 7260 → "2h 1m", 300 → "5m".
pub fn format_uptime(secs: u64) -> String {
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3600;
    let m = (secs % 3600) / 60;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// Something about to run out, worst first, for the indicator:
/// "mem 93%", "disk / 95%".
pub fn warnings(s: &HostStats) -> Vec<String> {
    let mut out: Vec<(f64, String)> = Vec::new();
    if let Some(latest) = s.samples.last()
        && s.mem_total > 0
    {
        let frac = latest.mem_used as f64 / s.mem_total as f64;
        if frac >= WARN_FRACTION {
            out.push((frac, format!("mem {}%", round(frac * 100.0))));
        }
    }
    for d in &s.disks {
        if d.total == 0 {
            continue;
        }
        let frac = 1.0 - d.available as f64 / d.total as f64;
        if frac >= WARN_FRACTION {
            out.push((frac, format!("disk {} {}%", d.mount, round(frac * 100.0))));
        }
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().map(|(_, t)| t).collect()
}

/// What one worktree's processes use (or the host's other processes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageGroup {
    /// None: processes in no pane.
    pub worktree: Option<WorktreeId>,
    /// Permille of one core, summed.
    pub cpu: u64,
    pub mem: u64,
    /// Panes with processes here, busiest first.
    pub panes: Vec<PaneId>,
    /// Busiest first.
    pub processes: Vec<ProcessUsage>,
}

impl UsageGroup {
    fn new(worktree: Option<WorktreeId>) -> Self {
        Self {
            worktree,
            cpu: 0,
            mem: 0,
            panes: Vec::new(),
            processes: Vec::new(),
        }
    }
}

/// Processes by worktree, busiest first, then everything in no worktree
/// (other processes, and the rare pane without one) as the last group.
pub fn group_by_worktree(processes: &[ProcessUsage]) -> Vec<UsageGroup> {
    let mut order: Vec<WorktreeId> = Vec::new();
    let mut groups: HashMap<WorktreeId, UsageGroup> = HashMap::new();
    let mut other = UsageGroup::new(None);
    let mut pane_cpu: HashMap<PaneId, u64> = HashMap::new();
    for p in processes {
        let g = match &p.worktree {
            Some(w) => groups.entry(w.clone()).or_insert_with(|| {
                order.push(w.clone());
                UsageGroup::new(Some(w.clone()))
            }),
            None => &mut other,
        };
        g.cpu += u64::from(p.cpu);
        g.mem += p.mem;
        g.processes.push(p.clone());
        if let Some(pane) = p.pane
            && g.worktree.is_some()
        {
            if !g.panes.contains(&pane) {
                g.panes.push(pane);
            }
            *pane_cpu.entry(pane).or_default() += u64::from(p.cpu);
        }
    }
    let busiest = |a: &ProcessUsage, b: &ProcessUsage| b.cpu.cmp(&a.cpu).then(b.mem.cmp(&a.mem));
    let mut out: Vec<UsageGroup> = order
        .into_iter()
        .filter_map(|w| groups.remove(&w))
        .collect();
    // Stable sorts, as in the TS.
    out.sort_by(|a, b| b.cpu.cmp(&a.cpu).then(b.mem.cmp(&a.mem)));
    for g in &mut out {
        g.processes.sort_by(busiest);
        g.panes
            .sort_by_key(|p| std::cmp::Reverse(pane_cpu.get(p).copied().unwrap_or(0)));
    }
    other.processes.sort_by(busiest);
    if !other.processes.is_empty() {
        out.push(other);
    }
    out
}

#[cfg(test)]
mod tests {
    use civet_proto::{DiskSpace, StatsSample};

    use super::*;

    const GIB: u64 = 1 << 30;

    fn sample(seq: u64) -> StatsSample {
        StatsSample {
            seq,
            at_ms: seq * 2000,
            cpu: 100,
            mem_used: 10 * GIB,
            swap_used: 0,
            net_rx: 0,
            net_tx: 0,
            disk_read: 0,
            disk_write: 0,
            gpus: vec![],
        }
    }

    fn stats(seqs: &[u64]) -> HostStats {
        HostStats {
            interval_ms: 2000,
            samples: seqs.iter().map(|&s| sample(s)).collect(),
            cores: vec![],
            mem_total: 64 * GIB,
            swap_total: 0,
            load: [0, 0, 0],
            uptime_secs: 0,
            disks: vec![],
            gpus: vec![],
            processes: vec![],
        }
    }

    fn seqs(s: &HostStats) -> Vec<u64> {
        s.samples.iter().map(|x| x.seq).collect()
    }

    #[test]
    fn appends_samples_that_follow_on() {
        let m = merge_stats(Some(&stats(&[1, 2, 3])), stats(&[4, 5]));
        assert_eq!(seqs(&m), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn keeps_the_history_when_a_poll_brings_nothing_new() {
        let mut next = stats(&[]);
        next.cores = vec![500];
        let m = merge_stats(Some(&stats(&[1, 2])), next);
        assert_eq!(seqs(&m), [1, 2]);
        assert_eq!(m.cores, [500]);
    }

    #[test]
    fn starts_over_after_a_gap_or_a_daemon_restart() {
        assert_eq!(
            seqs(&merge_stats(Some(&stats(&[1, 2])), stats(&[7, 8, 9]))),
            [7, 8, 9]
        );
        assert_eq!(
            seqs(&merge_stats(Some(&stats(&[400, 401])), stats(&[0, 1]))),
            [0, 1]
        );
        assert_eq!(seqs(&merge_stats(None, stats(&[3]))), [3]);
    }

    #[test]
    fn caps_the_history() {
        let many: Vec<u64> = (0..MAX_SAMPLES as u64).collect();
        let n = MAX_SAMPLES as u64;
        let m = merge_stats(Some(&stats(&many)), stats(&[n, n + 1]));
        assert_eq!(m.samples.len(), MAX_SAMPLES);
        assert_eq!(newest_seq(Some(&m)), Some(n + 1));
        assert_eq!(newest_seq(None), None);
    }

    #[test]
    fn formats_bytes_rates_percentages_and_uptime() {
        assert_eq!(format_bytes(512), "512B");
        assert_eq!(format_bytes(41 * GIB + GIB / 4), "41.3G");
        assert_eq!(format_bytes(512 * GIB), "512G");
        assert_eq!(format_bytes(1024 * GIB), "1.0T");
        assert_eq!(format_rate(0), "0 B/s");
        assert_eq!(format_rate(12_340_000), "12.3 MB/s");
        assert_eq!(format_rate(250_000), "250 KB/s");
        assert_eq!(format_permille(625), "63%");
        assert_eq!(format_uptime(93_784), "1d 2h");
        assert_eq!(format_uptime(7_260), "2h 1m");
        assert_eq!(format_uptime(300), "5m");
    }

    #[test]
    fn flags_full_memory_and_disks_worst_first() {
        let mut s = stats(&[1]);
        s.disks = vec![
            DiskSpace {
                mount: "/".into(),
                total: 100,
                available: 30,
            },
            DiskSpace {
                mount: "/data".into(),
                total: 100,
                available: 4,
            },
        ];
        s.samples[0].mem_used = (0.92 * (64 * GIB) as f64) as u64;
        assert_eq!(warnings(&s), ["disk /data 96%", "mem 92%"]);
        assert!(warnings(&stats(&[1])).is_empty());
    }

    fn proc(pid: u32, cpu: u32, pane: Option<u64>, worktree: Option<&str>) -> ProcessUsage {
        ProcessUsage {
            pid,
            name: format!("p{pid}"),
            command: format!("p{pid}"),
            cpu,
            mem: 100,
            pane: pane.map(PaneId),
            worktree: worktree.map(|w| WorktreeId(w.into())),
        }
    }

    #[test]
    fn sums_by_worktree_busiest_first_other_processes_last() {
        let groups = group_by_worktree(&[
            proc(1, 50, Some(7), Some("/w/a")),
            proc(2, 3000, Some(7), Some("/w/a")),
            proc(3, 400, Some(9), Some("/w/b")),
            proc(4, 10, Some(8), Some("/w/a")),
            proc(5, 900, None, None),
            proc(6, 1, None, None),
        ]);
        let summary: Vec<_> = groups
            .iter()
            .map(|g| (g.worktree.as_ref().map(|w| w.0.as_str()), g.cpu, g.mem))
            .collect();
        assert_eq!(
            summary,
            [
                (Some("/w/a"), 3060, 300),
                (Some("/w/b"), 400, 100),
                (None, 901, 200)
            ]
        );
        assert_eq!(groups[0].panes, [PaneId(7), PaneId(8)]);
        let pids: Vec<u32> = groups[0].processes.iter().map(|p| p.pid).collect();
        assert_eq!(pids, [2, 1, 4]);
        assert!(groups[2].panes.is_empty());
    }

    #[test]
    fn has_no_other_group_when_every_process_is_in_a_pane() {
        let groups = group_by_worktree(&[proc(1, 5, Some(1), Some("/w"))]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].worktree, Some(WorktreeId("/w".into())));
        assert!(group_by_worktree(&[]).is_empty());
    }
}
