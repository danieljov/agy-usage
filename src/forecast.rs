use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::model::{Sample, lookback, window_length};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Collecting,
    WillRunOut,
    Tight,
    OnTrack,
    Disabled,
}

impl Status {
    pub fn label(&self) -> &'static str {
        match self {
            Status::Collecting => "⏳ collecting",
            Status::WillRunOut => "❌ will run out",
            Status::Tight => "⚠  tight",
            Status::OnTrack => "✅ on track",
            Status::Disabled => "🚫 disabled",
        }
    }

    pub fn label_with_time(&self, empty_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
        match self {
            Status::WillRunOut => {
                if let Some(t) = empty_at {
                    let diff = (t - now).num_seconds();
                    if diff <= 0 {
                        "❌ now".to_string()
                    } else if diff < 60 {
                        "❌ in <1m".to_string()
                    } else if diff < 3600 {
                        format!("❌ in {}m", diff / 60)
                    } else if diff < 86400 {
                        let h = diff / 3600;
                        let m = (diff % 3600) / 60;
                        if m > 0 {
                            format!("❌ in {}h {}m", h, m)
                        } else {
                            format!("❌ in {}h", h)
                        }
                    } else {
                        let d = diff / 86400;
                        let h = (diff % 86400) / 3600;
                        if h > 0 {
                            format!("❌ in {}d {}h", d, h)
                        } else {
                            format!("❌ in {}d", d)
                        }
                    }
                } else {
                    self.label().to_string()
                }
            }
            Status::Disabled => "🚫 disabled".to_string(),
            s => s.label().to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prognosis {
    pub remaining_now: f64,
    pub reset_time: Option<DateTime<Utc>>,
    pub last_sample: DateTime<Utc>,
    pub budget_now: Option<f64>,
    pub rate_per_h: Option<f64>,
    pub safe_rate_per_h: Option<f64>,
    pub at_reset: Option<f64>,
    pub empty_at: Option<DateTime<Utc>>,
    pub status: Status,
}

impl Prognosis {
    pub fn status_label(&self, now: DateTime<Utc>) -> String {
        self.status.label_with_time(self.empty_at, now)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BucketReport {
    pub group: String,
    pub bucket_id: String,
    pub window: String,
    /// Per-bucket samples sorted by timestamp, with refunded in-window reservation
    /// hold dips lifted to each window's non-increasing upper envelope for display.
    pub history: Vec<Sample>,
    /// Samples in the active quota window, smoothed to the same non-increasing
    /// upper envelope as [`Self::history`].
    pub current: Vec<Sample>,
    pub window_start: Option<DateTime<Utc>>,
    pub boundaries: Vec<DateTime<Utc>>,
    pub prognosis: Prognosis,
}

impl BucketReport {
    /// Whether another report in `reports` shares the exact same `(group, window)`.
    pub fn has_collision(&self, reports: &[BucketReport]) -> bool {
        reports
            .iter()
            .filter(|r| r.group == self.group && r.window == self.window)
            .count()
            > 1
    }

    /// Display label for chart titles and the HTML table (`"{group} · {window}"`,
    /// or `"{group} · {window} ({bucket_id})"` when `(group, window)` collides).
    pub fn label(&self, reports: &[BucketReport]) -> String {
        let win = crate::model::format_window(&self.window);
        if self.has_collision(reports) {
            format!("{} · {} ({})", self.group, win, self.bucket_id)
        } else {
            format!("{} · {}", self.group, win)
        }
    }

    /// Group cell text for the TUI table (`"{group}"`, or `"{group} ({bucket_id})"`
    /// when `(group, window)` collides).
    pub fn group_label(&self, reports: &[BucketReport]) -> String {
        if self.has_collision(reports) {
            format!("{} ({})", self.group, self.bucket_id)
        } else {
            self.group.clone()
        }
    }
}

fn normalized_start_remaining(current: &[Sample]) -> f64 {
    current
        .first()
        .map(|s| {
            if !s.remaining.is_finite() || s.remaining >= 0.995 {
                1.0
            } else {
                s.remaining.clamp(0.0, 1.0)
            }
        })
        .unwrap_or(1.0)
}

/// Returns the starting remaining fraction (`0.0..=1.0`) for the `Budget` reference line
/// of `rep`. Standard windows start at `1.0` (`100%`); shortened windows anchored at a
/// mid-window refill start at the refilled level (normalized to `1.0` when `>= 0.995`).
pub fn budget_start_remaining(rep: &BucketReport) -> f64 {
    let Some(ws) = rep.window_start else {
        return 1.0;
    };
    let is_shortened_refill = rep
        .prognosis
        .reset_time
        .zip(window_length(&rep.window))
        .is_some_and(|(rt, dur)| ws > rt - dur);
    if is_shortened_refill {
        normalized_start_remaining(&rep.current)
    } else {
        1.0
    }
}

/// Lifts transient in-window reservation hold dips to the tightest non-increasing
/// upper envelope supported by later samples in the same reset window.
///
/// Within a single quota window, settled remaining quota cannot genuinely increase;
/// a higher reading at `j > i` proves earlier readings in `i..j` were depressed by an
/// in-flight hold that later refunded. Disabled samples and the window's final sample
/// are never modified.
fn smooth_window_holds(window_samples: &mut [Sample]) {
    if window_samples.len() < 2 {
        return;
    }
    for i in (0..window_samples.len() - 1).rev() {
        if !window_samples[i].disabled
            && !window_samples[i + 1].disabled
            && window_samples[i].remaining < window_samples[i + 1].remaining
        {
            window_samples[i].remaining = window_samples[i + 1].remaining;
        }
    }
}

pub fn window_boundaries(samples: &[Sample]) -> Vec<usize> {
    let mut boundaries = Vec::new();
    for i in 1..samples.len() {
        let prev = &samples[i - 1];
        let curr = &samples[i];
        let quota_increased = curr.remaining > prev.remaining + 0.005;
        let large_quota_jump = curr.remaining > prev.remaining + 0.10;
        let reset_moved = match (curr.reset_time, prev.reset_time) {
            (Some(c), Some(p)) => c > p + Duration::seconds(60),
            _ => false,
        };
        let reset_cleared = prev.reset_time.is_some() && curr.reset_time.is_none();
        let reset_expired = match prev.reset_time {
            Some(p) => p <= curr.ts,
            None => false,
        };
        let disabled_changed = prev.disabled != curr.disabled;
        let both_untouched_full =
            prev.remaining >= 0.995 && curr.remaining >= 0.995 && !prev.disabled && !curr.disabled;
        if disabled_changed
            || (!both_untouched_full
                && (((reset_moved || reset_cleared) && (reset_expired || quota_increased))
                    || large_quota_jump))
        {
            boundaries.push(i);
        }
    }
    boundaries
}

pub fn prognose(current: &[Sample], tight: f64) -> Prognosis {
    let last = current.last().expect("current samples must not be empty");
    let t0 = last.ts;
    let r0 = last.remaining;
    if last.disabled {
        return Prognosis {
            remaining_now: r0,
            reset_time: last.reset_time,
            last_sample: t0,
            budget_now: None,
            rate_per_h: None,
            safe_rate_per_h: None,
            at_reset: None,
            empty_at: None,
            status: Status::Disabled,
        };
    }

    let end = match last.reset_time {
        Some(rt) => rt,
        None => {
            let all_untouched_full = r0 >= 0.995
                && current
                    .iter()
                    .all(|s| !s.disabled && s.remaining >= 0.995 && r0 >= s.remaining - 1e-6);
            if all_untouched_full {
                let status = if r0 < tight {
                    Status::Tight
                } else {
                    Status::OnTrack
                };
                return Prognosis {
                    remaining_now: r0,
                    reset_time: None,
                    last_sample: t0,
                    budget_now: None,
                    rate_per_h: Some(0.0),
                    safe_rate_per_h: None,
                    at_reset: Some(r0),
                    empty_at: None,
                    status,
                };
            }
            let (status, empty_at) = if r0 <= 0.0 {
                (Status::WillRunOut, Some(t0))
            } else {
                (Status::Collecting, None)
            };
            return Prognosis {
                remaining_now: r0,
                reset_time: None,
                last_sample: t0,
                budget_now: None,
                rate_per_h: None,
                safe_rate_per_h: None,
                at_reset: None,
                empty_at,
                status,
            };
        }
    };
    let l_dur = window_length(&last.window);
    let lb_dur = lookback(&last.window);

    let hours_left = (end - t0).num_milliseconds() as f64 / 3_600_000.0;
    if hours_left <= 0.0 {
        return Prognosis {
            remaining_now: r0,
            reset_time: Some(end),
            last_sample: t0,
            budget_now: None,
            rate_per_h: None,
            safe_rate_per_h: None,
            at_reset: None,
            empty_at: None,
            status: Status::Collecting,
        };
    }

    let budget_now = l_dur.map(|dur| {
        let l_hours = dur.num_milliseconds() as f64 / 3_600_000.0;
        hours_left / l_hours
    });
    let safe_rate_per_h = Some(r0.max(0.0) / hours_left);

    let rate_samples: Vec<&Sample> = match lb_dur {
        Some(lb) => {
            let cutoff = t0 - lb;
            current.iter().filter(|s| s.ts >= cutoff).collect()
        }
        None => current.iter().collect(),
    };

    let has_min_data = rate_samples.len() >= 2
        && (rate_samples.last().unwrap().ts - rate_samples.first().unwrap().ts)
            >= Duration::minutes(15);

    if !has_min_data {
        let (status, empty_at) = if r0 <= 0.0 {
            (Status::WillRunOut, Some(t0))
        } else {
            (Status::Collecting, None)
        };
        return Prognosis {
            remaining_now: r0,
            reset_time: Some(end),
            last_sample: t0,
            budget_now,
            rate_per_h: None,
            safe_rate_per_h,
            at_reset: None,
            empty_at,
            status,
        };
    }

    let tau_hours = lb_dur
        .filter(|&lb| lb >= Duration::hours(6))
        .map(|lb| (lb.num_milliseconds() as f64 / 3_600_000.0) / 4.0)
        .filter(|&tau| tau > 0.0 && tau.is_finite());

    let t_end = rate_samples.iter().map(|s| s.ts).max().unwrap_or(t0);

    // Weighted least-squares slope with x = hours relative to t0.
    // Long windows (lookback >= 6h) use exponential recency decay w_i = exp(-(t_end - t_i) / tau)
    // with tau = lookback / 4; shorter/unknown windows use unweighted OLS (w_i = 1.0).
    let mut sum_w = 0.0;
    let mut sum_wx = 0.0;
    let mut sum_wy = 0.0;
    let points: Vec<(f64, f64, f64)> = rate_samples
        .iter()
        .map(|s| {
            let x = (s.ts - t0).num_milliseconds() as f64 / 3_600_000.0;
            let y = s.remaining;
            let w = match tau_hours {
                Some(tau) => {
                    let dt_hours =
                        ((t_end - s.ts).num_milliseconds() as f64 / 3_600_000.0).max(0.0);
                    (-dt_hours / tau).exp()
                }
                None => 1.0,
            };
            sum_w += w;
            sum_wx += w * x;
            sum_wy += w * y;
            (w, x, y)
        })
        .collect();

    let slope = if sum_w > 0.0 && sum_w.is_finite() {
        let mean_x = sum_wx / sum_w;
        let mean_y = sum_wy / sum_w;
        let mut numerator = 0.0;
        let mut denominator = 0.0;
        for (w, x, y) in points {
            let dx = x - mean_x;
            let dy = y - mean_y;
            numerator += w * dx * dy;
            denominator += w * dx * dx;
        }
        if denominator > 0.0 && denominator.is_finite() && numerator.is_finite() {
            let s = numerator / denominator;
            if s.is_finite() { s } else { 0.0 }
        } else {
            0.0
        }
    } else {
        0.0
    };
    // Treat |slope| < 1e-6 (or non-finite) as zero slope to prevent floating-point noise artifacts
    let rate = if !slope.is_finite() || slope.abs() < 1e-6 {
        0.0
    } else {
        (-slope).max(0.0)
    };
    let rate_per_h = Some(rate);
    let at_reset_val = (r0 - rate * hours_left).max(0.0);
    let at_reset = Some(at_reset_val);

    let empty_at = if r0 <= 0.0 {
        Some(t0)
    } else if rate > 0.0 {
        let hours_to_empty = r0 / rate;
        if hours_to_empty < hours_left {
            let ms_f = (hours_to_empty * 3_600_000.0).round();
            if ms_f.is_finite() && ms_f >= 0.0 && ms_f <= i64::MAX as f64 {
                let ms = ms_f as i64;
                Duration::try_milliseconds(ms)
                    .and_then(|dur| t0.checked_add_signed(dur))
                    .filter(|&empty_time| empty_time < end)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let status = if empty_at.is_some() {
        Status::WillRunOut
    } else if at_reset_val < tight {
        Status::Tight
    } else {
        Status::OnTrack
    };

    Prognosis {
        remaining_now: r0,
        reset_time: Some(end),
        last_sample: t0,
        budget_now,
        rate_per_h,
        safe_rate_per_h,
        at_reset,
        empty_at,
        status,
    }
}

/// Slack loaded before the display cutoff: the longest known quota window (weekly,
/// 7 days) plus one day for collection gaps and clock skew.
const ANALYSIS_MARGIN_DAYS: i64 = 8;

/// Oldest sample timestamp to load for analyzing and displaying `history_days` of
/// history. Use with [`analyze_since`].
pub fn analysis_cutoff(now: DateTime<Utc>, history_days: u32) -> DateTime<Utc> {
    Duration::try_days(i64::from(history_days) + ANALYSIS_MARGIN_DAYS)
        .and_then(|d| now.checked_sub_signed(d))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// Whether samples loaded from [`analysis_cutoff`] onwards can be analyzed with
/// [`analyze_since`]. Buckets whose window length is unknown (see [`window_length`])
/// have no bounded lookback, so their prognosis may depend on arbitrarily old samples
/// and the full history must be analyzed instead.
///
/// Only the loaded samples are inspected: a bucket of any window type with no samples
/// since the cutoff is no longer reported by agy and is omitted like any stale bucket,
/// rather than forcing every later run to load the full retention window.
pub fn supports_bounded_analysis(samples: &[Sample]) -> bool {
    samples.iter().all(|s| window_length(&s.window).is_some())
}

/// Analyzes the samples needed to display history since `cutoff` (see
/// [`analysis_cutoff`]) and reports only buckets that are current within it.
///
/// `samples` must contain every sample since `cutoff`. If any of them belongs to a
/// window of unknown length (see [`supports_bounded_analysis`]), it must contain the
/// full history instead, because such a prognosis can depend on arbitrarily old
/// samples.
///
/// A bucket with a known window is reported when its newest sample is at least one
/// rate lookback (see [`lookback`]) after `cutoff`. Its prognosis, window start, and
/// history after `cutoff` then match [`analyze`] on the full history (`current` may be
/// cut at `cutoff`). A bucket with an unknown window is reported when its newest sample
/// is at or after `cutoff`. Other buckets are stale and omitted, whether or not older
/// samples were passed in.
pub fn analyze_since(samples: Vec<Sample>, cutoff: DateTime<Utc>, tight: f64) -> Vec<BucketReport> {
    let mut reports = analyze_owned(samples, tight);
    reports.retain(|r| {
        let Some(newest) = r.history.last().map(|s| s.ts) else {
            return false;
        };
        let earliest_input = match lookback(&r.window) {
            Some(lb) => newest.checked_sub_signed(lb),
            None => Some(newest),
        };
        earliest_input.is_some_and(|start| start >= cutoff)
    });
    reports
}

/// Extracts the lowercase quota-family stem from `bucket_id` relative to `window`
/// (e.g. `("gemini-5h", "5h") -> Some("gemini")`, `("gemini-argon-weekly", "weekly") -> Some("gemini-argon")`,
/// `("c-24h-exhausted", "24h") -> Some("c")`). Returns `None` when `bucket_id` does not
/// carry `window` as a delimited token or has no non-empty family prefix, preventing
/// unrelated families in the same group from orphaning one another.
fn bucket_family(bucket_id: &str, window: &str) -> Option<String> {
    if bucket_id.is_empty() || window.is_empty() {
        return None;
    }
    let id_lower = bucket_id.to_ascii_lowercase();
    let win_lower = window.to_ascii_lowercase();
    let bytes = id_lower.as_bytes();

    for (idx, _) in id_lower.rmatch_indices(&win_lower) {
        if idx < 2 {
            continue;
        }
        let prev = bytes[idx - 1];
        if prev != b'-' && prev != b'_' {
            continue;
        }
        let after = idx + win_lower.len();
        if after == bytes.len() || bytes[after] == b'-' || bytes[after] == b'_' {
            let prefix = &id_lower[..idx - 1];
            if !prefix.is_empty() {
                return Some(prefix.to_string());
            }
        }
    }
    None
}

/// Analyzes borrowed samples. Clones every sample; prefer [`analyze_owned`] when the
/// caller does not need to keep `samples`.
pub fn analyze(samples: &[Sample], tight: f64) -> Vec<BucketReport> {
    analyze_owned(samples.to_vec(), tight)
}

/// Analyzes samples, moving them into the per-bucket histories without cloning.
pub fn analyze_owned(samples: Vec<Sample>, tight: f64) -> Vec<BucketReport> {
    if samples.is_empty() {
        return Vec::new();
    }

    let latest_ts = samples.iter().map(|s| s.ts).max().unwrap();
    let mut group_order = Vec::new();

    // Groups in latest ts batch in order of appearance
    for s in samples.iter().filter(|s| s.ts == latest_ts) {
        if !group_order.contains(&s.group) {
            group_order.push(s.group.clone());
        }
    }

    // Older groups
    for s in &samples {
        if !group_order.contains(&s.group) {
            group_order.push(s.group.clone());
        }
    }

    // Track the longest enabled exhausted window per (group, family) in the latest batch
    // (used to detect shorter-window siblings of the same quota family that stopped being
    // reported because a longer-window limit was reached).
    let mut exhausted_max_window: Vec<(String, String, Duration)> = Vec::new();
    for s in samples.iter().filter(|s| s.ts == latest_ts) {
        if !s.disabled
            && s.remaining <= 0.005
            && let Some(dur) = window_length(&s.window)
            && let Some(family) = bucket_family(&s.bucket_id, &s.window)
        {
            if let Some((_, _, max_dur)) = exhausted_max_window
                .iter_mut()
                .find(|(g, f, _)| *g == s.group && *f == family)
            {
                if dur > *max_dur {
                    *max_dur = dur;
                }
            } else {
                exhausted_max_window.push((s.group.clone(), family, dur));
            }
        }
    }

    // Group samples by (group, bucket_id). There are only a handful of buckets, so a
    // linear scan over borrowed keys avoids allocating a lookup key per sample.
    let mut by_bucket: Vec<((String, String), Vec<Sample>)> = Vec::new();
    for s in samples {
        match by_bucket
            .iter_mut()
            .find(|((g, b), _)| *g == s.group && *b == s.bucket_id)
        {
            Some((_, history)) => history.push(s),
            None => by_bucket.push(((s.group.clone(), s.bucket_id.clone()), vec![s])),
        }
    }
    // Deterministic (group, bucket_id) order, as the previous BTreeMap gave; the
    // final report sort below fully determines the output order regardless.
    by_bucket.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut reports = Vec::new();

    for ((group, bucket_id), mut history) in by_bucket {
        history.sort_by_key(|s| s.ts);
        let boundary_indices = window_boundaries(&history);
        let boundaries: Vec<DateTime<Utc>> =
            boundary_indices.iter().map(|&i| history[i].ts).collect();

        let last_boundary = boundary_indices.last().copied().unwrap_or(0);
        let candidate = &history[last_boundary..];
        let last = history.last().unwrap();

        let l_dur = window_length(&last.window);
        // Detect if an enabled shorter-window bucket was skipped in collection because
        // an enabled longer-window sibling of the same quota family was exhausted.
        let is_orphaned_by_longer_limit = !last.disabled
            && last.ts < latest_ts
            && l_dur.is_some_and(|dur| {
                bucket_family(&bucket_id, &last.window).is_some_and(|family| {
                    exhausted_max_window
                        .iter()
                        .find(|(g, f, _)| *g == group && *f == family)
                        .is_some_and(|(_, _, max_dur)| *max_dur > dur)
                })
            });

        let nominal_window_start = if last.disabled || is_orphaned_by_longer_limit {
            None
        } else {
            last.reset_time.and_then(|rt| l_dur.map(|dur| rt - dur))
        };

        // Detect a mid-window server refill: a boundary inside the same `reset_time` window
        // (within 60s jitter) where quota jumped sharply before reset. Anchor `window_start`
        // at the refill timestamp so `Window` view, `Budget`, and `budget_now` track the
        // active post-refill quota cleanly while `7d`/`30d`/`All` keep earlier history.
        let is_mid_window_refill = last_boundary > 0
            && !last.disabled
            && !is_orphaned_by_longer_limit
            && match (nominal_window_start, last.reset_time) {
                (Some(nws), Some(rt)) => {
                    let prev = &history[last_boundary - 1];
                    let curr = &history[last_boundary];
                    !prev.disabled
                        && !curr.disabled
                        && curr.ts > nws
                        && curr.ts < rt
                        && curr.remaining > prev.remaining + 0.10
                        && prev
                            .reset_time
                            .is_some_and(|prt| (rt - prt).abs() <= Duration::seconds(60))
                }
                _ => false,
            };

        let window_start = if is_mid_window_refill {
            Some(history[last_boundary].ts)
        } else {
            nominal_window_start
        };

        let mut current: Vec<Sample> = if let Some(ws) = window_start {
            candidate.iter().filter(|s| s.ts >= ws).cloned().collect()
        } else {
            candidate.to_vec()
        };

        // Untouched 100% buckets either omit `reset_time` until the first token is spent
        // (leaving `window_start` as `None` with an unbounded `candidate`) or slide
        // `reset_time` forward on each poll (leaving `window_start` at `last.ts` with
        // < 15m in `current`). Normalize both to the trailing `>= 0.995` plateau bounded
        // to one window length so status evaluates cleanly and `analyze` / `analyze_since`
        // stay strictly equivalent.
        if !last.disabled && !is_orphaned_by_longer_limit {
            let plateau_cutoff = l_dur.and_then(|dur| last.ts.checked_sub_signed(dur));
            if last.reset_time.is_none() {
                if let Some(cutoff_ts) = plateau_cutoff {
                    current.retain(|s| s.ts >= cutoff_ts);
                }
                if last.remaining >= 0.995 {
                    let plateau_start = candidate
                        .iter()
                        .rposition(|s| {
                            s.disabled
                                || s.remaining < 0.995
                                || plateau_cutoff.is_some_and(|c| s.ts < c)
                        })
                        .map_or(0, |idx| idx + 1);
                    let plateau = &candidate[plateau_start..];
                    let plateau_not_declining =
                        plateau.iter().all(|s| last.remaining >= s.remaining - 1e-6);
                    if plateau_not_declining {
                        current = plateau.to_vec();
                    }
                }
            } else if last.remaining >= 0.995 {
                let current_span_sufficient = current.len() >= 2
                    && (current.last().unwrap().ts - current.first().unwrap().ts)
                        >= Duration::minutes(15);
                let all_plateau_high = current.iter().all(|s| !s.disabled && s.remaining >= 0.995);
                let not_declining_in_current =
                    current.iter().all(|s| last.remaining >= s.remaining - 1e-6);
                if !current_span_sufficient && all_plateau_high && not_declining_in_current {
                    let plateau_start = candidate
                        .iter()
                        .rposition(|s| {
                            s.disabled
                                || s.remaining < 0.995
                                || plateau_cutoff.is_some_and(|c| s.ts < c)
                        })
                        .map_or(0, |idx| idx + 1);
                    let plateau = &candidate[plateau_start..];
                    let plateau_not_declining =
                        plateau.iter().all(|s| last.remaining >= s.remaining - 1e-6);
                    if plateau_not_declining && plateau.len() > current.len() {
                        current = plateau.to_vec();
                    }
                }
            }
        }

        if current.is_empty() {
            current.push(last.clone());
        }

        let mut prognosis = if is_orphaned_by_longer_limit {
            let mut orphaned_last = last.clone();
            orphaned_last.disabled = true;
            orphaned_last.ts = latest_ts;
            orphaned_last.reset_time = None;
            prognose(&[orphaned_last], tight)
        } else {
            prognose(&current, tight)
        };

        let window = last.window.clone();
        let mut seg_start = 0;
        for &seg_end in boundary_indices
            .iter()
            .chain(std::iter::once(&history.len()))
        {
            smooth_window_holds(&mut history[seg_start..seg_end]);
            seg_start = seg_end;
        }
        smooth_window_holds(&mut current);

        if is_mid_window_refill && let (Some(ws), Some(rt)) = (window_start, prognosis.reset_time) {
            let span_ms = (rt - ws).num_milliseconds() as f64;
            let left_ms = (rt - prognosis.last_sample).num_milliseconds() as f64;
            if span_ms > 0.0 && left_ms > 0.0 {
                let start_rem = normalized_start_remaining(&current);
                prognosis.budget_now = Some((start_rem * (left_ms / span_ms)).clamp(0.0, 1.0));
            }
        }

        reports.push(BucketReport {
            group,
            bucket_id,
            window,
            history,
            current,
            window_start,
            boundaries,
            prognosis,
        });
    }

    // Sort reports by group order, then within group by window length (longest to shortest,
    // unknown last), then alphabetical by (window, bucket_id).
    reports.sort_by(|a, b| {
        let g_idx_a = group_order
            .iter()
            .position(|g| g == &a.group)
            .unwrap_or(usize::MAX);
        let g_idx_b = group_order
            .iter()
            .position(|g| g == &b.group)
            .unwrap_or(usize::MAX);
        if g_idx_a != g_idx_b {
            return g_idx_a.cmp(&g_idx_b);
        }

        match (window_length(&a.window), window_length(&b.window)) {
            (Some(la), Some(lb)) if la != lb => return lb.cmp(&la),
            (Some(_), None) => return std::cmp::Ordering::Less,
            (None, Some(_)) => return std::cmp::Ordering::Greater,
            _ => {}
        }

        (&a.window, &a.bucket_id).cmp(&(&b.window, &b.bucket_id))
    });

    reports
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone, Utc};

    fn base_time() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 11, 12, 0, 0).unwrap()
    }

    fn s(min_offset: i64, remaining: f64, reset: Option<DateTime<Utc>>) -> Sample {
        let ts = base_time() + Duration::minutes(min_offset);
        let reset_time = reset.or_else(|| Some(base_time() + Duration::hours(5)));
        Sample {
            ts,
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-5h".to_string(),
            window: "5h".to_string(),
            remaining,
            reset_time,
            disabled: false,
        }
    }

    #[test]
    fn constant_burn_on_track() {
        let samples = vec![
            s(0, 0.90, None),
            s(15, 0.8875, None),
            s(30, 0.875, None),
            s(45, 0.8625, None),
            s(60, 0.85, None),
        ];
        let p = prognose(&samples, 0.10);
        assert!((p.rate_per_h.unwrap() - 0.05).abs() < 1e-5);
        assert!((p.budget_now.unwrap() - 0.8).abs() < 1e-5);
        assert!((p.safe_rate_per_h.unwrap() - 0.2125).abs() < 1e-5);
        assert!((p.at_reset.unwrap() - 0.65).abs() < 1e-5);
        assert_eq!(p.empty_at, None);
        assert_eq!(p.status, Status::OnTrack);
    }

    #[test]
    fn runs_out_before_reset() {
        let samples = vec![
            s(0, 0.50, None),
            s(15, 0.45, None),
            s(30, 0.40, None),
            s(45, 0.35, None),
            s(60, 0.30, None),
        ];
        let p = prognose(&samples, 0.10);
        assert!((p.rate_per_h.unwrap() - 0.2).abs() < 1e-5);
        assert!((p.at_reset.unwrap() - 0.0).abs() < 1e-5);
        assert_eq!(p.status, Status::WillRunOut);
        let expected_empty = base_time() + Duration::minutes(60) + Duration::minutes(90);
        assert_eq!(p.empty_at, Some(expected_empty));
    }

    #[test]
    fn tight_boundary() {
        let samples_on_track = vec![s(0, 0.50 + 0.09975, None), s(60, 0.50, None)];
        let p_track = prognose(&samples_on_track, 0.10);
        assert!((p_track.at_reset.unwrap() - 0.101).abs() < 1e-4);
        assert_eq!(p_track.status, Status::OnTrack);

        let samples_tight = vec![s(0, 0.50 + 0.10025, None), s(60, 0.50, None)];
        let p_tight = prognose(&samples_tight, 0.10);
        assert!((p_tight.at_reset.unwrap() - 0.099).abs() < 1e-4);
        assert_eq!(p_tight.status, Status::Tight);
    }

    #[test]
    fn disabled_bucket_prognosis() {
        let sample = Sample {
            ts: base_time(),
            group: "Claude and GPT models".to_string(),
            bucket_id: "3p-5h".to_string(),
            window: "5h".to_string(),
            remaining: 1.0,
            reset_time: None,
            disabled: true,
        };
        let p = prognose(&[sample], 0.10);
        assert_eq!(p.status, Status::Disabled);
        assert_eq!(p.status.label(), "🚫 disabled");
        assert_eq!(p.budget_now, None);
        assert_eq!(p.rate_per_h, None);
        assert_eq!(p.safe_rate_per_h, None);
        assert_eq!(p.at_reset, None);
        assert_eq!(p.empty_at, None);
        assert_eq!(p.reset_time, None);
    }

    #[test]
    fn analyze_explicit_disabled_bucket() {
        let t1 = base_time();
        let reset_w = t1 + Duration::days(4);
        let samples = vec![
            Sample {
                ts: t1,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.0,
                reset_time: Some(reset_w),
                disabled: false,
            },
            Sample {
                ts: t1,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-5h".to_string(),
                window: "5h".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: true,
            },
        ];
        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].bucket_id, "3p-weekly");
        assert_eq!(reports[0].prognosis.status, Status::WillRunOut);

        assert_eq!(reports[1].bucket_id, "3p-5h");
        assert_eq!(reports[1].prognosis.status, Status::Disabled);
        assert_eq!(reports[1].window_start, None);
        assert_eq!(reports[1].prognosis.reset_time, None);
    }

    #[test]
    fn analyze_orphaned_5h_when_weekly_limit_exhausted() {
        let t_old = base_time() - Duration::hours(8);
        let t_latest = base_time();
        let reset_w = t_latest + Duration::days(4);
        let reset_5h_old = t_old + Duration::hours(5);

        let samples = vec![
            Sample {
                ts: t_old,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-5h".to_string(),
                window: "5h".to_string(),
                remaining: 0.83,
                reset_time: Some(reset_5h_old),
                disabled: false,
            },
            Sample {
                ts: t_latest,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.0,
                reset_time: Some(reset_w),
                disabled: false,
            },
        ];
        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 2);
        let rep_5h = reports.iter().find(|r| r.bucket_id == "3p-5h").unwrap();
        assert_eq!(rep_5h.prognosis.status, Status::Disabled);
        assert_eq!(rep_5h.window_start, None);
        assert_eq!(rep_5h.prognosis.last_sample, t_latest);
    }

    #[test]
    fn analyze_pro_fixture_and_exhausted_argon_does_not_orphan_gemini_5h() {
        let pro_json = include_str!("../tests/fixtures/usage_pro.json");
        let t1 = Utc.with_ymd_and_hms(2026, 10, 28, 22, 35, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 10, 28, 23, 35, 0).unwrap();
        let mut s1 = crate::source::parse_usage(pro_json, t1).unwrap();
        let mut s2 = crate::source::parse_usage(pro_json, t2).unwrap();

        // Exhaust Argon weekly in latest poll and drop gemini-5h from latest poll:
        // because Argon is in "Gemini 4 Argon" and gemini-weekly is still > 0.005,
        // gemini-5h must NOT be marked Disabled/orphaned.
        s2.retain(|s| s.bucket_id != "gemini-5h");
        for s in &mut s2 {
            if s.bucket_id == "gemini-argon-wtu-weekly" {
                s.remaining = 0.0;
            }
        }
        s1.extend(s2);

        let reports = analyze(&s1, 0.10);
        assert_eq!(reports.len(), 5);
        assert_eq!(reports[4].group, "Gemini 4 Argon");
        assert_eq!(reports[4].bucket_id, "gemini-argon-wtu-weekly");
        assert_eq!(reports[4].prognosis.status, Status::WillRunOut);

        let gemini_5h = reports.iter().find(|r| r.bucket_id == "gemini-5h").unwrap();
        assert_ne!(
            gemini_5h.prognosis.status,
            Status::Disabled,
            "exhausted Argon weekly quota must not mark gemini-5h as disabled"
        );
    }

    #[test]
    fn label_and_group_label_disambiguate_only_on_exact_group_and_window_collision() {
        let t = base_time();
        let reset = Some(t + Duration::days(5));
        let samples = vec![
            Sample {
                ts: t,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.8,
                reset_time: reset,
                disabled: false,
            },
            Sample {
                ts: t,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-argon-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.9,
                reset_time: reset,
                disabled: false,
            },
            Sample {
                ts: t,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-5h".to_string(),
                window: "5h".to_string(),
                remaining: 0.95,
                reset_time: Some(t + Duration::hours(4)),
                disabled: false,
            },
            Sample {
                ts: t,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.7,
                reset_time: reset,
                disabled: false,
            },
        ];
        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 4);

        // Colliding (group, window) pair gets (bucket_id) suffix
        assert_eq!(
            reports[0].label(&reports),
            "Gemini Models · Weekly (gemini-argon-weekly)"
        );
        assert_eq!(
            reports[0].group_label(&reports),
            "Gemini Models (gemini-argon-weekly)"
        );
        assert_eq!(
            reports[1].label(&reports),
            "Gemini Models · Weekly (gemini-weekly)"
        );
        assert_eq!(
            reports[1].group_label(&reports),
            "Gemini Models (gemini-weekly)"
        );

        // Negative boundaries: different window in same group or same window in different group stay clean
        assert_eq!(reports[2].label(&reports), "Gemini Models · 5h");
        assert_eq!(reports[2].group_label(&reports), "Gemini Models");
        assert_eq!(reports[3].label(&reports), "Claude and GPT models · Weekly");
        assert_eq!(reports[3].group_label(&reports), "Claude and GPT models");
    }

    #[test]
    fn sorts_buckets_by_window_length_longest_to_shortest_with_unknown_last() {
        let t = base_time();
        let mk = |bucket_id: &str, window: &str| Sample {
            ts: t,
            group: "Gemini Models".to_string(),
            bucket_id: bucket_id.to_string(),
            window: window.to_string(),
            remaining: 0.8,
            reset_time: Some(t + Duration::days(7)),
            disabled: false,
        };
        let samples = vec![
            mk("b-unknown", "monthly"),
            mk("b-1h", "1h"),
            mk("b-5h", "5h"),
            mk("b-daily", "daily"),
            mk("b-weekly", "weekly"),
        ];
        let reports = analyze(&samples, 0.10);
        let ordered_windows: Vec<&str> = reports.iter().map(|r| r.window.as_str()).collect();
        assert_eq!(
            ordered_windows,
            vec!["weekly", "daily", "5h", "1h", "monthly"]
        );
    }

    #[test]
    fn windows_exceeding_7d_cap_require_full_history() {
        let t = base_time();
        for over_cap in ["8d", "2w", "169h"] {
            let sample = Sample {
                ts: t,
                group: "Gemini Models".to_string(),
                bucket_id: "g-long".to_string(),
                window: over_cap.to_string(),
                remaining: 0.8,
                reset_time: Some(t + Duration::days(14)),
                disabled: false,
            };
            assert!(
                !supports_bounded_analysis(&[sample]),
                "window {over_cap:?} exceeds 7d cap and must trigger full-history fallback"
            );
        }
    }

    #[test]
    fn near_zero_burn_rate_no_panic() {
        // Very small drop: 0.50 -> 0.4999999999999999 over 60 min
        let samples = vec![s(0, 0.50, None), s(60, 0.50 - 1e-15, None)];
        let p = prognose(&samples, 0.10);
        assert_eq!(p.empty_at, None);
        assert_eq!(p.status, Status::OnTrack);
    }

    #[test]
    fn idle_zero_rate() {
        let samples = vec![s(0, 0.70, None), s(30, 0.70, None), s(60, 0.70, None)];
        let p = prognose(&samples, 0.10);
        assert!((p.rate_per_h.unwrap() - 0.0).abs() < 1e-6);
        assert!((p.at_reset.unwrap() - 0.70).abs() < 1e-6);
        assert_eq!(p.status, Status::OnTrack);
    }

    #[test]
    fn single_sample_collecting() {
        let samples = vec![s(0, 0.80, None)];
        let p = prognose(&samples, 0.10);
        assert_eq!(p.status, Status::Collecting);
        assert_eq!(p.rate_per_h, None);
        assert!(p.budget_now.is_some());
    }

    #[test]
    fn short_span_collecting() {
        let samples = vec![s(0, 0.80, None), s(10, 0.79, None)];
        let p = prognose(&samples, 0.10);
        assert_eq!(p.status, Status::Collecting);
        assert_eq!(p.rate_per_h, None);
        assert!(p.budget_now.is_some());
    }

    #[test]
    fn lookback_ignores_old() {
        let samples = vec![
            s(0, 0.90, None),
            s(30, 0.60, None),
            s(60, 0.50, None),
            s(90, 0.50, None),
            s(120, 0.50, None),
        ];
        let p = prognose(&samples, 0.10);
        assert!((p.rate_per_h.unwrap() - 0.0).abs() < 1e-6);
    }

    #[test]
    fn quota_increase_is_boundary() {
        let samples = vec![s(0, 0.40, None), s(15, 0.38, None), s(30, 1.00, None)];
        let bounds = window_boundaries(&samples);
        assert_eq!(bounds, vec![2]);
    }

    #[test]
    fn mid_window_reconciliation_not_boundary_and_preserves_current() {
        let t0 = base_time();
        let reset_w = t0 + Duration::days(6);
        let mk_weekly = |min_offset: i64, remaining: f64| Sample {
            ts: t0 + Duration::minutes(min_offset),
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-weekly".to_string(),
            window: "weekly".to_string(),
            remaining,
            reset_time: Some(reset_w),
            disabled: false,
        };

        // Steady burn with mid-window backend quota reconciliations (+0.6%, +0.71%, +1.85%)
        // while reset_time remains identical.
        let samples = vec![
            mk_weekly(0, 0.9200),
            mk_weekly(60, 0.9071),
            mk_weekly(65, 0.9132), // +0.61% reconciliation
            mk_weekly(120, 0.8562),
            mk_weekly(125, 0.8619), // +0.57% reconciliation
            mk_weekly(150, 0.8458),
            mk_weekly(155, 0.8530), // +0.72% reconciliation
            mk_weekly(180, 0.8300),
            mk_weekly(185, 0.8485), // +1.85% reconciliation
            mk_weekly(240, 0.8200),
        ];

        assert!(window_boundaries(&samples).is_empty());

        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 1);
        assert!(reports[0].boundaries.is_empty());
        assert_eq!(reports[0].current.len(), samples.len());
        assert!(reports[0].prognosis.rate_per_h.unwrap() > 0.02);
    }

    #[test]
    fn early_reset_with_advanced_reset_time_is_boundary() {
        let reset_initial = base_time() + Duration::hours(5);
        let reset_advanced = reset_initial + Duration::minutes(38);
        let samples = vec![
            s(0, 0.98, Some(reset_initial)),
            s(15, 0.9698, Some(reset_initial)),
            // Early reset before reset_initial expires: remaining increases by +2.98%
            // and reset_time advances by >60s.
            s(20, 0.9996, Some(reset_advanced)),
            s(35, 0.9850, Some(reset_advanced)),
        ];
        let bounds = window_boundaries(&samples);
        assert_eq!(bounds, vec![2]);
    }

    #[test]
    fn large_quota_jump_with_unchanged_or_none_reset_time_is_boundary() {
        let reset = base_time() + Duration::hours(5);
        let unchanged_some = vec![
            s(0, 0.45, Some(reset)),
            s(15, 0.40, Some(reset)),
            s(30, 1.00, Some(reset)),
        ];
        assert_eq!(window_boundaries(&unchanged_some), vec![2]);

        let none_reset = vec![
            Sample {
                ts: base_time(),
                group: "Custom".to_string(),
                bucket_id: "custom-1".to_string(),
                window: "5h".to_string(),
                remaining: 0.40,
                reset_time: None,
                disabled: false,
            },
            Sample {
                ts: base_time() + Duration::minutes(15),
                group: "Custom".to_string(),
                bucket_id: "custom-1".to_string(),
                window: "5h".to_string(),
                remaining: 0.41, // +1.0% minor reconciliation with None reset_time -> not a boundary
                reset_time: None,
                disabled: false,
            },
            Sample {
                ts: base_time() + Duration::minutes(30),
                group: "Custom".to_string(),
                bucket_id: "custom-1".to_string(),
                window: "5h".to_string(),
                remaining: 1.00, // +59% refill jump with None reset_time -> boundary
                reset_time: None,
                disabled: false,
            },
        ];
        assert_eq!(window_boundaries(&none_reset), vec![2]);
    }

    #[test]
    fn window_boundary_threshold_invariants_and_disabled_transitions() {
        let reset = base_time() + Duration::hours(5);

        // 1. Clock jitter <= 60s with +2% reconciliation is NOT a boundary,
        //    whereas > 60s (+61s) with +2% IS a boundary.
        let jitter_60s = vec![
            s(0, 0.80, Some(reset)),
            s(5, 0.82, Some(reset + Duration::seconds(60))),
        ];
        assert!(window_boundaries(&jitter_60s).is_empty());

        let advance_61s = vec![
            s(0, 0.80, Some(reset)),
            s(5, 0.82, Some(reset + Duration::seconds(61))),
        ];
        assert_eq!(window_boundaries(&advance_61s), vec![1]);

        // 2. With reset_moved = true and not expired, <= +0.5% (+0.4%) is NOT a boundary,
        //    whereas > +0.5% (+0.6%) IS a boundary.
        let moved_reset = reset + Duration::minutes(30);
        let sub_half_pct = vec![s(0, 0.800, Some(reset)), s(5, 0.804, Some(moved_reset))];
        assert!(window_boundaries(&sub_half_pct).is_empty());

        let above_half_pct = vec![s(0, 0.800, Some(reset)), s(5, 0.806, Some(moved_reset))];
        assert_eq!(window_boundaries(&above_half_pct), vec![1]);

        // 3. With reset_moved = false, <= +10% (+9.5%) is NOT a boundary,
        //    whereas > +10% (+10.5%) IS a boundary.
        let jump_9_5_pct = vec![s(0, 0.400, Some(reset)), s(5, 0.495, Some(reset))];
        assert!(window_boundaries(&jump_9_5_pct).is_empty());

        let jump_10_5_pct = vec![s(0, 0.400, Some(reset)), s(5, 0.505, Some(reset))];
        assert_eq!(window_boundaries(&jump_10_5_pct), vec![1]);

        // 4. Disabled state transitions (false -> true -> false) are boundaries
        //    even without quota increase or reset_time movement.
        let mut s_disabled = s(5, 0.50, Some(reset));
        s_disabled.disabled = true;
        let disabled_flip = vec![
            s(0, 0.50, Some(reset)),
            s_disabled,
            s(10, 0.50, Some(reset)),
        ];
        assert_eq!(window_boundaries(&disabled_flip), vec![1, 2]);
    }

    #[test]
    fn reset_after_expiry_is_boundary() {
        let reset_1700 = base_time() + Duration::hours(5);
        let reset_2200 = base_time() + Duration::hours(10);
        let samples = vec![
            s(290, 0.50, Some(reset_1700)),
            s(295, 0.50, Some(reset_1700)),
            s(305, 0.45, Some(reset_2200)),
        ];
        let bounds = window_boundaries(&samples);
        assert_eq!(bounds, vec![2]);
    }

    #[test]
    fn idle_sliding_reset_no_boundary() {
        let mut samples = Vec::new();
        for i in 0..12 {
            let ts = base_time() + Duration::minutes(i * 5);
            let reset = ts + Duration::hours(5);
            samples.push(s(i * 5, 1.0, Some(reset)));
        }
        let bounds = window_boundaries(&samples);
        assert!(bounds.is_empty());
    }

    #[test]
    fn idle_then_usage() {
        let mut samples = Vec::new();
        let start_10 = base_time() - Duration::hours(2);
        for i in 0..24 {
            let ts = start_10 + Duration::minutes(i * 5);
            let reset = ts + Duration::hours(5);
            samples.push(Sample {
                ts,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-5h".to_string(),
                window: "5h".to_string(),
                remaining: 1.0,
                reset_time: Some(reset),
                disabled: false,
            });
        }
        let reset_1700 = base_time() + Duration::hours(5);
        let usage_points = vec![
            (20, 0.98),
            (35, 0.9675),
            (50, 0.955),
            (65, 0.9425),
            (80, 0.93),
        ];
        for (offset, rem) in usage_points {
            let ts = base_time() + Duration::minutes(offset);
            samples.push(Sample {
                ts,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-5h".to_string(),
                window: "5h".to_string(),
                remaining: rem,
                reset_time: Some(reset_1700),
                disabled: false,
            });
        }

        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 1);
        let rep = &reports[0];
        assert!(rep.boundaries.is_empty());
        for cs in &rep.current {
            assert!(cs.ts >= base_time());
        }
        assert!((rep.prognosis.rate_per_h.unwrap() - 0.05).abs() < 1e-4);
    }

    #[test]
    fn stale_data() {
        let reset_1700 = base_time() + Duration::hours(5);
        let ts_1800 = base_time() + Duration::hours(6);
        let samples = vec![Sample {
            ts: ts_1800,
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-5h".to_string(),
            window: "5h".to_string(),
            remaining: 0.50,
            reset_time: Some(reset_1700),
            disabled: false,
        }];
        let p = prognose(&samples, 0.10);
        assert_eq!(p.status, Status::Collecting);
        assert_eq!(p.safe_rate_per_h, None);
        assert_eq!(p.at_reset, None);
        assert_eq!(p.rate_per_h, None);
    }

    #[test]
    fn unknown_window() {
        let ts1 = base_time();
        let ts2 = base_time() + Duration::hours(2);
        let reset = base_time() + Duration::hours(10);
        let samples = vec![
            Sample {
                ts: ts1,
                group: "Custom".to_string(),
                bucket_id: "custom-monthly".to_string(),
                window: "monthly".to_string(),
                remaining: 0.8,
                reset_time: Some(reset),
                disabled: false,
            },
            Sample {
                ts: ts2,
                group: "Custom".to_string(),
                bucket_id: "custom-monthly".to_string(),
                window: "monthly".to_string(),
                remaining: 0.6,
                reset_time: Some(reset),
                disabled: false,
            },
        ];
        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].window_start, None);
        assert_eq!(reports[0].prognosis.budget_now, None);
        assert!((reports[0].prognosis.rate_per_h.unwrap() - 0.10).abs() < 1e-4);
    }

    #[test]
    fn analyze_orders_and_splits() {
        let t1 = base_time();
        let reset_w = t1 + Duration::days(7);
        let reset_5h = t1 + Duration::hours(5);

        let make_b = |grp: &str, id: &str, win: &str, rem: f64, r_time: DateTime<Utc>| Sample {
            ts: t1,
            group: grp.to_string(),
            bucket_id: id.to_string(),
            window: win.to_string(),
            remaining: rem,
            reset_time: Some(r_time),
            disabled: false,
        };

        let samples = vec![
            make_b("Claude and GPT models", "3p-5h", "5h", 0.9, reset_5h),
            make_b("Claude and GPT models", "3p-weekly", "weekly", 0.8, reset_w),
            make_b("Gemini Models", "gemini-5h", "5h", 0.95, reset_5h),
            make_b("Gemini Models", "gemini-weekly", "weekly", 0.85, reset_w),
            make_b("Custom Group", "custom-1", "daily", 0.5, reset_w),
        ];

        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 5);

        assert_eq!(reports[0].bucket_id, "3p-weekly");
        assert_eq!(reports[1].bucket_id, "3p-5h");
        assert_eq!(reports[2].bucket_id, "gemini-weekly");
        assert_eq!(reports[3].bucket_id, "gemini-5h");
        assert_eq!(reports[4].bucket_id, "custom-1");
    }

    #[test]
    fn exhausted_bucket_zero_or_negative_r0() {
        let t0 = base_time();
        let samples_zero = vec![s(0, 0.0, None), s(30, 0.0, None)];
        let p_zero = prognose(&samples_zero, 0.10);
        assert_eq!(p_zero.status, Status::WillRunOut);
        assert_eq!(p_zero.empty_at, Some(t0 + Duration::minutes(30)));

        let samples_neg = vec![s(0, -0.05, None), s(30, -0.05, None)];
        let p_neg = prognose(&samples_neg, 0.10);
        assert_eq!(p_neg.status, Status::WillRunOut);
        assert_eq!(p_neg.empty_at, Some(t0 + Duration::minutes(30)));
    }

    #[test]
    fn slope_epsilon_noise_clamped_to_zero() {
        // Samples with a tiny drift less than 1e-6 / hour
        let samples = vec![s(0, 0.5000000001, None), s(60, 0.50, None)];
        let p = prognose(&samples, 0.10);
        assert_eq!(p.rate_per_h, Some(0.0));
        assert_eq!(p.empty_at, None);
        assert_eq!(p.status, Status::OnTrack);
    }

    #[test]
    fn chrono_saturation_negative_quota_no_panic() {
        let mut samples = Vec::new();
        // 20 samples with negative quota: IEEE-754 least squares can produce ~1e-33 slope
        for i in 0..20 {
            samples.push(s(i * 5, -0.001, None));
        }
        let p = prognose(&samples, 0.10);
        assert_eq!(p.status, Status::WillRunOut);
        assert_eq!(p.empty_at, Some(samples.last().unwrap().ts));
    }

    #[test]
    fn status_label_formatting() {
        let now = Utc::now();

        // OnTrack, Tight, Collecting
        assert_eq!(Status::OnTrack.label_with_time(None, now), "✅ on track");
        assert_eq!(Status::Tight.label_with_time(None, now), "⚠  tight");
        assert_eq!(
            Status::Collecting.label_with_time(None, now),
            "⏳ collecting"
        );

        // WillRunOut with no empty_at
        assert_eq!(
            Status::WillRunOut.label_with_time(None, now),
            "❌ will run out"
        );

        // WillRunOut in the past or now
        assert_eq!(Status::WillRunOut.label_with_time(Some(now), now), "❌ now");
        assert_eq!(
            Status::WillRunOut.label_with_time(Some(now - Duration::seconds(10)), now),
            "❌ now"
        );

        // WillRunOut < 60s
        assert_eq!(
            Status::WillRunOut.label_with_time(Some(now + Duration::seconds(45)), now),
            "❌ in <1m"
        );

        // WillRunOut minutes
        assert_eq!(
            Status::WillRunOut.label_with_time(Some(now + Duration::minutes(15)), now),
            "❌ in 15m"
        );

        // WillRunOut hours and minutes
        assert_eq!(
            Status::WillRunOut.label_with_time(Some(now + Duration::minutes(135)), now),
            "❌ in 2h 15m"
        );

        // WillRunOut exact hours
        assert_eq!(
            Status::WillRunOut.label_with_time(Some(now + Duration::hours(3)), now),
            "❌ in 3h"
        );

        // WillRunOut days and hours
        assert_eq!(
            Status::WillRunOut.label_with_time(Some(now + Duration::hours(27)), now),
            "❌ in 1d 3h"
        );

        // WillRunOut exact days
        assert_eq!(
            Status::WillRunOut.label_with_time(Some(now + Duration::days(2)), now),
            "❌ in 2d"
        );

        // Via Prognosis::status_label
        let p = Prognosis {
            remaining_now: 0.5,
            reset_time: Some(now + Duration::hours(10)),
            last_sample: now,
            budget_now: None,
            rate_per_h: None,
            safe_rate_per_h: None,
            at_reset: None,
            empty_at: Some(now + Duration::minutes(45)),
            status: Status::WillRunOut,
        };
        assert_eq!(p.status_label(now), "❌ in 45m");
    }

    /// 5-minute samples over `days` days ending at `now` for a bucket that resets every
    /// `window` (phase-shifted by `phase`), burning linearly from 100% within a window.
    fn synth_bucket(
        now: DateTime<Utc>,
        days: i64,
        group: &str,
        bucket_id: &str,
        window: &str,
        phase: Duration,
    ) -> Vec<Sample> {
        let win = window_length(window).unwrap();
        let start = now - Duration::days(days);
        let mut out = Vec::new();
        let mut ts = start;
        while ts <= now {
            let since = (ts - start + phase)
                .num_seconds()
                .rem_euclid(win.num_seconds());
            let reset = ts + Duration::seconds(win.num_seconds() - since);
            let remaining = 1.0 - 0.9 * since as f64 / win.num_seconds() as f64;
            out.push(Sample {
                ts,
                group: group.to_string(),
                bucket_id: bucket_id.to_string(),
                window: window.to_string(),
                remaining,
                reset_time: Some(reset),
                disabled: false,
            });
            ts += Duration::minutes(5);
        }
        out
    }

    fn synth_store(now: DateTime<Utc>, days: i64) -> Vec<Sample> {
        let mut all = Vec::new();
        all.extend(synth_bucket(
            now,
            days,
            "G",
            "g-weekly",
            "weekly",
            Duration::hours(30),
        ));
        all.extend(synth_bucket(
            now,
            days,
            "G",
            "g-5h",
            "5h",
            Duration::minutes(70),
        ));
        all.extend(synth_bucket(
            now,
            days,
            "P",
            "p-weekly",
            "weekly",
            Duration::days(3),
        ));
        all.sort_by_key(|s| s.ts);
        all
    }

    #[test]
    fn analysis_cutoff_adds_margin_and_saturates() {
        let now = base_time();
        assert_eq!(analysis_cutoff(now, 30), now - Duration::days(38));
        assert_eq!(analysis_cutoff(now, 0), now - Duration::days(8));
        assert_eq!(analysis_cutoff(now, 36500), now - Duration::days(36508));
        assert_eq!(analysis_cutoff(now, u32::MAX), DateTime::<Utc>::MIN_UTC);
    }

    #[test]
    fn analyze_owned_matches_borrowed_analyze() {
        let samples = synth_store(base_time(), 20);
        assert_eq!(
            analyze_owned(samples.clone(), 0.10),
            analyze(&samples, 0.10)
        );
    }

    #[test]
    fn bounded_history_preserves_prognosis_and_displayed_range() {
        let now = base_time();
        let history_days = 30;
        let mut full = synth_store(now, 90);
        // Inject periodic transient reservation hold dips (-1.5%) mid-window so
        // bounded vs. full equivalence is verified under suffix-max smoothing,
        // including across `cutoff` and `display_cutoff`.
        for (idx, sample) in full.iter_mut().enumerate() {
            if idx % 17 == 5 && sample.remaining > 0.15 && sample.remaining < 0.95 {
                sample.remaining -= 0.015;
            }
        }
        let cutoff = analysis_cutoff(now, history_days);
        let bounded: Vec<Sample> = full.iter().filter(|s| s.ts >= cutoff).cloned().collect();
        assert!(bounded.len() < full.len());
        assert!(supports_bounded_analysis(&bounded));

        let full_reports = analyze(&full, 0.10);
        let bounded_reports = analyze_since(bounded, cutoff, 0.10);
        assert_eq!(full_reports.len(), 3);
        assert_eq!(bounded_reports.len(), full_reports.len());

        let display_cutoff = now - Duration::days(i64::from(history_days));
        for (f, b) in full_reports.iter().zip(&bounded_reports) {
            assert_eq!((&f.group, &f.bucket_id), (&b.group, &b.bucket_id));
            assert_eq!(f.window, b.window);
            assert_eq!(f.window_start, b.window_start, "{}", f.bucket_id);
            assert_eq!(f.current, b.current, "{}", f.bucket_id);
            assert_eq!(f.prognosis, b.prognosis, "{}", f.bucket_id);
            let shown = |r: &BucketReport| -> Vec<Sample> {
                r.history
                    .iter()
                    .filter(|s| s.ts >= display_cutoff)
                    .cloned()
                    .collect()
            };
            assert_eq!(shown(f), shown(b), "{}", f.bucket_id);
            let shown_boundaries = |r: &BucketReport| -> Vec<DateTime<Utc>> {
                r.boundaries
                    .iter()
                    .copied()
                    .filter(|&t| t >= display_cutoff)
                    .collect()
            };
            assert!(!shown_boundaries(f).is_empty());
            assert_eq!(shown_boundaries(f), shown_boundaries(b), "{}", f.bucket_id);
            // Bounded analysis never invents samples older than the load cutoff.
            assert!(b.history.iter().all(|s| s.ts >= cutoff));
        }
    }

    #[test]
    fn bounded_history_drops_only_buckets_without_complete_rate_inputs() {
        let now = base_time();
        let cutoff = analysis_cutoff(now, 30);
        let mut full = synth_store(now, 20);
        // Stopped being reported 40 days ago: entirely before the cutoff.
        full.extend(synth_bucket(
            now - Duration::days(40),
            2,
            "Old",
            "old-5h",
            "5h",
            Duration::zero(),
        ));
        // Last sampled 12h after the cutoff: its 24h rate lookback straddles the
        // cutoff, so a bounded prognosis would be computed from truncated data.
        let edge_end = cutoff + Duration::hours(12);
        full.extend(synth_bucket(
            edge_end,
            3,
            "Edge",
            "edge-weekly",
            "weekly",
            Duration::zero(),
        ));
        // Last sampled 2 days after the cutoff: complete lookback, so it is kept even
        // though its window started before the cutoff.
        let kept_end = cutoff + Duration::days(2);
        full.extend(synth_bucket(
            kept_end,
            9,
            "Kept",
            "kept-weekly",
            "weekly",
            Duration::days(1),
        ));
        let full_reports = analyze(&full, 0.10);
        assert_eq!(full_reports.len(), 6);

        let bounded: Vec<Sample> = full.into_iter().filter(|s| s.ts >= cutoff).collect();
        let reports = analyze_since(bounded, cutoff, 0.10);
        let ids: Vec<&str> = reports.iter().map(|r| r.bucket_id.as_str()).collect();
        assert_eq!(ids, vec!["g-weekly", "g-5h", "p-weekly", "kept-weekly"]);

        let kept_full = full_reports
            .iter()
            .find(|r| r.bucket_id == "kept-weekly")
            .unwrap();
        let kept = reports
            .iter()
            .find(|r| r.bucket_id == "kept-weekly")
            .unwrap();
        assert!(kept_full.window_start.unwrap() < cutoff);
        assert!(kept_full.prognosis.rate_per_h.is_some());
        assert_eq!(kept.prognosis, kept_full.prognosis);
        assert_eq!(kept.window_start, kept_full.window_start);
    }

    #[test]
    fn unknown_windows_require_full_history() {
        let now = base_time();
        let cutoff = now - Duration::days(30);
        let mut samples = synth_store(now, 2);
        assert!(supports_bounded_analysis(&samples));
        assert!(supports_bounded_analysis(&[]));
        let mut monthly = samples[0].clone();
        monthly.bucket_id = "g-monthly".to_string();
        monthly.window = "monthly".to_string();
        monthly.ts = cutoff;
        samples.push(monthly.clone());
        assert!(!supports_bounded_analysis(&samples));

        // Full history passed in (the fallback): stale buckets of any window type are
        // still omitted, and only current unknown-window buckets are kept.
        let mut stale_monthly = monthly.clone();
        stale_monthly.bucket_id = "old-monthly".to_string();
        stale_monthly.ts = cutoff - Duration::seconds(1);
        let mut stale_5h = samples[1].clone();
        stale_5h.bucket_id = "old-5h".to_string();
        stale_5h.ts = cutoff - Duration::days(30);
        samples.push(stale_monthly);
        samples.push(stale_5h);
        assert_eq!(analyze(&samples, 0.10).len(), 6);

        let reports = analyze_since(samples, cutoff, 0.10);
        let mut ids: Vec<&str> = reports.iter().map(|r| r.bucket_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["g-5h", "g-monthly", "g-weekly", "p-weekly"]);
    }

    #[test]
    fn orphan_detection_ignores_exhausted_weekly_of_other_group() {
        let t_old = base_time() - Duration::hours(8);
        let t_latest = base_time();
        let mk = |ts, group: &str, id: &str, window: &str, remaining| Sample {
            ts,
            group: group.to_string(),
            bucket_id: id.to_string(),
            window: window.to_string(),
            remaining,
            reset_time: Some(ts + Duration::hours(5)),
            disabled: false,
        };
        let samples = vec![
            mk(t_old, "A", "a-5h", "5h", 0.83),
            mk(t_latest, "A", "a-weekly", "weekly", 0.40),
            // Exhausted, but in a different group; must not orphan A's 5h bucket.
            mk(t_latest, "B", "b-weekly", "weekly", 0.0),
            // Exhausted in an older batch only; must not count either.
            mk(t_old, "A", "a-weekly", "weekly", 0.0),
        ];
        let reports = analyze(&samples, 0.10);
        let rep_5h = reports.iter().find(|r| r.bucket_id == "a-5h").unwrap();
        assert_ne!(rep_5h.prognosis.status, Status::Disabled);
        assert!(rep_5h.window_start.is_some());
        assert_eq!(rep_5h.prognosis.last_sample, t_old);
    }

    #[test]
    fn mid_window_hold_dips_lifted_to_post_refund_envelope_while_prognosis_uses_raw() {
        let t0 = base_time();
        let reset_w = t0 + Duration::days(4);
        let mk = |min_offset: i64, remaining: f64| Sample {
            ts: t0 + Duration::minutes(min_offset),
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-weekly".to_string(),
            window: "weekly".to_string(),
            remaining,
            reset_time: Some(reset_w),
            disabled: false,
        };

        // Back-to-back reservation hold dips (at +5m and +15m) that refund at +10m and +20m,
        // followed by steady burn to +25m and an un-refunded dip at the tail (+30m).
        let raw_samples = vec![
            mk(0, 0.5115),
            mk(5, 0.5084),  // dip 1 (-0.31%)
            mk(10, 0.5113), // refund 1 -> lifts +5m to 0.5113
            mk(15, 0.5083), // dip 2 (-0.30%)
            mk(20, 0.5111), // refund 2 -> lifts +15m to 0.5111 (without clamping +10m!)
            mk(25, 0.5108), // normal burn
            mk(30, 0.5075), // un-refunded tail dip -> remains 0.5075
        ];

        let expected_raw_prognosis = prognose(&raw_samples, 0.10);
        let reports = analyze(&raw_samples, 0.10);
        assert_eq!(reports.len(), 1);
        let rep = &reports[0];

        let expected_smoothed = vec![0.5115, 0.5113, 0.5113, 0.5111, 0.5111, 0.5108, 0.5075];
        let got_history: Vec<f64> = rep.history.iter().map(|s| s.remaining).collect();
        let got_current: Vec<f64> = rep.current.iter().map(|s| s.remaining).collect();
        assert_eq!(got_history, expected_smoothed);
        assert_eq!(got_current, expected_smoothed);

        // Prognosis is computed from the raw current samples before display smoothing,
        // and differs from running prognose on the smoothed samples.
        assert_eq!(rep.prognosis, expected_raw_prognosis);
        assert_ne!(rep.prognosis, prognose(&rep.current, 0.10));
        assert_eq!(rep.prognosis.remaining_now, 0.5075);

        // Idempotence: running smooth_window_holds a second time is a no-op.
        let mut again = rep.current.clone();
        smooth_window_holds(&mut again);
        assert_eq!(again, rep.current);

        // Negative boundary: a strictly monotonically non-increasing window is untouched.
        let monotonic = vec![mk(0, 0.90), mk(5, 0.85), mk(10, 0.85), mk(15, 0.80)];
        let mut monotonic_smoothed = monotonic.clone();
        smooth_window_holds(&mut monotonic_smoothed);
        assert_eq!(monotonic_smoothed, monotonic);
    }

    #[test]
    fn window_envelope_does_not_cross_window_boundaries_or_alter_disabled_samples() {
        let t0 = base_time();
        let reset_1 = t0 + Duration::hours(5);
        let reset_2 = t0 + Duration::hours(10);
        let mk = |min_offset: i64, remaining: f64, reset: Option<DateTime<Utc>>, disabled: bool| {
            Sample {
                ts: t0 + Duration::minutes(min_offset),
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-5h".to_string(),
                window: "5h".to_string(),
                remaining,
                reset_time: reset,
                disabled,
            }
        };

        let samples = vec![
            // Window 1: dip at +5m (0.39) refunded to 0.41 at +10m, then burns to 0.38 at +15m.
            mk(0, 0.45, Some(reset_1), false),
            mk(5, 0.39, Some(reset_1), false),
            mk(10, 0.41, Some(reset_1), false),
            mk(15, 0.38, Some(reset_1), false),
            // Window 2 (reset boundary at index 4): refills to 1.00, dips to 0.92, refunds to 0.95.
            mk(305, 1.00, Some(reset_2), false),
            mk(310, 0.92, Some(reset_2), false),
            mk(315, 0.95, Some(reset_2), false),
            // Window 3 (disabled boundary at index 7): disabled samples stay untouched.
            mk(320, 0.10, None, true),
            mk(325, 0.90, None, true),
        ];

        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 1);
        let got: Vec<f64> = reports[0].history.iter().map(|s| s.remaining).collect();
        // Window 1 must NOT be lifted to 1.00 across the reset boundary at index 4,
        // and disabled samples at indices 7..=8 must not be smoothed.
        assert_eq!(
            got,
            vec![0.45, 0.41, 0.41, 0.38, 1.00, 0.95, 0.95, 0.10, 0.90]
        );
    }

    #[test]
    fn untouched_full_rolling_reset_suppresses_sleep_boundary_and_evaluates_on_track() {
        let t0 = base_time();
        let mk = |min_offset: i64, remaining: f64, reset_offset_min: i64, disabled: bool| Sample {
            ts: t0 + Duration::minutes(min_offset),
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-5h".to_string(),
            window: "5h".to_string(),
            remaining,
            reset_time: Some(t0 + Duration::minutes(min_offset + reset_offset_min)),
            disabled,
        };

        // Untouched 100% bucket with rolling reset across a 6.5h sleep gap that crosses
        // prev.reset_time (300m < 390m), followed by normal 15m polls at 100%.
        let samples = vec![
            mk(0, 1.0, 300, false),
            mk(15, 1.0, 300, false),
            // Laptop slept 6.5h across reset_time; still 1.0 on wake.
            mk(390, 1.0, 300, false),
            mk(405, 1.0, 300, false),
            mk(420, 1.0, 300, false),
            mk(435, 1.0, 300, false),
        ];
        assert!(
            window_boundaries(&samples).is_empty(),
            "sleep/gap across reset_time while untouched >= 0.995 must not create a boundary"
        );
        // Near-full (>= 0.995) across sleep/expiry also suppresses false reset boundaries.
        assert!(
            window_boundaries(&[mk(0, 0.996, 300, false), mk(390, 1.0, 300, false)]).is_empty()
        );

        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 1);
        let rep = &reports[0];
        assert!(rep.boundaries.is_empty());
        assert_eq!(rep.prognosis.status, Status::OnTrack);
        assert_eq!(rep.prognosis.rate_per_h, Some(0.0));
        assert_eq!(rep.prognosis.at_reset, Some(1.0));
        assert_eq!(rep.prognosis.empty_at, None);

        // Negative boundary 1: rolling-reset 100% samples spanning < 15m stay Collecting.
        let short_rolling = vec![mk(0, 1.0, 300, false), mk(10, 1.0, 300, false)];
        let short_rep = analyze(&short_rolling, 0.10);
        assert_eq!(short_rep[0].prognosis.status, Status::Collecting);

        // Negative boundary 2: sleep across expiry from < 0.995 (0.98 -> 1.0) IS a real boundary.
        let real_reset = vec![mk(0, 0.98, 300, false), mk(390, 1.0, 300, false)];
        assert_eq!(window_boundaries(&real_reset), vec![1]);

        // Negative boundary 3: disabled flip at 100% (true -> false) IS a boundary.
        let disabled_flip = vec![mk(0, 1.0, 300, true), mk(390, 1.0, 300, false)];
        assert_eq!(window_boundaries(&disabled_flip), vec![1]);
    }

    #[test]
    fn untouched_full_plateau_prunes_ancient_samples_for_bounded_equivalence() {
        let now = base_time();
        let start = now - Duration::days(60);
        let mut full = Vec::new();
        let mut ts = start;
        while ts <= now {
            for (id, win, dur) in [
                ("g-5h", "5h", Duration::hours(5)),
                ("g-weekly", "weekly", Duration::days(7)),
            ] {
                full.push(Sample {
                    ts,
                    group: "G".to_string(),
                    bucket_id: id.to_string(),
                    window: win.to_string(),
                    remaining: 1.0,
                    reset_time: Some(ts + dur),
                    disabled: false,
                });
            }
            ts += Duration::minutes(15);
        }

        let cutoff = analysis_cutoff(now, 30);
        let bounded: Vec<Sample> = full.iter().filter(|s| s.ts >= cutoff).cloned().collect();
        assert!(bounded.len() < full.len());

        let full_reports = analyze(&full, 0.10);
        let bounded_reports = analyze_since(bounded, cutoff, 0.10);
        assert_eq!(full_reports.len(), 2);
        assert_eq!(bounded_reports.len(), 2);

        for (f, b) in full_reports.iter().zip(&bounded_reports) {
            assert_eq!(f.bucket_id, b.bucket_id);
            assert_eq!(f.window_start, b.window_start);
            assert_eq!(f.current, b.current, "{}", f.bucket_id);
            assert_eq!(f.prognosis, b.prognosis, "{}", f.bucket_id);
            assert_eq!(f.prognosis.status, Status::OnTrack);
            assert_eq!(f.prognosis.rate_per_h, Some(0.0));
            assert_eq!(f.prognosis.at_reset, Some(1.0));
            assert_eq!(f.prognosis.empty_at, None);
            assert!(f.boundaries.is_empty());

            let win_len = window_length(&f.window).unwrap();
            assert!(
                f.current.iter().all(|s| s.ts >= now - win_len),
                "{} current must prune ancient 100% plateau samples older than 1 window",
                f.bucket_id
            );
        }
    }

    #[test]
    fn ewls_long_window_weights_recency_and_preserves_linear_slope() {
        let t0 = base_time();
        let reset_w = t0 + Duration::days(5);
        let mk_weekly = |hour_offset: i64, remaining: f64| Sample {
            ts: t0 + Duration::hours(hour_offset),
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-weekly".to_string(),
            window: "weekly".to_string(),
            remaining,
            reset_time: Some(reset_w),
            disabled: false,
        };

        // 1. Two-regime weekly trajectory: flat at 0.90 for [-24h..-6h], then burning 0.04/h in [-6h..0h].
        let mut two_regime = Vec::new();
        for h in -24..=0 {
            let rem = if h <= -6 {
                0.90
            } else {
                0.90 - 0.04 * ((h + 6) as f64)
            };
            two_regime.push(mk_weekly(h, rem));
        }
        let p_two = prognose(&two_regime, 0.10);
        let ewls_rate = p_two.rate_per_h.unwrap();
        // Verify exact EWLS formula (tau = 24h / 4 = 6h)
        let tau = 6.0_f64;
        let mut sw = 0.0;
        let mut swx = 0.0;
        let mut swy = 0.0;
        for sample in &two_regime {
            let x = (sample.ts - t0).num_milliseconds() as f64 / 3_600_000.0;
            let w = (x / tau).exp();
            sw += w;
            swx += w * x;
            swy += w * sample.remaining;
        }
        let mx = swx / sw;
        let my = swy / sw;
        let (num, den) = two_regime.iter().fold((0.0, 0.0), |(n, d), sample| {
            let x = (sample.ts - t0).num_milliseconds() as f64 / 3_600_000.0;
            let w = (x / tau).exp();
            (
                n + w * (x - mx) * (sample.remaining - my),
                d + w * (x - mx).powi(2),
            )
        });
        let expected_ewls_rate = -(num / den);
        assert!((ewls_rate - expected_ewls_rate).abs() < 1e-12);
        // Compare against unweighted OLS over the same 24h lookback: EWLS weighs recent
        // acceleration much more heavily than unweighted OLS.
        let n = two_regime.len() as f64;
        let umx = two_regime
            .iter()
            .map(|s| (s.ts - t0).num_milliseconds() as f64 / 3_600_000.0)
            .sum::<f64>()
            / n;
        let umy = two_regime.iter().map(|s| s.remaining).sum::<f64>() / n;
        let (unum, uden) = two_regime.iter().fold((0.0, 0.0), |(nu, de), sample| {
            let x = (sample.ts - t0).num_milliseconds() as f64 / 3_600_000.0;
            (
                nu + (x - umx) * (sample.remaining - umy),
                de + (x - umx).powi(2),
            )
        });
        let unweighted_rate = -(unum / uden);
        assert!(
            ewls_rate > unweighted_rate * 1.5,
            "expected EWLS rate ({ewls_rate}) to substantially exceed unweighted OLS ({unweighted_rate})"
        );

        // 2. Exact constant-rate linear trajectory on weekly preserves exact slope.
        let linear: Vec<Sample> = (-24..=0)
            .map(|h| mk_weekly(h, 0.90 - 0.01 * ((h + 24) as f64)))
            .collect();
        let p_linear = prognose(&linear, 0.10);
        assert!((p_linear.rate_per_h.unwrap() - 0.01).abs() < 1e-12);

        // 3. Negative boundary: 5h window (lookback = 1h < 6h) stays unweighted OLS.
        let short_two_regime = vec![
            s(-60, 0.90, None),
            s(-45, 0.90, None),
            s(-30, 0.90, None),
            s(-15, 0.90, None),
            s(0, 0.50, None),
        ];
        let p_short = prognose(&short_two_regime, 0.10);
        assert!(
            (p_short.rate_per_h.unwrap() - 0.32).abs() < 1e-12,
            "5h bucket must use unweighted OLS (0.32/h), got {:?}",
            p_short.rate_per_h
        );

        // 4. Zero-variance / non-finite safety without NaN/Inf.
        let flat_weekly: Vec<Sample> = (-24..=0).map(|h| mk_weekly(h, 0.50)).collect();
        let p_flat = prognose(&flat_weekly, 0.10);
        assert_eq!(p_flat.rate_per_h, Some(0.0));
        assert_eq!(p_flat.status, Status::OnTrack);

        let mut nan_history = vec![
            mk_weekly(-24, f64::NAN),
            mk_weekly(-12, 0.80),
            mk_weekly(0, 0.80),
        ];
        let p_nan = prognose(&nan_history, 0.10);
        assert_eq!(p_nan.rate_per_h, Some(0.0));
        assert!(p_nan.at_reset.unwrap().is_finite());

        // Single-timestamp edge case inside rate_samples via unsorted input: no NaN/Inf.
        nan_history = vec![mk_weekly(0, 0.80), mk_weekly(0, 0.70)];
        let p_same_ts = prognose(&nan_history, 0.10);
        assert_eq!(p_same_ts.status, Status::Collecting);
    }

    #[test]
    fn orphan_detection_generalizes_to_arbitrary_window_lengths() {
        let t_old = base_time() - Duration::hours(3);
        let t_latest = base_time();
        let mk = |ts, group: &str, id: &str, window: &str, rem, disabled| Sample {
            ts,
            group: group.to_string(),
            bucket_id: id.to_string(),
            window: window.to_string(),
            remaining: rem,
            reset_time: if disabled {
                None
            } else {
                Some(ts + Duration::hours(24))
            },
            disabled,
        };

        let samples = vec![
            // Group "Custom": 24h is exhausted at t_latest -> should orphan stale "1h" sibling,
            // but NOT stale same-length "24h" sibling, longer "7d" sibling, or unknown "monthly" sibling.
            mk(t_old, "Custom", "c-1h", "1h", 0.75, false),
            mk(t_old, "Custom", "c-24h-stale", "24h", 0.50, false),
            mk(t_old, "Custom", "c-7d", "7d", 0.80, false),
            mk(t_old, "Custom", "c-monthly", "monthly", 0.60, false),
            mk(t_latest, "Custom", "c-24h-exhausted", "24h", 0.0, false),
            // Group "DisabledParent": exhausted disabled sibling must NOT orphan shorter enabled sibling.
            mk(t_old, "DisabledParent", "dp-1h", "1h", 0.85, false),
            mk(t_latest, "DisabledParent", "dp-24h-dis", "24h", 0.0, true),
        ];

        let reports = analyze(&samples, 0.10);
        let find = |id: &str| reports.iter().find(|r| r.bucket_id == id).unwrap();

        let rep_1h = find("c-1h");
        assert_eq!(rep_1h.prognosis.status, Status::Disabled);
        assert_eq!(rep_1h.window_start, None);
        assert_eq!(rep_1h.prognosis.last_sample, t_latest);

        assert_ne!(find("c-24h-stale").prognosis.status, Status::Disabled);
        assert_ne!(find("c-7d").prognosis.status, Status::Disabled);
        assert_ne!(find("c-monthly").prognosis.status, Status::Disabled);
        assert_ne!(find("dp-1h").prognosis.status, Status::Disabled);
    }

    #[test]
    fn declining_short_new_window_does_not_absorb_prior_100_plateau() {
        let t0 = base_time();
        let reset_prev = t0;
        let reset_curr = t0 + Duration::hours(5);
        let mk = |ts, rem, rt| Sample {
            ts,
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-5h".to_string(),
            window: "5h".to_string(),
            remaining: rem,
            reset_time: Some(rt),
            disabled: false,
        };

        // Pre-window 100% plateau spanning 12h, then a fresh window starts at t0
        // and immediately declines slightly while remaining >= 0.995 across <15m.
        let mut samples = vec![
            mk(t0 - Duration::hours(12), 1.0, reset_prev),
            mk(t0 - Duration::hours(6), 1.0, reset_prev),
            mk(t0 - Duration::minutes(15), 1.0, reset_prev),
            mk(t0, 0.998, reset_curr),
            mk(t0 + Duration::minutes(5), 0.996, reset_curr),
        ];

        let rep_declining = &analyze(&samples, 0.10)[0];
        assert_eq!(
            rep_declining.current.len(),
            2,
            "declining new window must not pull pre-window 1.0 samples into current"
        );
        assert_eq!(rep_declining.prognosis.status, Status::Collecting);

        // Negative boundary: untouched 100% plateau still collapses to Status::OnTrack.
        samples[3].remaining = 1.0;
        samples[4].remaining = 1.0;
        let rep_plateau = &analyze(&samples, 0.10)[0];
        assert_eq!(rep_plateau.prognosis.status, Status::OnTrack);
    }

    #[test]
    fn exhausted_bucket_does_not_orphan_unrelated_family_in_same_group() {
        let t_old = base_time() - Duration::hours(4);
        let t_latest = base_time();
        let mk = |ts, id: &str, window: &str, rem| Sample {
            ts,
            group: "Gemini Models".to_string(),
            bucket_id: id.to_string(),
            window: window.to_string(),
            remaining: rem,
            reset_time: Some(ts + Duration::hours(24)),
            disabled: false,
        };

        let samples = vec![
            mk(t_old, "argon-5h", "5h", 0.65),
            mk(t_old, "gemini-5h", "5h", 0.80),
            mk(t_latest, "gemini-weekly", "weekly", 0.0),
        ];
        let reports = analyze(&samples, 0.10);
        let find = |id: &str| reports.iter().find(|r| r.bucket_id == id).unwrap();

        assert_eq!(find("gemini-5h").prognosis.status, Status::Disabled);
        assert_ne!(
            find("argon-5h").prognosis.status,
            Status::Disabled,
            "exhausted gemini-weekly must not orphan unrelated argon-5h in the same group"
        );

        // Similarly, gemini-argon-weekly must not orphan gemini-5h.
        let samples_nested = vec![
            mk(t_old, "gemini-5h", "5h", 0.80),
            mk(t_latest, "gemini-argon-weekly", "weekly", 0.0),
        ];
        let reports_nested = analyze(&samples_nested, 0.10);
        assert_ne!(
            reports_nested
                .iter()
                .find(|r| r.bucket_id == "gemini-5h")
                .unwrap()
                .prognosis
                .status,
            Status::Disabled,
            "exhausted gemini-argon-weekly must not orphan gemini-5h"
        );
    }

    #[test]
    fn reset_to_untouched_full_without_reset_time_recovers_to_100_on_track() {
        let t0 = base_time();
        let reset_prev = t0 + Duration::minutes(10);
        let mk = |min_offset: i64, id: &str, window: &str, rem, rt, disabled| Sample {
            ts: t0 + Duration::minutes(min_offset),
            group: "Claude and GPT models".to_string(),
            bucket_id: id.to_string(),
            window: window.to_string(),
            remaining: rem,
            reset_time: rt,
            disabled,
        };

        // 1. Exhausted 3p-weekly (0%) + disabled 3p-5h, then reset to untouched 100% with reset_time=None.
        let mut samples = vec![
            mk(0, "3p-weekly", "weekly", 0.0, Some(reset_prev), false),
            mk(0, "3p-5h", "5h", 1.0, None, true),
            mk(5, "3p-weekly", "weekly", 0.0, Some(reset_prev), false),
            mk(5, "3p-5h", "5h", 1.0, None, true),
            mk(11, "3p-weekly", "weekly", 1.0, None, false),
            mk(11, "3p-5h", "5h", 1.0, None, false),
        ];
        let reports = analyze(&samples, 0.10);
        let weekly = reports.iter().find(|r| r.bucket_id == "3p-weekly").unwrap();
        let five_h = reports.iter().find(|r| r.bucket_id == "3p-5h").unwrap();

        assert_eq!(weekly.prognosis.remaining_now, 1.0);
        assert_eq!(weekly.prognosis.status, Status::OnTrack);
        assert_eq!(weekly.prognosis.rate_per_h, Some(0.0));
        assert_eq!(weekly.prognosis.at_reset, Some(1.0));
        assert_eq!(weekly.prognosis.reset_time, None);
        assert_eq!(weekly.boundaries, vec![t0 + Duration::minutes(11)]);

        assert_eq!(five_h.prognosis.remaining_now, 1.0);
        assert_eq!(five_h.prognosis.status, Status::OnTrack);
        assert_eq!(five_h.prognosis.rate_per_h, Some(0.0));
        assert_eq!(five_h.prognosis.at_reset, Some(1.0));
        assert_eq!(five_h.prognosis.reset_time, None);
        assert_eq!(five_h.boundaries, vec![t0 + Duration::minutes(11)]);

        // 2. Once the first token is spent (e.g. 0.996 with a new reset_time), do not absorb
        // the prior idle 1.0 plateau into the new window before 15m of active data accrues.
        let next_weekly_reset = t0 + Duration::minutes(85) + Duration::days(7);
        samples.push(mk(40, "3p-weekly", "weekly", 1.0, None, false));
        samples.push(mk(
            86,
            "3p-weekly",
            "weekly",
            0.996,
            Some(next_weekly_reset),
            false,
        ));
        let after_first_spend = analyze(&samples, 0.10);
        let weekly_after = after_first_spend
            .iter()
            .find(|r| r.bucket_id == "3p-weekly")
            .unwrap();
        assert_eq!(weekly_after.current.len(), 1);
        assert_eq!(weekly_after.prognosis.status, Status::Collecting);

        // 3. Small burn (<10%) followed by expiry + cleared reset_time still creates a boundary.
        let minor_burn_reset = vec![
            mk(0, "3p-weekly", "weekly", 0.95, Some(reset_prev), false),
            mk(11, "3p-weekly", "weekly", 1.0, None, false),
        ];
        assert_eq!(window_boundaries(&minor_burn_reset), vec![1]);

        // 4. Negative boundaries: partial remaining with reset_time=None stays Collecting;
        // exhausted remaining with reset_time=None reports WillRunOut.
        let partial = analyze(&[mk(0, "3p-5h", "5h", 0.72, None, false)], 0.10);
        assert_eq!(partial[0].prognosis.status, Status::Collecting);
        assert_eq!(partial[0].prognosis.rate_per_h, None);

        let empty = analyze(&[mk(0, "3p-5h", "5h", 0.0, None, false)], 0.10);
        assert_eq!(empty[0].prognosis.status, Status::WillRunOut);
        assert_eq!(empty[0].prognosis.empty_at, Some(t0));

        // 5. Bounded equivalence across 60 days of untouched reset_time=None samples.
        let mut long_idle = Vec::new();
        let mut ts = t0 - Duration::days(60);
        while ts <= t0 {
            long_idle.push(Sample {
                ts,
                group: "G".to_string(),
                bucket_id: "g-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: false,
            });
            ts += Duration::hours(1);
        }
        let cutoff = analysis_cutoff(t0, 30);
        let bounded: Vec<Sample> = long_idle
            .iter()
            .filter(|s| s.ts >= cutoff)
            .cloned()
            .collect();
        let r_full = &analyze(&long_idle, 0.10)[0];
        let r_bounded = &analyze_since(bounded, cutoff, 0.10)[0];
        assert_eq!(r_full.current, r_bounded.current);
        assert_eq!(r_full.prognosis, r_bounded.prognosis);
        assert!(
            r_full
                .current
                .iter()
                .all(|s| s.ts >= t0 - Duration::days(7))
        );

        // 6. Bounded equivalence when an older (< cutoff) reset_time=None sample was < 0.995
        // or had a minor 1.0 -> 0.996 dip before cutoff, AND non-monotonic interior peak rejection.
        let mut stale_low_idle = vec![Sample {
            ts: t0 - Duration::days(10),
            group: "G".to_string(),
            bucket_id: "g-weekly".to_string(),
            window: "weekly".to_string(),
            remaining: 0.95,
            reset_time: None,
            disabled: false,
        }];
        let mut ts2 = t0 - Duration::days(9);
        while ts2 <= t0 {
            stale_low_idle.push(Sample {
                ts: ts2,
                group: "G".to_string(),
                bucket_id: "g-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: false,
            });
            ts2 += Duration::hours(6);
        }
        let status_cutoff = analysis_cutoff(t0, 0);
        let bounded_stale: Vec<Sample> = stale_low_idle
            .iter()
            .filter(|s| s.ts >= status_cutoff)
            .cloned()
            .collect();
        let full_stale = &analyze(&stale_low_idle, 0.10)[0];
        let bounded_stale_rep = &analyze_since(bounded_stale, status_cutoff, 0.10)[0];
        assert_eq!(full_stale.prognosis, bounded_stale_rep.prognosis);
        assert_eq!(full_stale.current, bounded_stale_rep.current);
        assert_eq!(full_stale.prognosis.status, Status::OnTrack);

        // Non-monotonic interior peak [0.996, 1.0, 0.996] must NOT be treated as untouched full.
        let interior_peak = vec![
            mk(0, "3p-5h", "5h", 0.996, None, false),
            mk(5, "3p-5h", "5h", 1.000, None, false),
            mk(10, "3p-5h", "5h", 0.996, None, false),
        ];
        let rep_peak = &analyze(&interior_peak, 0.10)[0];
        assert_eq!(rep_peak.prognosis.status, Status::Collecting);
    }

    #[test]
    fn mid_window_refill_anchors_window_start_and_budget_while_normal_reset_stays_nominal() {
        let win_start = base_time();
        let reset = win_start + Duration::days(7);
        let mk = |hours: i64, rem: f64, rt: DateTime<Utc>| Sample {
            ts: win_start + Duration::hours(hours),
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-weekly".to_string(),
            window: "weekly".to_string(),
            remaining: rem,
            reset_time: Some(rt),
            disabled: false,
        };

        // 1. Full mid-window refill (54.7% -> 99.99%) inside the same reset_time window.
        let refill_ts = win_start + Duration::hours(120); // 48h left until reset
        let samples = vec![
            mk(0, 1.00, reset),
            mk(60, 0.75, reset),
            mk(119, 0.547, reset),
            mk(120, 0.9999, reset),
            mk(132, 0.96, reset), // 36h left out of 48h post-refill span => budget_now = 0.75
        ];
        let rep = &analyze(&samples, 0.10)[0];
        assert_eq!(rep.window_start, Some(refill_ts));
        assert_eq!(budget_start_remaining(rep), 1.0);
        assert!(
            (rep.prognosis.budget_now.unwrap() - 0.75).abs() < 1e-6,
            "expected post-refill budget_now=0.75, got {:?}",
            rep.prognosis.budget_now
        );

        // Bounded equivalence with analyze_since.
        let cutoff = analysis_cutoff(samples.last().unwrap().ts, 0);
        let bounded = analyze_since(samples.clone(), cutoff, 0.10);
        assert_eq!(bounded[0].window_start, rep.window_start);
        assert_eq!(bounded[0].prognosis, rep.prognosis);

        // 2. Partial mid-window top-up (30% -> 80%): budget starts at 0.80 and decays linearly.
        let partial = vec![
            mk(0, 1.00, reset),
            mk(119, 0.30, reset),
            mk(120, 0.80, reset),
            mk(132, 0.75, reset), // 36/48 * 0.80 = 0.60
        ];
        let rep_partial = &analyze(&partial, 0.10)[0];
        assert_eq!(rep_partial.window_start, Some(refill_ts));
        assert!((budget_start_remaining(rep_partial) - 0.80).abs() < 1e-6);
        assert!((rep_partial.prognosis.budget_now.unwrap() - 0.60).abs() < 1e-6);

        // 2b. Partial mid-window refill within 30s of nominal_window_start:
        // budget_start_remaining and prognosis.budget_now must agree without a 60s gap.
        let early_refill_samples = vec![
            Sample {
                ts: win_start + Duration::seconds(10),
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.30,
                reset_time: Some(reset),
                disabled: false,
            },
            Sample {
                ts: win_start + Duration::seconds(30),
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.80,
                reset_time: Some(reset),
                disabled: false,
            },
        ];
        let rep_early = &analyze(&early_refill_samples, 0.10)[0];
        assert_eq!(
            rep_early.window_start,
            Some(win_start + Duration::seconds(30))
        );
        assert!((budget_start_remaining(rep_early) - 0.80).abs() < 1e-6);
        assert!((rep_early.prognosis.budget_now.unwrap() - 0.80).abs() < 1e-6);

        // 3. Negative boundary: normal reset to a new reset_time (even after a 2h collection gap)
        // keeps window_start at reset_time - 7d, NOT shifted to the first collected sample.
        let next_reset = reset + Duration::days(7);
        let normal_reset = vec![
            mk(166, 0.20, reset),
            Sample {
                ts: reset + Duration::hours(2),
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.99,
                reset_time: Some(next_reset),
                disabled: false,
            },
        ];
        let rep_normal = &analyze(&normal_reset, 0.10)[0];
        assert_eq!(rep_normal.window_start, Some(reset));
        assert_eq!(budget_start_remaining(rep_normal), 1.0);
    }
}
