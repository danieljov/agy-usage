use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant};

use anyhow::Result;
use chrono::{DateTime, Local, TimeZone, Utc};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Axis, Block, Borders, Cell, Chart, Clear, Dataset, GraphType, Paragraph, Row, Table, Wrap,
};
use unicode_width::UnicodeWidthStr;

use crate::clock::ClockFormat;
use crate::forecast::{BucketReport, Status};
use crate::model::{Sample, format_window};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeRange {
    #[default]
    Window,
    H24,
    D7,
    D30,
    All,
}

impl TimeRange {
    pub fn next(self) -> Self {
        match self {
            TimeRange::Window => TimeRange::H24,
            TimeRange::H24 => TimeRange::D7,
            TimeRange::D7 => TimeRange::D30,
            TimeRange::D30 => TimeRange::All,
            TimeRange::All => TimeRange::Window,
        }
    }

    pub fn prev(&self) -> Self {
        match self {
            TimeRange::Window => TimeRange::All,
            TimeRange::H24 => TimeRange::Window,
            TimeRange::D7 => TimeRange::H24,
            TimeRange::D30 => TimeRange::D7,
            TimeRange::All => TimeRange::D30,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TimeRange::Window => "Window",
            TimeRange::H24 => "24h",
            TimeRange::D7 => "7d",
            TimeRange::D30 => "30d",
            TimeRange::All => "All",
        }
    }

    fn duration_secs(self) -> Option<f64> {
        match self {
            TimeRange::Window | TimeRange::All => None,
            TimeRange::H24 => Some(24.0 * 3600.0),
            TimeRange::D7 => Some(7.0 * 86400.0),
            TimeRange::D30 => Some(30.0 * 86400.0),
        }
    }
}

#[derive(Default, Debug, Clone)]
pub struct ViewState {
    pub focus: Option<usize>,
    pub message: Option<String>,
    pub is_once: bool,
    pub clock: ClockFormat,
    pub time_range: TimeRange,
    pub show_help: bool,
    pub stale_threshold: Option<chrono::Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartViewport {
    pub x_min: f64,
    pub x_max: f64,
    pub actual_pts: Vec<(f64, f64)>,
    pub boundary_xs: Vec<f64>,
    pub show_boundaries: bool,
}

pub fn format_time_until(target: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let diff = (target - now).num_seconds();
    if diff <= 0 {
        "now".to_string()
    } else if diff < 60 {
        "in <1m".to_string()
    } else if diff < 3600 {
        format!("in {}m", diff / 60)
    } else if diff < 86400 {
        let h = diff / 3600;
        let m = (diff % 3600) / 60;
        if m > 0 {
            format!("in {}h {}m", h, m)
        } else {
            format!("in {}h", h)
        }
    } else {
        let d = diff / 86400;
        let h = (diff % 86400) / 3600;
        if h > 0 {
            format!("in {}d {}h", d, h)
        } else {
            format!("in {}d", d)
        }
    }
}

pub fn format_reset_cell_with_tz<Tz: TimeZone>(
    rep: &BucketReport,
    now: DateTime<Utc>,
    clock: ClockFormat,
    tz: &Tz,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    if rep.prognosis.status == Status::Disabled {
        return "—".to_string();
    }
    let Some(rt) = rep.prognosis.reset_time else {
        return "—".to_string();
    };
    if (rt - now).num_seconds() <= 0 {
        return "now".to_string();
    }
    let countdown = format_time_until(rt, now);
    let local_time = clock.format_time(&rt.with_timezone(tz));
    format!("{countdown} ({local_time})")
}

pub fn format_reset_cell(rep: &BucketReport, now: DateTime<Utc>, clock: ClockFormat) -> String {
    format_reset_cell_with_tz(rep, now, clock, &Local)
}

/// Computes the visible chart range and points for `rep`.
///
/// # Preconditions
///
/// `rep.history` must be sorted by timestamp, as produced by
/// [`crate::forecast::analyze`]; the visible range is located by binary search.
/// This is checked in debug builds only.
pub fn chart_viewport(rep: &BucketReport, time_range: TimeRange) -> Option<ChartViewport> {
    debug_assert!(rep.history.is_sorted_by_key(|s| s.ts));
    if rep.prognosis.status == Status::Disabled || rep.history.is_empty() {
        return None;
    }
    let last_sample_ts = rep.prognosis.last_sample.timestamp() as f64;
    let end_ts = rep.prognosis.reset_time.map_or(last_sample_ts, |rt| {
        (rt.timestamp() as f64).max(last_sample_ts)
    });

    let mut x_min = match time_range {
        TimeRange::Window => {
            let raw_min = rep
                .window_start
                .map(|ws| ws.timestamp() as f64)
                .unwrap_or_else(|| {
                    let first_ts = rep
                        .current
                        .first()
                        .or_else(|| rep.history.first())
                        .map(|s| s.ts.timestamp() as f64)
                        .unwrap_or(last_sample_ts);
                    match crate::model::window_length(&rep.window) {
                        Some(dur) => first_ts.max(last_sample_ts - dur.num_seconds() as f64),
                        None => first_ts,
                    }
                });
            raw_min.min(last_sample_ts)
        }
        TimeRange::H24 | TimeRange::D7 | TimeRange::D30 => {
            let dur = time_range.duration_secs().unwrap_or(0.0);
            let raw_min = end_ts - dur;
            if raw_min > last_sample_ts {
                let threshold = last_sample_ts - dur;
                let first = rep
                    .history
                    .partition_point(|s| (s.ts.timestamp() as f64) < threshold);
                rep.history
                    .get(first)
                    .map(|s| s.ts.timestamp() as f64)
                    .unwrap_or(last_sample_ts)
                    .min(last_sample_ts)
            } else {
                raw_min.min(last_sample_ts)
            }
        }
        TimeRange::All => {
            let first_ts = rep
                .history
                .first()
                .map(|s| s.ts.timestamp() as f64)
                .unwrap_or(last_sample_ts);
            let ws_ts = rep
                .window_start
                .map(|ws| ws.timestamp() as f64)
                .unwrap_or(first_ts);
            first_ts.min(ws_ts).min(last_sample_ts)
        }
    };

    let mut x_max = end_ts;
    if x_min >= x_max {
        x_min = x_max - 3600.0;
        x_max += 1.0;
    }

    // `history` is sorted by timestamp, so the visible range is a contiguous slice
    // found by binary search across all ranges (including `Window`, so mid-window
    // refill boundaries do not hide earlier samples in the same quota window).
    let lo = rep
        .history
        .partition_point(|s| (s.ts.timestamp() as f64) < x_min);
    let hi = rep
        .history
        .partition_point(|s| (s.ts.timestamp() as f64) <= x_max)
        .max(lo);
    let actual_pts: Vec<(f64, f64)> = rep.history[lo..hi]
        .iter()
        .filter(|s| !s.disabled)
        .map(|s| (s.ts.timestamp() as f64, s.remaining * 100.0))
        .collect();

    let is_short =
        crate::model::window_length(&rep.window).is_some_and(|d| d < chrono::Duration::hours(24));
    let show_boundaries = match time_range {
        TimeRange::Window | TimeRange::H24 => true,
        TimeRange::D7 | TimeRange::D30 | TimeRange::All => !is_short,
    };

    let boundary_xs = if show_boundaries {
        rep.boundaries
            .iter()
            .map(|b| b.timestamp() as f64)
            .filter(|&bx| bx >= x_min && bx <= x_max)
            .collect()
    } else {
        Vec::new()
    };

    Some(ChartViewport {
        x_min,
        x_max,
        actual_pts,
        boundary_xs,
        show_boundaries,
    })
}

fn format_time_ago(dt: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let diff = (now - dt).num_seconds();
    if diff < 0 {
        return "in the future".to_string();
    }
    if diff < 60 {
        format!("{}s ago", diff)
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86400)
    }
}

fn format_time_ago_compact(dt: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let diff = (now - dt).num_seconds();
    if diff < 0 {
        return "future".to_string();
    }
    if diff < 60 {
        format!("{}s", diff)
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86400 {
        format!("{}h", diff / 3600)
    } else {
        format!("{}d", diff / 86400)
    }
}

pub fn draw(frame: &mut Frame, reports: &[BucketReport], state: &ViewState, now: DateTime<Utc>) {
    let area = frame.area();
    if area.width < 2 || area.height < 2 {
        return;
    }

    if reports.is_empty() {
        let empty_msg = Paragraph::new(
            "No samples yet — run \"agy-usage install-timer\" or \"agy-usage collect\".",
        )
        .block(Block::default().borders(Borders::ALL).title("agy-usage"));
        if area.height >= 4 {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(3), Constraint::Length(1)])
                .split(area);
            frame.render_widget(empty_msg, chunks[0]);
            draw_status_bar(frame, reports, state, chunks[1], now);
        } else {
            frame.render_widget(empty_msg, area);
        }
        if state.show_help {
            draw_help_modal(frame, area);
        }
        return;
    }

    let active_focus = state.focus.filter(|&idx| idx < reports.len());
    if area.height < 8 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(area);
        draw_table(frame, reports, chunks[0], now, active_focus, state.clock);
        draw_status_bar(frame, reports, state, chunks[1], now);
        if state.show_help {
            draw_help_modal(frame, area);
        }
        return;
    }

    if let Some(focus_idx) = active_focus {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),
                Constraint::Length(4.min(area.height)),
                Constraint::Length(1),
            ])
            .split(area);

        draw_chart(
            frame,
            &reports[focus_idx],
            reports,
            chunks[0],
            Some(focus_idx),
            state,
            now,
        );
        draw_table(frame, reports, chunks[1], now, Some(focus_idx), state.clock);
        draw_status_bar(frame, reports, state, chunks[2], now);
        if state.show_help {
            draw_help_modal(frame, area);
        }
        return;
    }

    // Grid layout

    let table_height = (reports.len() as u16 + 3).min(area.height.saturating_sub(4));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(table_height),
            Constraint::Length(1),
        ])
        .split(area);

    let top_area = chunks[0];
    let cols = if top_area.width >= 100 { 2 } else { 1 };
    let num_rows = reports.len().div_ceil(cols);
    let fits_all_rows = num_rows.saturating_mul(3) <= top_area.height as usize;

    let (charts_area, hint_area, visible_rows) = if fits_all_rows {
        (top_area, None, num_rows)
    } else {
        let (charts_rect, hint_rect) = if top_area.height >= 4 {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(3), Constraint::Length(1)])
                .split(top_area);
            (split[0], Some(split[1]))
        } else {
            (top_area, None)
        };
        let visible = ((charts_rect.height / 3) as usize).max(1).min(num_rows);
        (charts_rect, hint_rect, visible)
    };

    let row_constraints = vec![Constraint::Ratio(1, visible_rows.max(1) as u32); visible_rows];
    let row_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(row_constraints)
        .split(charts_area);

    for (r_idx, r_chunk) in row_chunks.iter().enumerate() {
        let cols_in_row = reports.len().saturating_sub(r_idx * cols).min(cols);
        let col_constraints = vec![Constraint::Ratio(1, cols_in_row.max(1) as u32); cols_in_row];
        let col_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(col_constraints)
            .split(*r_chunk);

        for (c_idx, c_chunk) in col_chunks.iter().enumerate() {
            let report_idx = r_idx * cols + c_idx;
            if report_idx < reports.len() {
                draw_chart(
                    frame,
                    &reports[report_idx],
                    reports,
                    *c_chunk,
                    Some(report_idx),
                    state,
                    now,
                );
            }
        }
    }

    if let Some(hint_rect) = hint_area {
        let shown = visible_rows.saturating_mul(cols).min(reports.len());
        let hidden = reports.len().saturating_sub(shown);
        if hidden > 0 {
            let hint = Paragraph::new(format!(
                "… +{hidden} more bucket(s) in table below — press 1-9 / j / k to focus"
            ))
            .alignment(Alignment::Center)
            .style(Style::default().fg(Color::DarkGray));
            frame.render_widget(hint, hint_rect);
        }
    }

    draw_table(frame, reports, chunks[1], now, None, state.clock);
    draw_status_bar(frame, reports, state, chunks[2], now);
    if state.show_help {
        draw_help_modal(frame, area);
    }
}

fn projection_points(rep: &BucketReport, reset_time: DateTime<Utc>) -> Vec<(f64, f64)> {
    let mut proj_pts: Vec<(f64, f64)> = Vec::new();
    if let Some(_rate) = rep.prognosis.rate_per_h.filter(|&r| r >= 0.0) {
        let start_x = rep.prognosis.last_sample.timestamp() as f64;
        let start_y = rep.prognosis.remaining_now * 100.0;
        let end_x = rep.prognosis.empty_at.unwrap_or(reset_time).timestamp() as f64;
        if end_x > start_x {
            let end_y = if rep.prognosis.empty_at.is_some() {
                0.0
            } else {
                rep.prognosis.at_reset.unwrap_or(0.0) * 100.0
            };

            for i in 0..=30 {
                let t = i as f64 / 30.0;
                let x = start_x + t * (end_x - start_x);
                let y = start_y + t * (end_y - start_y);
                proj_pts.push((x, y));
            }
        }
    }
    proj_pts
}

fn format_axis_ts_with_tz<Tz: TimeZone>(
    ts_secs: f64,
    span_secs: f64,
    area_width: u16,
    clock: ClockFormat,
    tz: &Tz,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    if !ts_secs.is_finite() || !(-8.0e12..=8.0e12).contains(&ts_secs) {
        return String::new();
    }
    let Some(utc_dt) = DateTime::from_timestamp(ts_secs.round() as i64, 0) else {
        return String::new();
    };
    let local_dt = utc_dt.with_timezone(tz);
    if span_secs <= 86_400.0 {
        clock.format_time(&local_dt)
    } else {
        let pattern = match clock {
            ClockFormat::H24 => "%m-%d %H:%M",
            ClockFormat::H12 => {
                if area_width >= 56 {
                    "%m-%d %I:%M %p"
                } else {
                    "%m-%d %I%p"
                }
            }
        };
        local_dt.format(pattern).to_string()
    }
}

/// Splits visible non-disabled samples from `rep.history` into contiguous segments
/// separated by `rep.boundaries` (using full sub-second `DateTime<Utc>` precision so
/// same-second pre/post-boundary samples never bridge, and regardless of whether
/// vertical boundary overlays are shown on wide ranges).
fn actual_segments_for_viewport(
    rep: &BucketReport,
    viewport: &ChartViewport,
) -> Vec<Vec<(f64, f64)>> {
    let lo = rep
        .history
        .partition_point(|s| (s.ts.timestamp() as f64) < viewport.x_min);
    let hi = rep
        .history
        .partition_point(|s| (s.ts.timestamp() as f64) <= viewport.x_max)
        .max(lo);
    let visible = &rep.history[lo..hi];
    if visible.is_empty() {
        return Vec::new();
    }

    let mut segs: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut current_seg: Vec<(f64, f64)> = Vec::new();
    let mut b_idx = rep.boundaries.partition_point(|&b| b <= visible[0].ts);
    for s in visible {
        let mut crossed = false;
        while b_idx < rep.boundaries.len() && rep.boundaries[b_idx] <= s.ts {
            crossed = true;
            b_idx += 1;
        }
        if s.disabled {
            if !current_seg.is_empty() {
                segs.push(std::mem::take(&mut current_seg));
            }
            continue;
        }
        if crossed && !current_seg.is_empty() {
            segs.push(std::mem::take(&mut current_seg));
        }
        current_seg.push((s.ts.timestamp() as f64, s.remaining * 100.0));
    }
    if !current_seg.is_empty() {
        segs.push(current_seg);
    }
    segs
}

#[allow(clippy::too_many_arguments)]
fn draw_chart(
    frame: &mut Frame,
    rep: &BucketReport,
    all_reports: &[BucketReport],
    area: Rect,
    index: Option<usize>,
    state: &ViewState,
    now: DateTime<Utc>,
) {
    if area.width < 4 || area.height < 3 {
        return;
    }

    let range_badge = if state.time_range != TimeRange::Window {
        format!(" [{}]", state.time_range.label())
    } else {
        String::new()
    };

    let base_label = crate::sanitize_single_line(&rep.label(all_reports));
    let mut title = if rep.prognosis.status == Status::Disabled {
        if let Some(idx) = index {
            format!("[{}] {}{}  disabled", idx + 1, base_label, range_badge)
        } else {
            format!("{}{}  disabled", base_label, range_badge)
        }
    } else if let Some(idx) = index {
        format!(
            "[{}] {}{}  {:.0}% left",
            idx + 1,
            base_label,
            range_badge,
            (rep.prognosis.remaining_now * 100.0).round()
        )
    } else {
        format!(
            "{}{}  {:.0}% left",
            base_label,
            range_badge,
            (rep.prognosis.remaining_now * 100.0).round()
        )
    };

    if rep.prognosis.status != Status::Disabled
        && let Some(rt) = rep.prognosis.reset_time
    {
        let inner_width = area.width.saturating_sub(2) as usize;
        let full_suffix = format!(" · resets {}", format_reset_cell(rep, now, state.clock));
        let compact_suffix = format!(" · resets {}", format_time_until(rt, now));
        if title.width() + full_suffix.width() <= inner_width {
            title.push_str(&full_suffix);
        } else if title.width() + compact_suffix.width() <= inner_width {
            title.push_str(&compact_suffix);
        }
    }

    if rep.prognosis.status == Status::Disabled {
        let inner_height = area.height.saturating_sub(2) as usize;
        let pad_top = if inner_height > 2 {
            (inner_height - 1) / 2
        } else {
            0
        };
        let mut msg = "\n".repeat(pad_top);
        msg.push_str("Disabled (weekly limit reached)");

        let text = Paragraph::new(msg)
            .alignment(ratatui::layout::Alignment::Center)
            .style(Style::default().fg(Color::DarkGray))
            .block(Block::default().borders(Borders::ALL).title(title));
        frame.render_widget(text, area);
        return;
    }

    let viewport = match chart_viewport(rep, state.time_range) {
        Some(vp) => vp,
        None => {
            let text = Paragraph::new("Collecting (no samples yet)")
                .alignment(ratatui::layout::Alignment::Center)
                .style(Style::default().fg(Color::DarkGray))
                .block(Block::default().borders(Borders::ALL).title(title));
            frame.render_widget(text, area);
            return;
        }
    };

    let budget_pts: Vec<(f64, f64)> = match (rep.window_start, rep.prognosis.reset_time) {
        (Some(ws), Some(rt)) => vec![
            (
                ws.timestamp() as f64,
                crate::forecast::budget_start_remaining(rep) * 100.0,
            ),
            (rt.timestamp() as f64, 0.0),
        ],
        _ => Vec::new(),
    };

    let proj_pts = match rep.prognosis.reset_time {
        Some(rt) => projection_points(rep, rt),
        None => Vec::new(),
    };

    let reset_pts: Vec<(f64, f64)> = match rep.prognosis.reset_time {
        Some(rt) => vec![(rt.timestamp() as f64, 0.0), (rt.timestamp() as f64, 100.0)],
        None => Vec::new(),
    };

    let boundary_segments: Vec<[(f64, f64); 2]> = viewport
        .boundary_xs
        .iter()
        .map(|&bx| [(bx, 0.0), (bx, 100.0)])
        .collect();

    let mut x_axis = Axis::default()
        .bounds([viewport.x_min, viewport.x_max])
        .style(Style::default().fg(Color::DarkGray));
    let mut y_axis = Axis::default()
        .bounds([0.0, 100.0])
        .style(Style::default().fg(Color::DarkGray));

    if area.width >= 44 && area.height >= 10 {
        let tick_style = Style::default().fg(Color::Gray);
        let x_mid = (viewport.x_min + viewport.x_max) / 2.0;
        let span_secs = (viewport.x_max - viewport.x_min).max(0.0);
        let x_labels = [viewport.x_min, x_mid, viewport.x_max]
            .into_iter()
            .map(|ts| {
                Span::styled(
                    format_axis_ts_with_tz(ts, span_secs, area.width, state.clock, &Local),
                    tick_style,
                )
            })
            .collect::<Vec<_>>();
        x_axis = x_axis.labels(x_labels).labels_alignment(Alignment::Right);
        y_axis = y_axis
            .labels(["0%", "50%", "100%"].map(|l| Span::styled(l, tick_style)))
            .labels_alignment(Alignment::Right);
    }

    let actual_segments = actual_segments_for_viewport(rep, &viewport);

    // Ratatui's Chart legend renders each dataset name without clearing trailing cells
    // inside the legend box, so underlying Braille dots can bleed through right of
    // shorter names (e.g. "Budget····"). Right-padding every legend label to the max
    // visible label width keeps the box compact while cleanly overwriting every cell.
    let mut legend_width = 0usize;
    if !budget_pts.is_empty() {
        legend_width = legend_width.max("Budget".len());
    }
    if !actual_segments.is_empty() {
        legend_width = legend_width.max("Actual".len());
    }
    if !proj_pts.is_empty() {
        legend_width = legend_width.max("Projection".len());
    }
    if !reset_pts.is_empty() {
        legend_width = legend_width.max("Reset".len());
    }
    let pad_legend = |label: &str| format!("{label:<legend_width$}");

    let mut datasets = Vec::new();
    for seg in &boundary_segments {
        datasets.push(
            Dataset::default()
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(Color::DarkGray))
                .data(seg),
        );
    }
    if !budget_pts.is_empty() {
        datasets.push(
            Dataset::default()
                .name(pad_legend("Budget"))
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(Color::DarkGray))
                .data(&budget_pts),
        );
    }
    for (seg_idx, seg) in actual_segments.iter().enumerate() {
        let graph_type = if seg.len() == 1 {
            GraphType::Scatter
        } else {
            GraphType::Line
        };
        let mut ds = Dataset::default()
            .marker(Marker::Braille)
            .graph_type(graph_type)
            .style(Style::default().fg(Color::Cyan))
            .data(seg);
        if seg_idx == 0 {
            ds = ds.name(pad_legend("Actual"));
        }
        datasets.push(ds);
    }
    if !proj_pts.is_empty() {
        let proj_color = match rep.prognosis.status {
            Status::WillRunOut => Color::Red,
            Status::Tight => Color::Yellow,
            _ => Color::Green,
        };
        datasets.push(
            Dataset::default()
                .name(pad_legend("Projection"))
                .marker(Marker::Braille)
                .graph_type(GraphType::Scatter)
                .style(Style::default().fg(proj_color))
                .data(&proj_pts),
        );
    }
    if !reset_pts.is_empty() {
        datasets.push(
            Dataset::default()
                .name(pad_legend("Reset"))
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(Color::White))
                .data(&reset_pts),
        );
    }

    let chart = Chart::new(datasets)
        .block(Block::default().borders(Borders::ALL).title(title))
        .x_axis(x_axis)
        .y_axis(y_axis);

    frame.render_widget(chart, area);
}

fn draw_table(
    frame: &mut Frame,
    reports: &[BucketReport],
    area: Rect,
    now: DateTime<Utc>,
    focus_idx: Option<usize>,
    clock: ClockFormat,
) {
    if area.width < 4 || area.height < 2 {
        return;
    }

    let show_resets_col = area.width >= 110;

    let mut header_cells = vec![
        Cell::from("Group"),
        Cell::from("Window"),
        Cell::from("Left"),
        Cell::from("Rate/h"),
        Cell::from("Budget/h"),
        Cell::from("Reset"),
    ];
    if show_resets_col {
        header_cells.push(Cell::from("Resets"));
    }
    header_cells.push(Cell::from("Status"));
    header_cells.push(Cell::from("Sample"));

    let header = Row::new(header_cells).style(
        Style::default()
            .add_modifier(Modifier::BOLD)
            .fg(Color::Cyan),
    );

    let visible_reports = match focus_idx {
        Some(idx) => reports.get(idx..=idx).unwrap_or_default(),
        None => reports,
    };

    let rows: Vec<Row> = visible_reports
        .iter()
        .enumerate()
        .map(|(i, rep)| {
            let idx = focus_idx.unwrap_or(i);
            let p = &rep.prognosis;
            let left_str = if p.status == Status::Disabled {
                "—".into()
            } else {
                format!("{:.1}%", p.remaining_now * 100.0)
            };
            let rate_str = p
                .rate_per_h
                .map(|r| format!("{:.2}%", r * 100.0))
                .unwrap_or_else(|| "—".into());
            let budget_str = p
                .safe_rate_per_h
                .map(|r| format!("{:.2}%", r * 100.0))
                .unwrap_or_else(|| "—".into());
            let reset_str = p
                .at_reset
                .map(|r| format!("{:.1}%", r * 100.0))
                .unwrap_or_else(|| "—".into());
            let status_str = p.status_label(now);
            let age_str = format_time_ago_compact(p.last_sample, now);

            let group_label = crate::sanitize_single_line(&rep.group_label(reports));
            let group_cell = format!("[{}] {}", idx + 1, group_label);

            let mut row_cells = vec![
                Cell::from(group_cell),
                Cell::from(crate::sanitize_single_line(&format_window(&rep.window))),
                Cell::from(left_str),
                Cell::from(rate_str),
                Cell::from(budget_str),
                Cell::from(reset_str),
            ];
            if show_resets_col {
                row_cells.push(Cell::from(format_reset_cell(rep, now, clock)));
            }
            row_cells.push(Cell::from(status_str));
            row_cells.push(Cell::from(age_str));

            Row::new(row_cells)
        })
        .collect();

    let mut widths = vec![
        Constraint::Min(18),
        Constraint::Length(6),
        Constraint::Length(6),
        Constraint::Length(6),
        Constraint::Length(8),
        Constraint::Length(6),
    ];
    if show_resets_col {
        let resets_w = match clock {
            ClockFormat::H24 => 18,
            ClockFormat::H12 => 21,
        };
        widths.push(Constraint::Length(resets_w));
    }
    widths.push(Constraint::Length(15));
    widths.push(Constraint::Length(6));

    let table = Table::new(rows, widths)
        .header(header)
        .block(Block::default().borders(Borders::ALL).title("Prognosis"));

    frame.render_widget(table, area);
}

fn draw_status_bar(
    frame: &mut Frame,
    reports: &[BucketReport],
    state: &ViewState,
    area: Rect,
    now: DateTime<Utc>,
) {
    if area.width < 4 || area.height < 1 {
        return;
    }

    let range_hint = if state.time_range == TimeRange::Window {
        "t: Range".to_string()
    } else {
        format!("t: Range ({})", state.time_range.label())
    };

    let latest_sample = reports.iter().map(|r| r.prognosis.last_sample).max();
    let stale_secs = state
        .stale_threshold
        .unwrap_or_else(|| chrono::Duration::minutes(crate::model::STALE_THRESHOLD_MINS))
        .num_seconds();
    let (right_text, is_stale) = if let Some(ls) = latest_sample {
        let age_secs = (now - ls).num_seconds();
        (
            format!("last sample {}", format_time_ago(ls, now)),
            age_secs > stale_secs,
        )
    } else {
        ("".to_string(), false)
    };

    let right_len = right_text.width();
    let total_width = area.width as usize;
    let avail_left = if right_len > 0 {
        total_width.saturating_sub(right_len + 2)
    } else {
        total_width
    };

    let left_text = if state.is_once {
        format!(
            "agy-usage · {}",
            state.clock.format_datetime(&now.with_timezone(&Local))
        )
    } else if let Some(msg) = &state.message {
        let clean_msg = crate::sanitize_single_line(msg);
        let msg = clean_msg.as_str();
        let wide = format!(
            "msg: {} | Esc: Grid  1-9: Focus  {}  r: Refresh  ?: Help  q: Quit",
            msg, range_hint
        );
        let compact = format!(
            "msg: {} | Esc: Grid 1-9: Focus {} r: Refresh ?: Help q: Quit",
            msg, range_hint
        );
        let tight = format!(
            "msg: {} | Esc:Grid 1-9:Focus {} r:Refresh ?: Help q:Quit",
            msg, range_hint
        );
        if wide.width() <= avail_left {
            wide
        } else if compact.width() <= avail_left {
            compact
        } else if tight.width() <= avail_left {
            tight
        } else {
            let short_range = if state.time_range == TimeRange::Window {
                "t".to_string()
            } else {
                format!("t({})", state.time_range.label())
            };
            let short_suffix = format!(" | Esc 1-9 {} r ?: Help q:Quit", short_range);
            let min_suffix = " | ?: Help q:Quit";
            let prefix = "msg: ";
            if avail_left >= prefix.width() + short_suffix.width() + 4 {
                let max_msg = avail_left - prefix.width() - short_suffix.width();
                format!(
                    "{}{}{}",
                    prefix,
                    truncate_to_width(msg, max_msg),
                    short_suffix
                )
            } else if avail_left >= prefix.width() + min_suffix.width() + 4 {
                let max_msg = avail_left - prefix.width() - min_suffix.width();
                format!(
                    "{}{}{}",
                    prefix,
                    truncate_to_width(msg, max_msg),
                    min_suffix
                )
            } else {
                let max_msg = total_width
                    .saturating_sub(prefix.width() + min_suffix.width())
                    .max(1);
                format!(
                    "{}{}{}",
                    prefix,
                    truncate_to_width(msg, max_msg),
                    min_suffix
                )
            }
        }
    } else {
        let wide = format!(
            "Esc: Grid  1-9: Focus  {}  r: Refresh  ?: Help  q: Quit",
            range_hint
        );
        if wide.width() <= avail_left {
            wide
        } else {
            let compact = format!(
                "Esc: Grid 1-9: Focus {} r: Refresh ?: Help q: Quit",
                range_hint
            );
            if compact.width() <= avail_left {
                compact
            } else {
                let tight = format!("Esc:Grid 1-9:Focus {} r:Refresh ?: Help q:Quit", range_hint);
                if tight.width() <= avail_left || compact.width() > total_width {
                    tight
                } else {
                    compact
                }
            }
        }
    };

    let right_color = if is_stale {
        Color::Red
    } else {
        Color::DarkGray
    };

    let left_len = left_text.width();

    let line = if left_len + right_len + 2 <= total_width {
        let pad = total_width.saturating_sub(left_len + right_len);
        Line::from(vec![
            Span::styled(left_text, Style::default().fg(Color::Gray)),
            Span::raw(" ".repeat(pad)),
            Span::styled(right_text, Style::default().fg(right_color)),
        ])
    } else {
        Line::from(vec![Span::styled(
            left_text,
            Style::default().fg(Color::Gray),
        )])
    };

    frame.render_widget(Paragraph::new(line), area);
}

fn draw_help_modal(frame: &mut Frame, area: Rect) {
    let key_style = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD);
    let heading_style = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);

    let lines = vec![
        Line::from(Span::styled("Keyboard Controls", heading_style)),
        Line::from(vec![
            Span::styled("  1-9        ", key_style),
            Span::raw("Focus bucket chart & row"),
        ]),
        Line::from(vec![
            Span::styled("  j/k, ↑/↓   ", key_style),
            Span::raw("Focus next / prev bucket (Tab / BackTab)"),
        ]),
        Line::from(vec![
            Span::styled("  Esc / 0    ", key_style),
            Span::raw("Close help or return to grid view"),
        ]),
        Line::from(vec![
            Span::styled("  t / w      ", key_style),
            Span::raw("Cycle chart time range (Window/24h/7d/30d/All)"),
        ]),
        Line::from(vec![
            Span::styled("  T / W      ", key_style),
            Span::raw("Cycle chart time range backward"),
        ]),
        Line::from(vec![
            Span::styled("  r          ", key_style),
            Span::raw("Refresh usage samples in background"),
        ]),
        Line::from(vec![
            Span::styled("  o          ", key_style),
            Span::raw("Open HTML dashboard in browser"),
        ]),
        Line::from(vec![
            Span::styled("  ?          ", key_style),
            Span::raw("Toggle this help overlay"),
        ]),
        Line::from(vec![
            Span::styled("  q / Ctrl-C ", key_style),
            Span::raw("Quit"),
        ]),
        Line::from(""),
        Line::from(Span::styled("Chart Series & Status Legend", heading_style)),
        Line::from(vec![
            Span::styled("  ── Actual  ", Style::default().fg(Color::Cyan)),
            Span::raw("Recorded remaining quota  "),
            Span::styled("·· Budget  ", Style::default().fg(Color::DarkGray)),
            Span::raw("Even linear pace"),
        ]),
        Line::from(vec![
            Span::styled("  ·· Proj    ", Style::default().fg(Color::Green)),
            Span::raw("Forecast (green/ylw/red)  "),
            Span::styled("│  Reset   ", Style::default().fg(Color::White)),
            Span::raw("Window boundary"),
        ]),
        Line::from(vec![
            Span::styled("  ✅ on track", Style::default().fg(Color::Green)),
            Span::raw("  Above tight threshold at reset"),
        ]),
        Line::from(vec![
            Span::styled("  ⚠  tight   ", Style::default().fg(Color::Yellow)),
            Span::raw("  Between 0% and --tight threshold at reset"),
        ]),
        Line::from(vec![
            Span::styled("  ❌ in <t>  ", Style::default().fg(Color::Red)),
            Span::raw("  Projected to hit 0% before reset"),
        ]),
        Line::from(vec![
            Span::styled("  ⏳ collecting", Style::default().fg(Color::Gray)),
            Span::raw(" Need ≥2 samples inside the active window"),
        ]),
        Line::from(vec![
            Span::styled("  🚫 disabled", Style::default().fg(Color::DarkGray)),
            Span::raw("   Bucket inactive or weekly limit reached"),
        ]),
    ];

    let modal_w = 70.min(area.width);
    let modal_h = (lines.len() as u16 + 2).min(area.height);
    let x = area.x + area.width.saturating_sub(modal_w) / 2;
    let y = area.y + area.height.saturating_sub(modal_h) / 2;
    let modal_area = Rect::new(x, y, modal_w, modal_h);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            " Help · Controls & Legend ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));

    frame.render_widget(Clear, modal_area);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        modal_area,
    );
}

fn truncate_to_width(s: &str, max_width: usize) -> String {
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    let budget = max_width.saturating_sub(1);
    for ch in s.chars() {
        let w = UnicodeWidthStr::width(ch.encode_utf8(&mut [0; 4]));
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn visible_cells(
    buffer: &ratatui::buffer::Buffer,
    y: u16,
    width: u16,
) -> impl Iterator<Item = &ratatui::buffer::Cell> {
    let mut skip = 0;
    (0..width).filter_map(move |x| {
        if skip > 0 {
            skip -= 1;
            return None;
        }
        let cell = &buffer[(x, y)];
        let sym = cell.symbol();
        let w = unicode_width::UnicodeWidthStr::width(sym);
        if w > 1 {
            skip = w - 1;
        }
        Some(cell)
    })
}

pub fn render_plain(
    reports: &[BucketReport],
    now: DateTime<Utc>,
    width: u16,
    height: u16,
    clock: ClockFormat,
) -> String {
    render_plain_with_threshold(reports, now, width, height, clock, None)
}

fn render_plain_with_threshold(
    reports: &[BucketReport],
    now: DateTime<Utc>,
    width: u16,
    height: u16,
    clock: ClockFormat,
    stale_threshold: Option<chrono::Duration>,
) -> String {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let state = ViewState {
        is_once: true,
        clock,
        stale_threshold,
        ..Default::default()
    };
    terminal
        .draw(|f| draw(f, reports, &state, now))
        .expect("draw failed");
    let buffer = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(height as usize);
    for y in 0..height {
        let mut line = String::with_capacity(width as usize);
        for cell in visible_cells(buffer, y, width) {
            line.push_str(cell.symbol());
        }
        lines.push(line.trim_end().to_string());
    }
    lines.join("\n")
}

fn push_fg_color(out: &mut String, color: Color) {
    match color {
        Color::Reset => out.push_str("\x1b[39m"),
        Color::Black => out.push_str("\x1b[30m"),
        Color::Red => out.push_str("\x1b[31m"),
        Color::Green => out.push_str("\x1b[32m"),
        Color::Yellow => out.push_str("\x1b[33m"),
        Color::Blue => out.push_str("\x1b[34m"),
        Color::Magenta => out.push_str("\x1b[35m"),
        Color::Cyan => out.push_str("\x1b[36m"),
        Color::Gray => out.push_str("\x1b[37m"),
        Color::DarkGray => out.push_str("\x1b[90m"),
        Color::LightRed => out.push_str("\x1b[91m"),
        Color::LightGreen => out.push_str("\x1b[92m"),
        Color::LightYellow => out.push_str("\x1b[93m"),
        Color::LightBlue => out.push_str("\x1b[94m"),
        Color::LightMagenta => out.push_str("\x1b[95m"),
        Color::LightCyan => out.push_str("\x1b[96m"),
        Color::White => out.push_str("\x1b[97m"),
        Color::Indexed(i) => out.push_str(&format!("\x1b[38;5;{i}m")),
        Color::Rgb(r, g, b) => out.push_str(&format!("\x1b[38;2;{r};{g};{b}m")),
    }
}

fn push_bg_color(out: &mut String, color: Color) {
    match color {
        Color::Reset => out.push_str("\x1b[49m"),
        Color::Black => out.push_str("\x1b[40m"),
        Color::Red => out.push_str("\x1b[41m"),
        Color::Green => out.push_str("\x1b[42m"),
        Color::Yellow => out.push_str("\x1b[43m"),
        Color::Blue => out.push_str("\x1b[44m"),
        Color::Magenta => out.push_str("\x1b[45m"),
        Color::Cyan => out.push_str("\x1b[46m"),
        Color::Gray => out.push_str("\x1b[47m"),
        Color::DarkGray => out.push_str("\x1b[100m"),
        Color::LightRed => out.push_str("\x1b[101m"),
        Color::LightGreen => out.push_str("\x1b[102m"),
        Color::LightYellow => out.push_str("\x1b[103m"),
        Color::LightBlue => out.push_str("\x1b[104m"),
        Color::LightMagenta => out.push_str("\x1b[105m"),
        Color::LightCyan => out.push_str("\x1b[106m"),
        Color::White => out.push_str("\x1b[107m"),
        Color::Indexed(i) => out.push_str(&format!("\x1b[48;5;{i}m")),
        Color::Rgb(r, g, b) => out.push_str(&format!("\x1b[48;2;{r};{g};{b}m")),
    }
}

pub fn render_ansi(
    reports: &[BucketReport],
    now: DateTime<Utc>,
    width: u16,
    height: u16,
    clock: ClockFormat,
) -> String {
    render_ansi_with_threshold(reports, now, width, height, clock, None)
}

fn render_ansi_with_threshold(
    reports: &[BucketReport],
    now: DateTime<Utc>,
    width: u16,
    height: u16,
    clock: ClockFormat,
    stale_threshold: Option<chrono::Duration>,
) -> String {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let state = ViewState {
        is_once: true,
        clock,
        stale_threshold,
        ..Default::default()
    };
    terminal
        .draw(|f| draw(f, reports, &state, now))
        .expect("draw failed");
    let buffer = terminal.backend().buffer();

    let mut out = String::new();
    for y in 0..height {
        let mut current_fg = Color::Reset;
        let mut current_bg = Color::Reset;
        let mut current_bold = false;
        let mut line_buf = String::new();

        for cell in visible_cells(buffer, y, width) {
            let is_bold = cell.modifier.contains(Modifier::BOLD);

            if is_bold != current_bold {
                current_bold = is_bold;
                if is_bold {
                    line_buf.push_str("\x1b[1m");
                } else {
                    line_buf.push_str("\x1b[22m");
                }
            }

            if cell.fg != current_fg {
                current_fg = cell.fg;
                push_fg_color(&mut line_buf, current_fg);
            }

            if cell.bg != current_bg {
                current_bg = cell.bg;
                push_bg_color(&mut line_buf, current_bg);
            }

            line_buf.push_str(cell.symbol());
        }

        if current_bold || current_fg != Color::Reset || current_bg != Color::Reset {
            line_buf.push_str("\x1b[0m");
        }

        out.push_str(line_buf.trim_end());
        out.push('\n');
    }
    out
}

/// Computes `(width, height)` for one-shot (`show --once`) rendering.
///
/// Interactive TTY output fits all chart rows without an artificial 36-row cap
/// when the terminal is tall enough, while capping to `terminal_height - 2`
/// (preserving room for the shell prompt) and exact terminal width when
/// constrained. Non-TTY output defaults to 120 columns and expands beyond 40
/// rows when needed for multi-bucket grids.
pub fn once_dimensions(
    report_count: usize,
    terminal_size: Option<(u16, u16)>,
    is_tty: bool,
) -> (u16, u16) {
    let (term_w, term_h) = terminal_size
        .filter(|&(w, h)| w > 0 && h > 0)
        .unwrap_or((120, 40));
    let width = if is_tty { term_w } else { 120 };
    let needed: u16 = if report_count == 0 {
        5
    } else {
        let cols = if width >= 100 { 2 } else { 1 };
        let num_rows = u16::try_from(report_count.div_ceil(cols)).unwrap_or(u16::MAX);
        let table_h = u16::try_from(report_count)
            .unwrap_or(u16::MAX)
            .saturating_add(3);
        num_rows
            .saturating_mul(10)
            .saturating_add(table_h)
            .saturating_add(1)
    };
    let height = if is_tty {
        let max_h = term_h.saturating_sub(2).max(2.min(term_h));
        needed.min(max_h)
    } else {
        needed.max(40)
    };
    (width, height)
}

pub fn print_once(reports: &[BucketReport], now: DateTime<Utc>, clock: ClockFormat) -> Result<()> {
    let is_tty = std::io::stdout().is_terminal();
    let term_size = if is_tty {
        ratatui::crossterm::terminal::size().ok()
    } else {
        None
    };
    let (w, h) = once_dimensions(reports.len(), term_size, is_tty);
    let stale_threshold = Some(crate::timer::stale_threshold_for_interval(
        crate::timer::installed_interval_minutes(),
    ));

    let mut stdout = std::io::stdout();
    if is_tty {
        let rendered = render_ansi_with_threshold(reports, now, w, h, clock, stale_threshold);
        crate::write_broken_pipe_safe(
            rendered.as_bytes(),
            "failed to write terminal dashboard",
            &mut stdout,
        )?;
    } else {
        let rendered = render_plain_with_threshold(reports, now, w, h, clock, stale_threshold);
        crate::write_line_broken_pipe_safe(
            &rendered,
            "failed to write terminal dashboard",
            &mut stdout,
        )?;
    }
    Ok(())
}

enum RefreshOutcome {
    Success(String),
    Error(String),
}

struct ShutdownWorkerGuard {
    cancel_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    child_pid: std::sync::Arc<std::sync::atomic::AtomicU32>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ShutdownWorkerGuard {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            self.cancel_flag
                .store(true, std::sync::atomic::Ordering::SeqCst);
            #[cfg(unix)]
            {
                let pid = self.child_pid.load(std::sync::atomic::Ordering::SeqCst);
                if let Ok(raw_pid) = i32::try_from(pid)
                    && raw_pid > 0
                    && let Some(rpid) = rustix::process::Pid::from_raw(raw_pid)
                {
                    let _ =
                        rustix::process::kill_process_group(rpid, rustix::process::Signal::KILL);
                }
            }
            let _ = h.join();
        }
    }
}

/// Result of an incremental reload of the samples file.
struct Reloaded {
    /// Fresh reports, or `None` when no new samples were found.
    reports: Option<Vec<BucketReport>>,
    /// Corrupt lines encountered in the newly read part of the file.
    skipped: usize,
}

fn reload_incremental(
    path: &Path,
    cursor: &mut crate::store::Cursor,
    acc: &mut Vec<Sample>,
    tight: f64,
) -> std::io::Result<Reloaded> {
    let inc = crate::store::load_from(path, *cursor)?;
    let skipped = inc.loaded.skipped;
    *cursor = inc.cursor;
    if inc.reset {
        *acc = inc.loaded.samples;
    } else if inc.loaded.samples.is_empty() {
        return Ok(Reloaded {
            reports: None,
            skipped,
        });
    } else {
        acc.extend(inc.loaded.samples);
    }
    Ok(Reloaded {
        reports: Some(crate::forecast::analyze(acc, tight)),
        skipped,
    })
}

/// Applies a reload result to the view, surfacing load errors and corrupt lines in
/// the status message. `load_error` tracks the load-error message currently shown so
/// it can be cleared once loading succeeds again. Returns whether anything visible
/// changed.
fn apply_reload(
    result: std::io::Result<Reloaded>,
    path: &Path,
    reports: &mut Vec<BucketReport>,
    state: &mut ViewState,
    load_error: &mut Option<String>,
) -> bool {
    match result {
        Ok(reloaded) => {
            let mut changed = false;
            if let Some(err) = load_error.take()
                && state.message.as_deref() == Some(err.as_str())
            {
                state.message = None;
                changed = true;
            }
            if reloaded.skipped > 0 {
                state.message = Some(format!(
                    "Skipped {} corrupt lines in {}",
                    reloaded.skipped,
                    path.display()
                ));
                changed = true;
            }
            if let Some(new_reports) = reloaded.reports {
                if state.focus.is_some_and(|idx| idx >= new_reports.len()) {
                    state.focus = None;
                }
                *reports = new_reports;
                changed = true;
            }
            changed
        }
        Err(e) => {
            let msg = format!("Failed to load {}: {e}", path.display());
            let changed = state.message.as_deref() != Some(msg.as_str());
            state.message = Some(msg.clone());
            *load_error = Some(msg);
            changed
        }
    }
}

/// How often an otherwise idle TUI repaints, so relative times ("12s ago",
/// reset countdowns) stay current without redrawing on every input poll.
const IDLE_REDRAW_INTERVAL: StdDuration = StdDuration::from_secs(1);

/// Whether the screen must be repainted: state changed since the last draw, nothing
/// has been drawn yet, or the idle repaint interval has elapsed.
fn needs_redraw(dirty: bool, last_draw: Option<Instant>, now: Instant) -> bool {
    dirty || last_draw.is_none_or(|t| now.duration_since(t) >= IDLE_REDRAW_INTERVAL)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    None,
    Quit,
    Refresh,
    OpenDashboard,
}

pub fn handle_key_event(
    state: &mut ViewState,
    code: KeyCode,
    modifiers: KeyModifiers,
    report_count: usize,
) -> KeyAction {
    if (modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c'))
        || code == KeyCode::Char('q')
    {
        return KeyAction::Quit;
    }

    if state.show_help {
        if matches!(code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('0')) {
            state.show_help = false;
        }
        return KeyAction::None;
    }

    match code {
        KeyCode::Char('?') => {
            state.show_help = true;
            KeyAction::None
        }
        KeyCode::Esc | KeyCode::Char('0') => {
            state.focus = None;
            KeyAction::None
        }
        KeyCode::Char('t') | KeyCode::Char('w') => {
            state.time_range = state.time_range.next();
            KeyAction::None
        }
        KeyCode::Char('T') | KeyCode::Char('W') => {
            state.time_range = state.time_range.prev();
            KeyAction::None
        }
        KeyCode::Char('j') | KeyCode::Down | KeyCode::Tab => {
            if report_count > 0 {
                state.focus = Some(match state.focus {
                    Some(i) if i + 1 < report_count => i + 1,
                    _ => 0,
                });
            }
            KeyAction::None
        }
        KeyCode::Char('k') | KeyCode::Up | KeyCode::BackTab => {
            if report_count > 0 {
                state.focus = Some(match state.focus {
                    Some(i) if i > 0 && i < report_count => i - 1,
                    _ => report_count - 1,
                });
            }
            KeyAction::None
        }
        KeyCode::Char('r') => KeyAction::Refresh,
        KeyCode::Char('o') => KeyAction::OpenDashboard,
        KeyCode::Char(c) if ('1'..='9').contains(&c) => {
            let idx = (c as usize) - ('1' as usize);
            if idx < report_count {
                state.focus = Some(idx);
            }
            KeyAction::None
        }
        _ => KeyAction::None,
    }
}

fn write_dashboard_html(
    data_dir: &Path,
    reports: &[BucketReport],
    now: DateTime<Utc>,
    history_days: u32,
    clock: ClockFormat,
) -> std::io::Result<PathBuf> {
    let cutoff = crate::forecast::analysis_cutoff(now, history_days);
    let active: Vec<BucketReport> = reports
        .iter()
        .filter(|r| r.prognosis.last_sample >= cutoff)
        .cloned()
        .collect();
    let rendered = crate::html::render(&active, now, history_days, clock);
    let html_path = data_dir.join("dashboard.html");
    crate::html::write_atomic(&html_path, &rendered)?;
    Ok(html_path)
}

fn safe_unix_open_path(target: &Path) -> OsString {
    if target.is_relative() && target.to_string_lossy().starts_with('-') {
        PathBuf::from(".").join(target).into_os_string()
    } else {
        target.as_os_str().to_os_string()
    }
}

fn browser_open_command(os: &str, target: &Path) -> (&'static str, Vec<OsString>) {
    match os {
        "macos" => ("open", vec![safe_unix_open_path(target)]),
        "windows" => (
            "rundll32.exe",
            vec![
                OsString::from("url.dll,FileProtocolHandler"),
                target.as_os_str().to_os_string(),
            ],
        ),
        _ => ("xdg-open", vec![safe_unix_open_path(target)]),
    }
}

fn spawn_browser_command(program: &str, args: &[OsString]) -> std::io::Result<()> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn spawn_browser(target: &Path) -> std::io::Result<()> {
    let (program, args) = browser_open_command(std::env::consts::OS, target);
    spawn_browser_command(program, &args)
}

fn open_dashboard_with<F>(
    data_dir: &Path,
    reports: &[BucketReport],
    now: DateTime<Utc>,
    history_days: u32,
    clock: ClockFormat,
    launcher: F,
) -> String
where
    F: FnOnce(&Path) -> std::io::Result<()>,
{
    let html_path = match write_dashboard_html(data_dir, reports, now, history_days, clock) {
        Ok(path) => path,
        Err(e) => return format!("Failed to write dashboard HTML: {e}"),
    };
    let launch_target = std::path::absolute(&html_path).unwrap_or_else(|_| html_path.clone());
    match launcher(&launch_target) {
        Ok(()) => format!("Opened {}", html_path.display()),
        Err(e) => format!(
            "Wrote {}, but failed to open browser: {e}",
            html_path.display()
        ),
    }
}

fn open_dashboard(
    data_dir: &Path,
    reports: &[BucketReport],
    now: DateTime<Utc>,
    history_days: u32,
    clock: ClockFormat,
) -> String {
    open_dashboard_with(data_dir, reports, now, history_days, clock, spawn_browser)
}

pub fn run<P: AsRef<Path>>(
    data_dir: &Path,
    tight: f64,
    agy_bin: P,
    clock: ClockFormat,
) -> Result<()> {
    run_with_history(data_dir, tight, agy_bin, clock, 30)
}

pub fn run_with_history<P: AsRef<Path>>(
    data_dir: &Path,
    tight: f64,
    agy_bin: P,
    clock: ClockFormat,
    history_days: u32,
) -> Result<()> {
    let agy_bin = agy_bin.as_ref();
    let mut terminal = ratatui::try_init()?;
    let result = (|| -> Result<()> {
        let samples_path = data_dir.join("samples.jsonl");
        let mut last_reload = Instant::now() - StdDuration::from_secs(60);
        let mut reports: Vec<BucketReport> = Vec::new();
        let mut state = ViewState {
            clock,
            stale_threshold: Some(crate::timer::stale_threshold_for_interval(
                crate::timer::installed_interval_minutes(),
            )),
            ..Default::default()
        };
        let mut cursor = crate::store::Cursor::default();
        let mut accumulated_samples: Vec<Sample> = Vec::new();

        let (refresh_tx, refresh_rx) = std::sync::mpsc::channel::<RefreshOutcome>();
        let mut is_refreshing = false;
        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let child_pid = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let mut worker_guard = ShutdownWorkerGuard {
            cancel_flag: cancel_flag.clone(),
            child_pid: child_pid.clone(),
            handle: None,
        };

        let mut dirty = true;
        let mut last_draw: Option<Instant> = None;
        let mut load_error: Option<String> = None;

        loop {
            while let Ok(outcome) = refresh_rx.try_recv() {
                dirty = true;
                is_refreshing = false;
                if let Some(h) = worker_guard.handle.take() {
                    let _ = h.join();
                }
                match outcome {
                    RefreshOutcome::Success(msg) => {
                        state.message = Some(msg);
                        let result = reload_incremental(
                            &samples_path,
                            &mut cursor,
                            &mut accumulated_samples,
                            tight,
                        );
                        apply_reload(
                            result,
                            &samples_path,
                            &mut reports,
                            &mut state,
                            &mut load_error,
                        );
                        if load_error.is_none()
                            && let Err(e) = write_dashboard_html(
                                data_dir,
                                &reports,
                                Utc::now(),
                                history_days,
                                state.clock,
                            )
                        {
                            state.message = Some(format!(
                                "Refreshed, but failed to update dashboard.html: {e}"
                            ));
                        }
                        last_reload = Instant::now();
                    }
                    RefreshOutcome::Error(err) => {
                        state.message = Some(err);
                    }
                }
            }

            if is_refreshing
                && worker_guard
                    .handle
                    .as_ref()
                    .is_some_and(|h| h.is_finished())
            {
                if let Some(h) = worker_guard.handle.take()
                    && h.join().is_err()
                {
                    state.message = Some("Refresh worker panicked".to_string());
                }
                is_refreshing = false;
                dirty = true;
            }

            let now_instant = Instant::now();
            if now_instant.duration_since(last_reload) >= StdDuration::from_secs(30) {
                let result =
                    reload_incremental(&samples_path, &mut cursor, &mut accumulated_samples, tight);
                dirty |= apply_reload(
                    result,
                    &samples_path,
                    &mut reports,
                    &mut state,
                    &mut load_error,
                );
                last_reload = now_instant;
            }

            if needs_redraw(dirty, last_draw, now_instant) {
                let now_utc = Utc::now();
                terminal.draw(|f| draw(f, &reports, &state, now_utc))?;
                dirty = false;
                last_draw = Some(now_instant);
            }

            let event = if event::poll(StdDuration::from_millis(250))? {
                Some(event::read()?)
            } else {
                None
            };
            // Any terminal event (key, resize, focus, paste) may change what is shown.
            dirty |= event.is_some();
            if let Some(Event::Key(key)) = event
                && key.kind == event::KeyEventKind::Press
            {
                match handle_key_event(&mut state, key.code, key.modifiers, reports.len()) {
                    KeyAction::Quit => break,
                    KeyAction::OpenDashboard => {
                        state.message = Some(open_dashboard(
                            data_dir,
                            &reports,
                            Utc::now(),
                            history_days,
                            state.clock,
                        ));
                    }
                    KeyAction::Refresh => {
                        if is_refreshing {
                            state.message = Some("Refresh already in progress...".to_string());
                        } else {
                            is_refreshing = true;
                            state.message = Some("Refreshing in background...".to_string());
                            let tx = refresh_tx.clone();
                            let agy = agy_bin.to_path_buf();
                            let sp = samples_path.clone();
                            let thread_cancel = cancel_flag.clone();
                            let thread_child_pid = child_pid.clone();
                            thread_cancel.store(false, std::sync::atomic::Ordering::SeqCst);
                            thread_child_pid.store(0, std::sync::atomic::Ordering::SeqCst);
                            worker_guard.handle = Some(std::thread::spawn(move || {
                                let outcome =
                                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                        || match crate::source::fetch_with_timeout_and_cancel(
                                            &agy,
                                            std::time::Duration::from_secs(25),
                                            Some(&thread_cancel),
                                            Some(&thread_child_pid),
                                        ) {
                                            Ok(json) => {
                                                match crate::source::parse_usage(&json, Utc::now())
                                                {
                                                    Ok(samples) => {
                                                        if samples.is_empty() {
                                                            RefreshOutcome::Error(
                                                            "No enabled quota buckets in agy output"
                                                                .to_string(),
                                                        )
                                                        } else if let Err(e) =
                                                            crate::store::append(&sp, &samples)
                                                        {
                                                            RefreshOutcome::Error(format!(
                                                                "Error appending samples: {}",
                                                                e
                                                            ))
                                                        } else {
                                                            RefreshOutcome::Success(
                                                                "Refreshed successfully"
                                                                    .to_string(),
                                                            )
                                                        }
                                                    }
                                                    Err(e) => RefreshOutcome::Error(format!(
                                                        "Error parsing: {}",
                                                        e
                                                    )),
                                                }
                                            }
                                            Err(e) => RefreshOutcome::Error(format!(
                                                "Error fetching: {}",
                                                e
                                            )),
                                        },
                                    )) {
                                        Ok(res) => res,
                                        Err(_) => RefreshOutcome::Error(
                                            "Refresh worker panicked".to_string(),
                                        ),
                                    };
                                let _ = tx.send(outcome);
                            }));
                        }
                    }
                    KeyAction::None => {}
                }
            }
        }
        Ok(())
    })();
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forecast::{BucketReport, analyze};
    use chrono::{TimeZone, Utc};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn make_test_reports() -> Vec<BucketReport> {
        let fixture = include_str!("../tests/fixtures/usage.json");
        let t1 = Utc.with_ymd_and_hms(2026, 10, 11, 16, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 10, 11, 17, 0, 0).unwrap();
        let mut s1 = crate::source::parse_usage(fixture, t1).unwrap();
        let mut s2 = crate::source::parse_usage(fixture, t2).unwrap();
        for s in &mut s2 {
            s.remaining -= 0.02;
        }
        s1.append(&mut s2);
        analyze(&s1, 0.10)
    }

    #[test]
    fn renders_titles_and_table() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let text = render_plain(&reports, now, 120, 40, ClockFormat::H24);

        assert!(text.contains("Gemini Models · Weekly"));
        assert!(text.contains("Claude and GPT models · 5h"));
        assert!(text.contains("in 1d 13h"));
        assert!(text.contains("on track"));
    }

    #[test]
    fn tiny_terminal_no_panic() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let backend = TestBackend::new(20, 5);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = ViewState::default();
        let res = terminal.draw(|f| draw(f, &reports, &state, now));
        assert!(res.is_ok());
    }

    #[test]
    fn many_buckets() {
        let base_reports = make_test_reports();
        let mut reports = base_reports.clone();
        for i in 1..=2 {
            let mut rep = base_reports[0].clone();
            rep.group = format!("Extra Group {}", i);
            rep.bucket_id = format!("extra-{}", i);
            reports.push(rep);
        }
        assert_eq!(reports.len(), 6);

        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let text = render_plain(&reports, now, 120, 40, ClockFormat::H24);
        assert!(text.contains("Gemini Models · Weekly"));
        assert!(text.contains("Gemini Models · 5h"));
        assert!(text.contains("Claude and GPT models · Weekly"));
        assert!(text.contains("Claude and GPT models · 5h"));
        assert!(text.contains("Extra Group 1 · Weekly"));
        assert!(text.contains("Extra Group 2 · Weekly"));
    }

    #[test]
    fn odd_bucket_count_spans_full_width_in_two_column_grid() {
        let pro_fixture = include_str!("../tests/fixtures/usage_pro.json");
        let t1 = Utc.with_ymd_and_hms(2026, 10, 28, 22, 35, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 10, 28, 23, 35, 0).unwrap();
        let mut samples = crate::source::parse_usage(pro_fixture, t1).unwrap();
        let mut s2 = crate::source::parse_usage(pro_fixture, t2).unwrap();
        for s in &mut s2 {
            s.remaining = (s.remaining - 0.01).max(0.0);
        }
        samples.extend(s2);
        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 5);

        let now = Utc.with_ymd_and_hms(2026, 10, 28, 23, 40, 0).unwrap();
        let text = render_plain(&reports, now, 120, 40, ClockFormat::H24);

        // First two chart rows have two side-by-side 60-col boxes ("┐┌" at boundary)
        let row1_top = text
            .lines()
            .find(|l| l.contains("[1] Gemini Models"))
            .expect("row 1 top border");
        assert!(
            row1_top.contains("┐┌"),
            "expected two columns in row 1: {row1_top}"
        );

        let row2_top = text
            .lines()
            .find(|l| l.contains("[3] Claude and GPT models"))
            .expect("row 2 top border");
        assert!(
            row2_top.contains("┐┌"),
            "expected two columns in row 2: {row2_top}"
        );

        // Third chart row has a single trailing bucket ([5] Gemini 4 Argon) and must span full 120 columns
        let row3_top = text
            .lines()
            .find(|l| l.contains("[5] Gemini 4 Argon"))
            .expect("row 3 top border");
        assert!(
            !row3_top.contains("┐┌"),
            "trailing odd bucket should span full row without split columns: {row3_top}"
        );
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(row3_top),
            120,
            "trailing odd bucket top border must span full 120 columns: {row3_top}"
        );
        assert!(row3_top.starts_with('┌') && row3_top.ends_with('┐'));
    }

    #[test]
    fn disambiguates_colliding_buckets_in_grid_and_focus_views() {
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let reset = Some(now + chrono::Duration::days(5));
        let samples = vec![
            Sample {
                ts: now,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.80,
                reset_time: reset,
                disabled: false,
            },
            Sample {
                ts: now,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-argon-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.90,
                reset_time: reset,
                disabled: false,
            },
            Sample {
                ts: now,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-5h".to_string(),
                window: "5h".to_string(),
                remaining: 0.95,
                reset_time: Some(now + chrono::Duration::hours(4)),
                disabled: false,
            },
        ];
        let reports = analyze(&samples, 0.10);

        // 1. Grid view disambiguates only the colliding (group, window) pair
        let grid_text = render_plain(&reports, now, 140, 40, ClockFormat::H24);
        assert!(grid_text.contains("[1] Gemini Models · Weekly (gemini-argon-weekly)"));
        assert!(grid_text.contains("[2] Gemini Models · Weekly (gemini-weekly)"));
        assert!(grid_text.contains("[1] Gemini Models (gemini-argon-weekly)"));
        assert!(grid_text.contains("[2] Gemini Models (gemini-weekly)"));
        // Negative boundary: non-colliding 5h bucket in the same group is not suffixed
        assert!(grid_text.contains("[3] Gemini Models · 5h  95% left"));
        assert!(!grid_text.contains("Gemini Models · 5h (gemini-5h)"));
        assert!(!grid_text.contains("Gemini Models (gemini-5h)"));

        // 2. Focus view on bucket 1 preserves the collision disambiguation
        let backend = TestBackend::new(140, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = ViewState {
            focus: Some(0),
            ..Default::default()
        };
        terminal.draw(|f| draw(f, &reports, &state, now)).unwrap();
        let buffer = terminal.backend().buffer();
        let mut focus_text = String::new();
        for y in 0..40 {
            for x in 0..140 {
                focus_text.push_str(buffer[(x, y)].symbol());
            }
            focus_text.push('\n');
        }
        assert!(focus_text.contains("[1] Gemini Models · Weekly (gemini-argon-weekly)"));
        assert!(focus_text.contains("[1] Gemini Models (gemini-argon-weekly)"));
    }

    #[test]
    fn empty_state() {
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let text = render_plain(&[], now, 120, 40, ClockFormat::H24);
        assert!(text.contains("install-timer"));
    }

    #[test]
    fn focus_shows_one() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = ViewState {
            focus: Some(1),
            message: None,
            is_once: false,
            ..Default::default()
        };
        terminal.draw(|f| draw(f, &reports, &state, now)).unwrap();

        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..40 {
            for x in 0..120 {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }

        assert!(text.contains("Gemini Models · 5h"));
        assert!(!text.contains("Gemini Models · Weekly"));
        assert!(!text.contains("Claude and GPT models · Weekly"));
        assert!(!text.contains("Claude and GPT models · 5h"));

        // Negative boundary: out-of-range focus_idx in draw_table renders zero rows
        terminal
            .draw(|f| draw_table(f, &reports, f.area(), now, Some(5), ClockFormat::H24))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let mut table_text = String::new();
        for y in 0..40 {
            for x in 0..120 {
                table_text.push_str(buffer[(x, y)].symbol());
            }
            table_text.push('\n');
        }
        assert!(!table_text.contains("[6]"));
        assert!(!table_text.contains("Gemini Models"));
    }

    #[test]
    fn disabled_bucket_chart_and_focus_rendering() {
        let mut reports = make_test_reports();
        reports[1].prognosis.status = Status::Disabled;
        reports[1].prognosis.reset_time = None;

        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();

        // 1. In grid view:
        let text_grid = render_plain(&reports, now, 80, 24, ClockFormat::H24);
        assert!(text_grid.contains("Gemini Models · 5h  disabled"));
        assert!(text_grid.contains("Disabled (weekly limit reached)"));
        assert!(text_grid.contains("🚫 disabled"));

        // 2. In focus view on the disabled bucket:
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = ViewState {
            focus: Some(1),
            message: None,
            is_once: false,
            ..Default::default()
        };
        terminal.draw(|f| draw(f, &reports, &state, now)).unwrap();

        let buffer = terminal.backend().buffer();
        let mut text_focus = String::new();
        for y in 0..24 {
            for x in 0..80 {
                text_focus.push_str(buffer[(x, y)].symbol());
            }
            text_focus.push('\n');
        }
        assert!(text_focus.contains("Gemini Models · 5h  disabled"));
        assert!(text_focus.contains("Disabled (weekly limit reached)"));
    }

    #[test]
    fn render_plain_text() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let text = render_plain(&reports, now, 120, 40, ClockFormat::H24);
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines.len(), 40);
        assert!(text.contains("Gemini Models · Weekly"));
        assert!(!text.contains('\x1b'));
    }

    #[test]
    fn render_ansi_text() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let text = render_ansi(&reports, now, 120, 40, ClockFormat::H24);
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines.len(), 41); // 40 lines + trailing newline
        assert!(text.contains("Gemini Models · Weekly"));
        assert!(text.contains('\x1b'));
    }

    #[test]
    fn focus_badges_rendered_in_chart_and_table() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let text = render_plain(&reports, now, 120, 40, ClockFormat::H24);

        // Chart titles have [1], [2], [3], [4]
        assert!(text.contains("[1] Gemini Models · Weekly"));
        assert!(text.contains("[2] Gemini Models · 5h"));

        // Table rows have [1] Gemini Models, [2] Gemini Models
        let weekly_row = text
            .lines()
            .find(|l| l.contains("Weekly") && l.starts_with('│'))
            .expect("table row with Weekly window not found");
        assert!(
            weekly_row.contains("[1] Gemini Models"),
            "table row group name was truncated in 120x40: {}",
            weekly_row
        );
        // In 120-column view, full long group name expands and is not truncated
        assert!(
            text.contains("[3] Claude and GPT models"),
            "long group name truncated in 120x40: {}",
            text
        );

        // Verify in 80x24 terminal that table row group name and status are not truncated
        let text_80 = render_plain(&reports, now, 80, 24, ClockFormat::H24);
        let table_row_80 = text_80
            .lines()
            .find(|l| l.contains("Weekly") && l.starts_with('│'))
            .expect("table row with Weekly window not found in 80x24");
        assert!(
            table_row_80.contains("[1] Gemini Models"),
            "table row group name was truncated in 80x24 terminal:\n{}",
            table_row_80
        );
        assert!(
            table_row_80.contains("in 1d 13h"),
            "table row status was truncated in 80x24 terminal:\n{}",
            table_row_80
        );

        // Verify right border alignment and exact width in 80x24 plain text
        use unicode_width::UnicodeWidthStr;
        for line in text_80.lines() {
            if line.starts_with('│') || line.starts_with('┌') || line.starts_with('└') {
                assert_eq!(
                    line.width(),
                    80,
                    "line display width must be exactly 80:\n{}",
                    line
                );
                assert!(
                    line.ends_with('│') || line.ends_with('┐') || line.ends_with('┘'),
                    "line must end with box border character:\n{}",
                    line
                );
            }
        }

        // Verify right border alignment and exact width in 80x24 ANSI text
        let ansi_80 = render_ansi(&reports, now, 80, 24, ClockFormat::H24);
        for line in ansi_80.lines() {
            let stripped = strip_ansi(line);
            if stripped.starts_with('│') || stripped.starts_with('┌') || stripped.starts_with('└')
            {
                assert_eq!(
                    stripped.width(),
                    80,
                    "stripped ANSI line display width must be exactly 80:\n{}",
                    stripped
                );
                assert!(
                    stripped.ends_with('│') || stripped.ends_with('┐') || stripped.ends_with('┘'),
                    "stripped ANSI line must end with box border character:\n{}",
                    stripped
                );
            }
        }
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut in_escape = false;
        for c in s.chars() {
            if c == '\x1b' {
                in_escape = true;
            } else if in_escape {
                if c.is_ascii_alphabetic() {
                    in_escape = false;
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn one_shot_footer_renders_timestamp_instead_of_interactive_hints() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let text = render_plain(&reports, now, 120, 40, ClockFormat::H24);

        let local = now.with_timezone(&Local);
        assert!(text.contains(&format!(
            "agy-usage · {}",
            local.format("%Y-%m-%d %H:%M:%S")
        )));
        assert!(!text.contains("UTC"));
        assert!(!text.contains("Esc: Grid  1-9: Focus  t: Range  r: Refresh  ?: Help  q: Quit"));
    }

    #[test]
    fn one_shot_footer_follows_12h_clock() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let text = render_plain(&reports, now, 120, 40, ClockFormat::H12);

        let local = now.with_timezone(&Local);
        assert!(text.contains(&format!(
            "agy-usage · {}",
            local.format("%Y-%m-%d %I:%M:%S %p")
        )));
    }

    #[test]
    fn interactive_footer_renders_key_hints() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = ViewState {
            focus: None,
            message: None,
            is_once: false,
            ..Default::default()
        };
        terminal.draw(|f| draw(f, &reports, &state, now)).unwrap();

        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..40 {
            for x in 0..120 {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }

        assert!(text.contains("Esc: Grid  1-9: Focus  t: Range  r: Refresh  ?: Help  q: Quit"));
        assert!(text.contains("last sample 5m ago"));

        // Verify 80-column interactive footer keeps both ?: Help and last sample visible
        // across default Window range, non-default 30d range, and transient status messages
        for range in [TimeRange::Window, TimeRange::D30] {
            for msg in [
                None,
                Some("Refreshed successfully".to_string()),
                Some(
                    "Skipped 3 corrupt lines in /home/user/.local/share/agy-usage/samples.jsonl"
                        .to_string(),
                ),
            ] {
                let state_80 = ViewState {
                    time_range: range,
                    message: msg.clone(),
                    ..state.clone()
                };
                let mut term_80 = Terminal::new(TestBackend::new(80, 24)).unwrap();
                term_80.draw(|f| draw(f, &reports, &state_80, now)).unwrap();
                let buf_80 = term_80.backend().buffer();
                let mut text_80 = String::new();
                for x in 0..80 {
                    text_80.push_str(buf_80[(x, 23)].symbol());
                }
                assert!(
                    text_80.contains("?: Help") && text_80.contains("last sample 5m ago"),
                    "expected 80-col footer ({range:?}, msg={msg:?}) to keep both ?: Help and last sample, got: '{text_80}'"
                );
            }
        }
    }

    #[test]
    fn help_overlay_toggles_and_esc_precedence_preserves_focus() {
        let mut state = ViewState::default();

        // Focus bucket 2 (index 1)
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('2'), KeyModifiers::NONE, 4),
            KeyAction::None
        );
        assert_eq!(state.focus, Some(1));
        assert!(!state.show_help);

        // Toggle help overlay open with '?'
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('?'), KeyModifiers::NONE, 4),
            KeyAction::None
        );
        assert!(state.show_help);
        assert_eq!(state.focus, Some(1));

        // Negative boundary: while help modal is open, background keys (1-9, t/w, r) are ignored
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('1'), KeyModifiers::NONE, 4),
            KeyAction::None
        );
        assert_eq!(
            state.focus,
            Some(1),
            "focus must not change while help is open"
        );
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('t'), KeyModifiers::NONE, 4),
            KeyAction::None
        );
        assert_eq!(
            state.time_range,
            TimeRange::Window,
            "time_range must not change while help is open"
        );
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('r'), KeyModifiers::NONE, 4),
            KeyAction::None,
            "refresh must not trigger while help is open"
        );

        // First Esc closes the help overlay while preserving focus on bucket 2
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Esc, KeyModifiers::NONE, 4),
            KeyAction::None
        );
        assert!(!state.show_help);
        assert_eq!(state.focus, Some(1));

        // Second Esc returns from focus view to grid view
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Esc, KeyModifiers::NONE, 4),
            KeyAction::None
        );
        assert_eq!(state.focus, None);

        // Pressing '?' again opens and pressing '?' a second time closes
        handle_key_event(&mut state, KeyCode::Char('?'), KeyModifiers::NONE, 4);
        assert!(state.show_help);
        handle_key_event(&mut state, KeyCode::Char('?'), KeyModifiers::NONE, 4);
        assert!(!state.show_help);

        // Quit keys ('q' and Ctrl-C) still exit immediately even when help is open
        handle_key_event(&mut state, KeyCode::Char('?'), KeyModifiers::NONE, 4);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('q'), KeyModifiers::NONE, 4),
            KeyAction::Quit
        );
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('c'), KeyModifiers::CONTROL, 4),
            KeyAction::Quit
        );
    }

    #[test]
    fn help_overlay_renders_controls_and_legend_across_views_and_tiny_terminals() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let state = ViewState {
            show_help: true,
            ..Default::default()
        };

        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| draw(f, &reports, &state, now)).unwrap();
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..40 {
            for x in 0..120 {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("Help · Controls & Legend"));
        assert!(text.contains("Cycle chart time range (Window/24h/7d/30d/All)"));
        assert!(text.contains("Toggle this help overlay"));
        assert!(text.contains("Even linear pace"));
        assert!(text.contains("Window boundary"));
        assert!(text.contains("on track"));
        assert!(text.contains("tight"));
        assert!(text.contains("Need ≥2 samples inside the active window"));
        assert!(text.contains("Bucket inactive or weekly limit reached"));

        // Also renders over empty state and focused state, and never panics on tiny terminals
        let mut empty_term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        empty_term.draw(|f| draw(f, &[], &state, now)).unwrap();
        let empty_buf = empty_term.backend().buffer();
        let mut empty_text = String::new();
        for y in 0..24 {
            for x in 0..80 {
                empty_text.push_str(empty_buf[(x, y)].symbol());
            }
            empty_text.push('\n');
        }
        assert!(empty_text.contains("Help · Controls & Legend"));
        assert!(empty_text.contains("Bucket inactive or weekly limit reached"));

        for (w, h) in [(20, 5), (10, 3), (4, 2)] {
            let mut tiny = Terminal::new(TestBackend::new(w, h)).unwrap();
            assert!(tiny.draw(|f| draw(f, &reports, &state, now)).is_ok());
        }
    }

    #[test]
    fn test_shutdown_worker_guard_cancels_and_joins_on_drop() {
        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let child_pid = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));

        let cancel_clone = cancel_flag.clone();
        let handle = std::thread::spawn(move || {
            while !cancel_clone.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });

        {
            let _guard = ShutdownWorkerGuard {
                cancel_flag: cancel_flag.clone(),
                child_pid: child_pid.clone(),
                handle: Some(handle),
            };
            // Guard dropped here
        }

        assert!(cancel_flag.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    #[cfg(unix)]
    fn test_shutdown_worker_guard_kills_child_process_on_drop() {
        use std::os::unix::process::CommandExt;
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("10");
        cmd.process_group(0);
        let mut child = cmd.spawn().unwrap();
        let pid = child.id();

        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let child_pid = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(pid));

        let cancel_clone = cancel_flag.clone();
        let handle = std::thread::spawn(move || {
            while !cancel_clone.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });

        {
            let _guard = ShutdownWorkerGuard {
                cancel_flag: cancel_flag.clone(),
                child_pid: child_pid.clone(),
                handle: Some(handle),
            };
            // Guard dropped here - kills process group and child
        }

        // Child process should have been killed by SIGKILL
        let status = child.wait().unwrap();
        assert!(!status.success());
    }

    #[test]
    fn test_reload_incremental_behaviour() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.jsonl");

        let mut cursor = crate::store::Cursor::default();
        let mut acc = Vec::new();

        // 1. Initial load from non-existent file
        let reports = reload_incremental(&path, &mut cursor, &mut acc, 0.1).unwrap();
        assert!(reports.reports.is_none());
        assert_eq!(reports.skipped, 0);
        assert!(acc.is_empty());

        // 2. Append sample
        let s1 = Sample {
            ts: Utc.with_ymd_and_hms(2026, 10, 11, 12, 0, 0).unwrap(),
            group: "Gemini".to_string(),
            bucket_id: "b1".to_string(),
            window: "5h".to_string(),
            remaining: 0.9,
            reset_time: Some(Utc.with_ymd_and_hms(2026, 10, 11, 17, 0, 0).unwrap()),
            disabled: false,
        };
        crate::store::append(&path, std::slice::from_ref(&s1)).unwrap();

        let reports = reload_incremental(&path, &mut cursor, &mut acc, 0.1).unwrap();
        assert!(reports.reports.is_some());
        assert_eq!(acc, vec![s1.clone()]);

        // 3. No changes: returns None, keeps acc
        let reports_none = reload_incremental(&path, &mut cursor, &mut acc, 0.1).unwrap();
        assert!(reports_none.reports.is_none());
        assert_eq!(acc, vec![s1.clone()]);

        // 4. Append another sample
        let s2 = Sample {
            ts: Utc.with_ymd_and_hms(2026, 10, 11, 12, 5, 0).unwrap(),
            group: "Gemini".to_string(),
            bucket_id: "b1".to_string(),
            window: "5h".to_string(),
            remaining: 0.85,
            reset_time: Some(Utc.with_ymd_and_hms(2026, 10, 11, 17, 0, 0).unwrap()),
            disabled: false,
        };
        crate::store::append(&path, std::slice::from_ref(&s2)).unwrap();

        let reports = reload_incremental(&path, &mut cursor, &mut acc, 0.1).unwrap();
        assert!(reports.reports.is_some());
        assert_eq!(acc, vec![s1.clone(), s2.clone()]);

        // 5. Prune old sample
        crate::store::prune(&path, Utc.with_ymd_and_hms(2026, 10, 11, 12, 1, 0).unwrap()).unwrap();

        let reports = reload_incremental(&path, &mut cursor, &mut acc, 0.1).unwrap();
        assert!(reports.reports.is_some());
        assert_eq!(acc, vec![s2]);
    }

    #[test]
    fn all_status_variants_render_at_exact_terminal_width() {
        let backend = TestBackend::new(80, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 12, 0, 0).unwrap();
        let base = &make_test_reports()[0];

        let statuses = [
            Status::OnTrack,
            Status::Tight,
            Status::WillRunOut,
            Status::Collecting,
            Status::Disabled,
        ];
        let reports: Vec<BucketReport> = statuses
            .into_iter()
            .enumerate()
            .map(|(i, status)| {
                let mut rep = base.clone();
                rep.group = format!("Group {}", i + 1);
                rep.prognosis.status = status;
                if status == Status::WillRunOut {
                    rep.prognosis.empty_at = Some(now + chrono::Duration::hours(2));
                }
                rep
            })
            .collect();

        terminal
            .draw(|f| {
                draw_table(f, &reports, f.area(), now, None, ClockFormat::H24);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        use unicode_width::UnicodeWidthStr;

        let rendered_lines: Vec<String> = (0..10)
            .map(|y| {
                let mut line = String::new();
                for cell in visible_cells(buffer, y, 80) {
                    line.push_str(cell.symbol());
                }
                line
            })
            .collect();

        // 1. Verify line widths and border endings for all box lines
        for (y, line) in rendered_lines.iter().enumerate() {
            if line.starts_with('│') || line.starts_with('┌') || line.starts_with('└') {
                assert_eq!(
                    line.as_str().width(),
                    80,
                    "line at y={y} display width must be exactly 80: {line}",
                );
                assert!(
                    line.ends_with('│') || line.ends_with('┐') || line.ends_with('┘'),
                    "line at y={y} must end with box border character: {line}",
                );
            }
        }

        // 2. Directly assert that the expected status strings appear in their respective rows
        assert!(rendered_lines[2].contains("✅ on track"));
        assert!(rendered_lines[3].contains("⚠  tight"));
        assert!(rendered_lines[4].contains("❌ in 2h"));
        assert!(rendered_lines[5].contains("⏳ collecting"));
        assert!(rendered_lines[6].contains("🚫 disabled"));

        // 3. Inspect the status cells directly for Tight at y=3:
        // Column 57 has '⚠', which must have display width 1 (not wide 2),
        // followed by two single-space cells at columns 58 and 59,
        // and 'tight' starting at column 60.
        let tight_icon_cell = &buffer[(57, 3)];
        assert_eq!(tight_icon_cell.symbol(), "⚠");
        assert_eq!(
            tight_icon_cell.symbol().width(),
            1,
            "warning sign must be 1 column wide"
        );
        assert_eq!(buffer[(58, 3)].symbol(), " ");
        assert_eq!(buffer[(59, 3)].symbol(), " ");
        assert_eq!(buffer[(60, 3)].symbol(), "t");
        assert_eq!(buffer[(61, 3)].symbol(), "i");
        assert_eq!(buffer[(62, 3)].symbol(), "g");
        assert_eq!(buffer[(63, 3)].symbol(), "h");
        assert_eq!(buffer[(64, 3)].symbol(), "t");

        // 4. Compare with 2-column emoji in OnTrack (y=2) and WillRunOut (y=4):
        // '✅' at (57, 2) has display width 2, followed by ratatui reset placeholder at (58, 2),
        // space at (59, 2), and text starting at (60, 2).
        let check_cell = &buffer[(57, 2)];
        assert_eq!(check_cell.symbol(), "✅");
        assert_eq!(check_cell.symbol().width(), 2);
        assert_eq!(buffer[(59, 2)].symbol(), " ");
        assert_eq!(buffer[(60, 2)].symbol(), "o");

        let cross_cell = &buffer[(57, 4)];
        assert_eq!(cross_cell.symbol(), "❌");
        assert_eq!(cross_cell.symbol().width(), 2);
        assert_eq!(buffer[(59, 4)].symbol(), " ");
        assert_eq!(buffer[(60, 4)].symbol(), "i");
    }

    #[test]
    fn zero_rate_projection_points_and_chart_rendering() {
        let t1 = Utc.with_ymd_and_hms(2026, 10, 11, 12, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 10, 11, 13, 0, 0).unwrap();
        let reset = Utc.with_ymd_and_hms(2026, 10, 11, 17, 0, 0).unwrap();
        let samples = vec![
            Sample {
                ts: t1,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.70,
                reset_time: Some(reset),
                disabled: false,
            },
            Sample {
                ts: t2,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.70,
                reset_time: Some(reset),
                disabled: false,
            },
        ];
        let reports = analyze(&samples, 0.10);
        assert_eq!(reports.len(), 1);
        let rep = &reports[0];
        assert_eq!(rep.prognosis.rate_per_h, Some(0.0));
        assert_eq!(rep.prognosis.at_reset, Some(0.70));
        assert_eq!(rep.prognosis.empty_at, None);
        assert_eq!(rep.prognosis.status, Status::OnTrack);

        // 1. Direct dataset coordinate verification: flat horizontal projection from t2 to reset
        let pts = projection_points(rep, reset);
        assert_eq!(pts.len(), 31);
        assert_eq!(pts.first().copied(), Some((t2.timestamp() as f64, 70.0)));
        assert_eq!(pts.last().copied(), Some((reset.timestamp() as f64, 70.0)));
        for &(_x, y) in &pts {
            assert!((y - 70.0).abs() < 1e-9, "expected flat y=70.0, got {y}");
        }

        // 2. Rendered chart verification: Green projection cells must appear in the chart buffer
        let backend = TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = ViewState::default();
        terminal
            .draw(|f| draw_chart(f, rep, &reports, f.area(), Some(0), &state, t2))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let has_green_projection = (0..20)
            .flat_map(|y| (0..80).map(move |x| &buffer[(x, y)]))
            .any(|cell| cell.fg == Color::Green);
        assert!(
            has_green_projection,
            "expected Green projection braille cells in chart when rate_per_h == Some(0.0)"
        );

        // 3. Negative boundary: Status::Collecting (rate_per_h == None) omits projection
        let mut collecting_rep = rep.clone();
        collecting_rep.prognosis.rate_per_h = None;
        collecting_rep.prognosis.at_reset = None;
        collecting_rep.prognosis.status = Status::Collecting;
        assert!(projection_points(&collecting_rep, reset).is_empty());

        let mut terminal_collecting = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal_collecting
            .draw(|f| {
                draw_chart(
                    f,
                    &collecting_rep,
                    std::slice::from_ref(&collecting_rep),
                    f.area(),
                    Some(0),
                    &state,
                    t2,
                )
            })
            .unwrap();
        let buf_collecting = terminal_collecting.backend().buffer();
        let has_proj_when_collecting = (0..20)
            .flat_map(|y| (0..80).map(move |x| &buf_collecting[(x, y)]))
            .any(|cell| matches!(cell.fg, Color::Green | Color::Yellow | Color::Red));
        assert!(
            !has_proj_when_collecting,
            "Status::Collecting must not render a projection line"
        );

        // 4. Negative boundary: Exhausted bucket at 0% (empty_at == Some(last_sample)) omits degenerate 0-length projection
        let exhausted_samples = vec![
            Sample {
                ts: t1,
                remaining: 0.0,
                ..samples[0].clone()
            },
            Sample {
                ts: t2,
                remaining: 0.0,
                ..samples[1].clone()
            },
        ];
        let exhausted_reports = analyze(&exhausted_samples, 0.10);
        let exhausted_rep = &exhausted_reports[0];
        assert_eq!(exhausted_rep.prognosis.rate_per_h, Some(0.0));
        assert_eq!(exhausted_rep.prognosis.empty_at, Some(t2));
        assert!(
            projection_points(exhausted_rep, reset).is_empty(),
            "exhausted bucket with empty_at == last_sample must not emit degenerate projection points"
        );
    }

    #[test]
    fn format_time_until_and_reset_cell_variants() {
        use chrono::FixedOffset;

        let now = Utc.with_ymd_and_hms(2026, 10, 11, 12, 0, 0).unwrap();
        assert_eq!(format_time_until(now, now), "now");
        assert_eq!(
            format_time_until(now - chrono::Duration::minutes(5), now),
            "now"
        );
        assert_eq!(
            format_time_until(now + chrono::Duration::seconds(45), now),
            "in <1m"
        );
        assert_eq!(
            format_time_until(now + chrono::Duration::minutes(42), now),
            "in 42m"
        );
        assert_eq!(
            format_time_until(now + chrono::Duration::hours(3), now),
            "in 3h"
        );
        assert_eq!(
            format_time_until(
                now + chrono::Duration::hours(3) + chrono::Duration::minutes(15),
                now
            ),
            "in 3h 15m"
        );
        assert_eq!(
            format_time_until(now + chrono::Duration::days(2), now),
            "in 2d"
        );
        assert_eq!(
            format_time_until(
                now + chrono::Duration::days(2) + chrono::Duration::hours(5),
                now
            ),
            "in 2d 5h"
        );

        let tz = FixedOffset::east_opt(2 * 3600).unwrap();
        let mut rep = make_test_reports()[0].clone();
        rep.prognosis.reset_time =
            Some(now + chrono::Duration::days(2) + chrono::Duration::hours(5));
        rep.prognosis.status = Status::OnTrack;

        assert_eq!(
            format_reset_cell_with_tz(&rep, now, ClockFormat::H24, &tz),
            "in 2d 5h (19:00)"
        );
        assert_eq!(
            format_reset_cell_with_tz(&rep, now, ClockFormat::H12, &tz),
            "in 2d 5h (07:00 PM)"
        );

        // Negative boundary: elapsed reset_time renders "now" without stale clock time
        rep.prognosis.reset_time = Some(now - chrono::Duration::minutes(10));
        assert_eq!(
            format_reset_cell_with_tz(&rep, now, ClockFormat::H24, &tz),
            "now"
        );

        // Negative boundary: Status::Disabled returns "—" even if reset_time is Some
        rep.prognosis.reset_time = Some(now + chrono::Duration::hours(3));
        rep.prognosis.status = Status::Disabled;
        assert_eq!(
            format_reset_cell_with_tz(&rep, now, ClockFormat::H24, &tz),
            "—"
        );

        // Negative boundary: reset_time == None returns "—"
        rep.prognosis.status = Status::Collecting;
        rep.prognosis.reset_time = None;
        assert_eq!(
            format_reset_cell_with_tz(&rep, now, ClockFormat::H24, &tz),
            "—"
        );
    }

    #[test]
    fn wide_table_renders_resets_column_while_80_col_preserves_invariant() {
        let mut reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();

        // Wide 120x40 renders Resets column in both 24h and 12h formats
        for clock in [ClockFormat::H24, ClockFormat::H12] {
            let text_120 = render_plain(&reports, now, 120, 40, clock);
            assert!(
                text_120.contains("Resets"),
                "expected Resets header in 120x40 table:\n{text_120}"
            );
            let expected_cell = format_reset_cell(&reports[0], now, clock);
            assert!(
                text_120.contains(&expected_cell),
                "expected reset cell '{expected_cell}' in 120x40 table:\n{text_120}"
            );
        }

        // Disabled bucket in wide table renders "—" in Resets column
        reports[1].prognosis.status = Status::Disabled;
        reports[1].prognosis.reset_time = None;
        let text_dis = render_plain(&reports, now, 120, 40, ClockFormat::H24);
        assert!(text_dis.contains("🚫 disabled"));

        // Narrow 80x24 omits Resets table column to preserve 80-col invariant,
        // while surfacing reset countdown & clock time in the 80-col chart title.
        let text_80 = render_plain(&reports, now, 80, 24, ClockFormat::H24);
        let expected_chart_reset = format!(
            "resets {}",
            format_reset_cell(&reports[0], now, ClockFormat::H24)
        );
        assert!(
            text_80.contains(&expected_chart_reset),
            "expected 80-col chart title to contain '{expected_chart_reset}':\n{text_80}"
        );
    }

    #[test]
    fn time_range_cycles_through_all_variants() {
        let r0 = TimeRange::default();
        assert_eq!(r0, TimeRange::Window);
        assert_eq!(r0.label(), "Window");

        let r1 = r0.next();
        assert_eq!(r1, TimeRange::H24);
        assert_eq!(r1.label(), "24h");

        let r2 = r1.next();
        assert_eq!(r2, TimeRange::D7);
        assert_eq!(r2.label(), "7d");

        let r3 = r2.next();
        assert_eq!(r3, TimeRange::D30);
        assert_eq!(r3.label(), "30d");

        let r4 = r3.next();
        assert_eq!(r4, TimeRange::All);
        assert_eq!(r4.label(), "All");

        assert_eq!(r4.next(), TimeRange::Window);
    }

    #[test]
    fn chart_viewport_filters_history_and_clamps_clock_skew() {
        let now = Utc.with_ymd_and_hms(2026, 10, 15, 12, 0, 0).unwrap();
        let reset = now + chrono::Duration::days(5);
        // Samples at -36h, -12h, -1h, and 0h on a weekly bucket
        let samples = vec![
            Sample {
                ts: now - chrono::Duration::hours(36),
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.95,
                reset_time: Some(reset),
                disabled: false,
            },
            Sample {
                ts: now - chrono::Duration::hours(12),
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.85,
                reset_time: Some(reset),
                disabled: false,
            },
            Sample {
                ts: now - chrono::Duration::hours(1),
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.80,
                reset_time: Some(reset),
                disabled: false,
            },
            Sample {
                ts: now,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.78,
                reset_time: Some(reset),
                disabled: false,
            },
        ];
        let rep = &analyze(&samples, 0.10)[0];

        // H24 on a weekly bucket retains the 3 samples within the last 24h (-12h, -1h, 0h)
        // and excludes the -36h sample.
        let vp_24h = chart_viewport(rep, TimeRange::H24).unwrap();
        assert_eq!(vp_24h.actual_pts.len(), 3);
        assert_eq!(
            vp_24h.actual_pts[0].0,
            (now - chrono::Duration::hours(12)).timestamp() as f64
        );

        // D7 retains all 4 samples
        let vp_7d = chart_viewport(rep, TimeRange::D7).unwrap();
        assert_eq!(vp_7d.actual_pts.len(), 4);

        // Clock skew: single sample earlier than window_start clamps x_min to last_sample
        let skewed_sample = Sample {
            ts: now - chrono::Duration::hours(10),
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-5h".to_string(),
            window: "5h".to_string(),
            remaining: 0.90,
            reset_time: Some(now + chrono::Duration::hours(5)),
            disabled: false,
        };
        let skewed_rep = &analyze(std::slice::from_ref(&skewed_sample), 0.10)[0];
        let vp_win = chart_viewport(skewed_rep, TimeRange::Window).unwrap();
        assert!(vp_win.x_min <= skewed_sample.ts.timestamp() as f64);
    }

    #[test]
    fn chart_viewport_suppresses_5h_boundaries_above_48h_but_keeps_weekly() {
        let now = Utc.with_ymd_and_hms(2026, 10, 20, 12, 0, 0).unwrap();
        let b_recent = now - chrono::Duration::hours(6);
        let b_3d = now - chrono::Duration::days(3);

        // 1. 5h bucket with boundaries at -3d and -6h
        let mut rep_5h = make_test_reports()[1].clone();
        rep_5h.window = "5h".to_string();
        rep_5h.window_start = Some(now - chrono::Duration::hours(3));
        rep_5h.prognosis.last_sample = now;
        rep_5h.prognosis.reset_time = Some(now + chrono::Duration::hours(2));
        rep_5h.boundaries = vec![b_3d, b_recent];

        let vp_5h_24h = chart_viewport(&rep_5h, TimeRange::H24).unwrap();
        assert!(vp_5h_24h.show_boundaries);
        assert_eq!(vp_5h_24h.boundary_xs, vec![b_recent.timestamp() as f64]);

        for wide in [TimeRange::D7, TimeRange::D30, TimeRange::All] {
            let vp = chart_viewport(&rep_5h, wide).unwrap();
            assert!(
                !vp.show_boundaries,
                "5h bucket must suppress boundaries on {:?}",
                wide
            );
            assert!(vp.boundary_xs.is_empty());
        }

        // 2. Weekly bucket keeps boundaries on D7, D30, and All
        let mut rep_weekly = make_test_reports()[0].clone();
        rep_weekly.window = "weekly".to_string();
        rep_weekly.window_start = Some(now - chrono::Duration::days(2));
        rep_weekly.prognosis.last_sample = now;
        rep_weekly.prognosis.reset_time = Some(now + chrono::Duration::days(5));
        rep_weekly.boundaries = vec![b_3d, b_recent];

        for wide in [TimeRange::D7, TimeRange::D30, TimeRange::All] {
            let vp = chart_viewport(&rep_weekly, wide).unwrap();
            assert!(
                vp.show_boundaries,
                "weekly bucket must preserve boundaries on {:?}",
                wide
            );
            assert!(!vp.boundary_xs.is_empty());
        }

        // 3. Other short windows (< 24h, e.g. 12h) suppress boundaries on D7+, while daily (>= 24h) keeps them
        let mut rep_12h = rep_5h.clone();
        rep_12h.window = "12h".to_string();
        assert!(
            !chart_viewport(&rep_12h, TimeRange::D7)
                .unwrap()
                .show_boundaries
        );

        let mut rep_daily = rep_weekly.clone();
        rep_daily.window = "daily".to_string();
        let vp_daily_7d = chart_viewport(&rep_daily, TimeRange::D7).unwrap();
        assert!(vp_daily_7d.show_boundaries);
        assert!(!vp_daily_7d.boundary_xs.is_empty());
    }

    #[test]
    fn non_default_time_range_renders_in_chart_title_and_status_bar() {
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();

        let state_24h = ViewState {
            time_range: TimeRange::H24,
            ..Default::default()
        };
        terminal
            .draw(|f| draw(f, &reports, &state_24h, now))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..40 {
            for x in 0..120 {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("[1] Gemini Models · Weekly [24h]"));
        assert!(text.contains("t: Range (24h)"));

        // Negative boundary: default Window range omits [Window] badge from chart title
        let text_default = render_plain(&reports, now, 120, 40, ClockFormat::H24);
        assert!(!text_default.contains("[Window]"));
    }

    #[test]
    fn needs_redraw_only_when_dirty_or_idle_interval_elapsed() {
        let t0 = Instant::now();
        assert!(needs_redraw(false, None, t0), "first frame must draw");
        assert!(needs_redraw(true, Some(t0), t0), "dirty state must draw");
        assert!(!needs_redraw(false, Some(t0), t0));
        assert!(!needs_redraw(
            false,
            Some(t0),
            t0 + IDLE_REDRAW_INTERVAL - StdDuration::from_millis(1)
        ));
        assert!(needs_redraw(false, Some(t0), t0 + IDLE_REDRAW_INTERVAL));
    }

    #[test]
    fn chart_viewport_binary_search_matches_linear_filter() {
        let now = Utc.with_ymd_and_hms(2026, 10, 20, 12, 0, 0).unwrap();
        let reset = now + chrono::Duration::days(3);
        // 40 days of irregular samples, with duplicate timestamps.
        let mut samples = Vec::new();
        let mut ts = now - chrono::Duration::days(40);
        let mut i = 0i64;
        while ts <= now {
            for _ in 0..(1 + i % 3 / 2) {
                samples.push(Sample {
                    ts,
                    group: "G".to_string(),
                    bucket_id: "g-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining: 0.9 - (i % 50) as f64 / 100.0,
                    reset_time: Some(reset),
                    disabled: false,
                });
            }
            ts += chrono::Duration::seconds(173 + (i * 37) % 600);
            i += 1;
        }
        let rep = &analyze(&samples, 0.10)[0];
        for range in [
            TimeRange::H24,
            TimeRange::D7,
            TimeRange::D30,
            TimeRange::All,
        ] {
            let vp = chart_viewport(rep, range).unwrap();
            let expected: Vec<(f64, f64)> = rep
                .history
                .iter()
                .map(|s| (s.ts.timestamp() as f64, s.remaining * 100.0))
                .filter(|&(x, _)| x >= vp.x_min && x <= vp.x_max)
                .collect();
            assert!(!expected.is_empty(), "{range:?}");
            assert_eq!(vp.actual_pts, expected, "{range:?}");
        }
        // Samples outside the 24h range are excluded.
        let vp = chart_viewport(rep, TimeRange::H24).unwrap();
        assert!(vp.actual_pts.len() < rep.history.len());
    }

    #[test]
    fn chart_viewport_stale_bucket_starts_at_first_sample_in_range() {
        let now = Utc.with_ymd_and_hms(2026, 10, 20, 12, 0, 0).unwrap();
        // Reset is 5 days after the last sample, so `end - 24h` is past the last
        // sample and the range is anchored on the history instead.
        let reset = now + chrono::Duration::days(5);
        let samples: Vec<Sample> = (0..=48)
            .map(|h| Sample {
                ts: now - chrono::Duration::hours(48 - h) + chrono::Duration::seconds(7),
                group: "G".to_string(),
                bucket_id: "g-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.5,
                reset_time: Some(reset),
                disabled: false,
            })
            .collect();
        let rep = &analyze(&samples, 0.10)[0];
        let vp = chart_viewport(rep, TimeRange::H24).unwrap();
        let last = rep.prognosis.last_sample.timestamp() as f64;
        let naive = rep
            .history
            .iter()
            .map(|s| s.ts.timestamp() as f64)
            .find(|&t| t >= last - 86_400.0)
            .unwrap();
        assert_eq!(vp.x_min, naive);
        assert_eq!(vp.actual_pts.len(), 25);
    }

    fn acc_sample() -> Sample {
        Sample {
            ts: Utc.with_ymd_and_hms(2026, 10, 11, 12, 0, 0).unwrap(),
            group: "Gemini".to_string(),
            bucket_id: "b1".to_string(),
            window: "5h".to_string(),
            remaining: 0.9,
            reset_time: Some(Utc.with_ymd_and_hms(2026, 10, 11, 17, 0, 0).unwrap()),
            disabled: false,
        }
    }

    #[test]
    fn reload_surfaces_load_errors_and_corrupt_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.jsonl");
        let mut cursor = crate::store::Cursor::default();
        let mut acc = Vec::new();
        let mut reports = make_test_reports();
        let mut state = ViewState::default();
        let mut load_error = None;

        // A directory in place of the samples file is a load error, not "no data".
        std::fs::create_dir(&path).unwrap();
        let result = reload_incremental(&path, &mut cursor, &mut acc, 0.1);
        assert!(result.is_err());
        assert!(apply_reload(
            result,
            &path,
            &mut reports,
            &mut state,
            &mut load_error
        ));
        let msg = state.message.clone().unwrap();
        assert!(msg.starts_with("Failed to load"), "{msg}");
        assert_eq!(reports, make_test_reports(), "reports kept on error");
        // Repeating the same error does not force a repaint.
        let again = reload_incremental(&path, &mut cursor, &mut acc, 0.1);
        assert!(!apply_reload(
            again,
            &path,
            &mut reports,
            &mut state,
            &mut load_error
        ));

        // Recovery without new data still clears the stale error.
        std::fs::remove_dir(&path).unwrap();
        let result = reload_incremental(&path, &mut cursor, &mut acc, 0.1);
        assert!(apply_reload(
            result,
            &path,
            &mut reports,
            &mut state,
            &mut load_error
        ));
        assert_eq!(state.message, None);
        assert_eq!(load_error, None);

        // An unrelated message is never cleared by a successful reload.
        state.message = Some("Refreshed successfully".to_string());
        let result = reload_incremental(&path, &mut cursor, &mut acc, 0.1);
        assert!(!apply_reload(
            result,
            &path,
            &mut reports,
            &mut state,
            &mut load_error
        ));
        assert_eq!(state.message.as_deref(), Some("Refreshed successfully"));

        // The file appears with one valid sample: reports are replaced.
        let sample = acc_sample();
        crate::store::append(&path, std::slice::from_ref(&sample)).unwrap();
        let result = reload_incremental(&path, &mut cursor, &mut acc, 0.1);
        assert!(apply_reload(
            result,
            &path,
            &mut reports,
            &mut state,
            &mut load_error
        ));
        let loaded_reports = reports.clone();
        assert_eq!(loaded_reports.len(), 1);
        assert_eq!(acc, vec![sample]);

        // Only corrupt lines appended: no new reports, but the user is told.
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            f.write_all(b"{bad\n{also bad\n").unwrap();
        }
        let result = reload_incremental(&path, &mut cursor, &mut acc, 0.1).unwrap();
        assert_eq!(result.skipped, 2);
        assert!(result.reports.is_none());
        assert!(apply_reload(
            Ok(result),
            &path,
            &mut reports,
            &mut state,
            &mut load_error
        ));
        assert!(
            state
                .message
                .as_deref()
                .unwrap()
                .starts_with("Skipped 2 corrupt lines"),
            "{:?}",
            state.message
        );
        assert_eq!(reports, loaded_reports);

        // Nothing new: nothing changes.
        let result = reload_incremental(&path, &mut cursor, &mut acc, 0.1);
        let before = state.message.clone();
        assert!(!apply_reload(
            result,
            &path,
            &mut reports,
            &mut state,
            &mut load_error
        ));
        assert_eq!(state.message, before);
    }

    #[test]
    fn chart_viewport_renders_smoothed_envelope_across_window_and_history_ranges() {
        let t0 = Utc.with_ymd_and_hms(2026, 10, 20, 12, 0, 0).unwrap();
        let reset = t0 + chrono::Duration::days(5);
        let mk = |min_offset: i64, remaining: f64| Sample {
            ts: t0 + chrono::Duration::minutes(min_offset),
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-weekly".to_string(),
            window: "weekly".to_string(),
            remaining,
            reset_time: Some(reset),
            disabled: false,
        };
        let samples = vec![
            mk(0, 0.5115),
            mk(5, 0.5084),  // reservation hold dip
            mk(10, 0.5113), // refund
            mk(15, 0.5083), // reservation hold dip
            mk(20, 0.5111), // refund
            mk(25, 0.5108), // steady burn
        ];
        let rep = &analyze(&samples, 0.10)[0];

        let expected_ys: Vec<f64> = [0.5115, 0.5113, 0.5113, 0.5111, 0.5111, 0.5108]
            .into_iter()
            .map(|r| r * 100.0)
            .collect();
        for range in [TimeRange::Window, TimeRange::H24, TimeRange::D7] {
            let vp = chart_viewport(rep, range).unwrap();
            let ys: Vec<f64> = vp.actual_pts.iter().map(|&(_, y)| y).collect();
            assert_eq!(
                ys, expected_ys,
                "expected smoothed non-increasing actual_pts for {range:?}"
            );
            for pair in ys.windows(2) {
                assert!(
                    pair[0] >= pair[1],
                    "upward jitter remained in {range:?}: {ys:?}"
                );
            }
        }

        // Projection line starts from the latest actual sample (51.08%), matching raw remaining_now.
        let proj = projection_points(rep, reset);
        assert_eq!(proj.first().map(|&(_, y)| y), Some(0.5108 * 100.0));
    }

    #[test]
    fn once_dimensions_handles_narrow_short_tall_empty_and_non_tty() {
        // Tall narrow terminal (80x60) with 4 buckets uses 1 col (4 rows) and exceeds old 36-row cap
        assert_eq!(once_dimensions(4, Some((80, 60)), true), (80, 48));

        // Tall wide terminal (120x60) with 6 buckets (3 rows) is not truncated at 36
        assert_eq!(once_dimensions(6, Some((120, 60)), true), (120, 40));

        // Tall wide terminal (120x80) with 10 buckets (5 rows) gets full height
        assert_eq!(once_dimensions(10, Some((120, 80)), true), (120, 64));

        // Short terminal (120x24) gracefully caps to terminal_height - 2
        assert_eq!(once_dimensions(6, Some((120, 24)), true), (120, 22));

        // Very short terminal (80x10) caps to 8 instead of clamping up to 10
        assert_eq!(once_dimensions(4, Some((80, 10)), true), (80, 8));

        // Very narrow terminal (60x40) keeps terminal width 60 instead of overflowing at 80
        assert_eq!(once_dimensions(4, Some((60, 40)), true), (60, 38));

        // Tiny 2-row terminal stays positive and within bounds
        assert_eq!(once_dimensions(4, Some((40, 2)), true), (40, 2));

        // Empty reports in TTY needs only 5 rows, not clamped up to 10
        assert_eq!(once_dimensions(0, Some((120, 40)), true), (120, 5));

        // Missing or zero terminal size falls back to (120, 40) bounds
        assert_eq!(once_dimensions(4, None, true), (120, 28));
        assert_eq!(once_dimensions(4, Some((0, 0)), true), (120, 28));

        // Non-TTY defaults stay compatible with 120x40 for <=4 buckets and expand for many buckets
        assert_eq!(once_dimensions(0, None, false), (120, 40));
        assert_eq!(once_dimensions(4, Some((80, 24)), false), (120, 40));
        assert_eq!(once_dimensions(8, None, false), (120, 52));
    }

    #[test]
    fn chart_axis_ticks_dimension_gated_and_clock_formatted() {
        use chrono::FixedOffset;

        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let short_rep = &reports[1]; // 5h bucket (81% left, span <= 24h)
        let weekly_rep = &reports[0]; // weekly bucket (77% left, span > 24h)

        let render_chart_rows =
            |rep: &BucketReport, w: u16, h: u16, clock: ClockFormat| -> String {
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                let state = ViewState {
                    clock,
                    ..Default::default()
                };
                terminal
                    .draw(|f| draw_chart(f, rep, &reports, f.area(), Some(0), &state, now))
                    .unwrap();
                let buf = terminal.backend().buffer();
                let mut body = String::new();
                for y in 1..h.saturating_sub(1) {
                    for x in 0..w {
                        body.push_str(buf[(x, y)].symbol());
                    }
                    body.push('\n');
                }
                body
            };

        // 1. At exact threshold (44x10): Y-axis (0%, 50%, 100%) and X-axis ticks render for H24 and H12
        for (rep, label_kind) in [(short_rep, "5h"), (weekly_rep, "weekly")] {
            let vp = chart_viewport(rep, TimeRange::Window).unwrap();
            let x_mid = (vp.x_min + vp.x_max) / 2.0;
            let span = (vp.x_max - vp.x_min).max(0.0);

            for clock in [ClockFormat::H24, ClockFormat::H12] {
                let body = render_chart_rows(rep, 44, 10, clock);
                assert!(
                    body.contains("0%") && body.contains("50%") && body.contains("100%"),
                    "expected Y ticks at 44x10 ({label_kind}, {clock:?}):\n{body}"
                );
                for ts in [vp.x_min, x_mid, vp.x_max] {
                    let expected = format_axis_ts_with_tz(ts, span, 44, clock, &Local);
                    assert!(
                        body.contains(&expected),
                        "expected X tick '{expected}' at 44x10 ({label_kind}, {clock:?}):\n{body}"
                    );
                }
                if clock == ClockFormat::H12 {
                    assert!(
                        body.contains("AM") || body.contains("PM"),
                        "expected AM/PM in H12 X ticks at 44x10 ({label_kind}):\n{body}"
                    );
                } else {
                    assert!(
                        !body.contains("AM") && !body.contains("PM"),
                        "unexpected AM/PM in H24 X ticks at 44x10 ({label_kind}):\n{body}"
                    );
                }
            }
        }

        // 2. Negative boundary: width < 44 (43x10) and height < 10 (44x9) suppress all axis tick labels
        for (w, h) in [(43, 10), (44, 9), (60, 9)] {
            for clock in [ClockFormat::H24, ClockFormat::H12] {
                let body = render_chart_rows(short_rep, w, h, clock);
                assert!(
                    !body.contains("0%") && !body.contains("50%") && !body.contains("100%"),
                    "axis Y ticks must be suppressed at {w}x{h} ({clock:?}):\n{body}"
                );
                let vp = chart_viewport(short_rep, TimeRange::Window).unwrap();
                let start_lbl =
                    format_axis_ts_with_tz(vp.x_min, vp.x_max - vp.x_min, w, clock, &Local);
                assert!(
                    !body.contains(&start_lbl),
                    "axis X tick '{start_lbl}' must be suppressed at {w}x{h} ({clock:?}):\n{body}"
                );
            }
        }

        // 3. Deterministic FixedOffset formatting verification for <=24h, >24h wide, >24h compact, and non-finite
        let tz = FixedOffset::east_opt(0).unwrap();
        let ts = Utc
            .with_ymd_and_hms(2026, 10, 11, 19, 18, 0)
            .unwrap()
            .timestamp() as f64;
        assert_eq!(
            format_axis_ts_with_tz(ts, 5.0 * 3600.0, 44, ClockFormat::H24, &tz),
            "19:18"
        );
        assert_eq!(
            format_axis_ts_with_tz(ts, 5.0 * 3600.0, 44, ClockFormat::H12, &tz),
            "07:18 PM"
        );
        assert_eq!(
            format_axis_ts_with_tz(ts, 7.0 * 86400.0, 60, ClockFormat::H24, &tz),
            "10-11 19:18"
        );
        assert_eq!(
            format_axis_ts_with_tz(ts, 7.0 * 86400.0, 60, ClockFormat::H12, &tz),
            "10-11 07:18 PM"
        );
        assert_eq!(
            format_axis_ts_with_tz(ts, 7.0 * 86400.0, 44, ClockFormat::H12, &tz),
            "10-11 07PM"
        );
        assert_eq!(
            format_axis_ts_with_tz(f64::NAN, 3600.0, 60, ClockFormat::H24, &tz),
            ""
        );

        // 4. 2x2 grid at 122x27 (screenshot size) keeps bottom 9-row charts tick-free and clean
        let text_122 = render_plain(&reports, now, 122, 27, ClockFormat::H24);
        assert!(text_122.contains("[1] Gemini Models · Weekly"));
        assert!(text_122.contains("[3] Claude and GPT models · Weekly"));
    }

    #[test]
    fn time_range_prev_cycles_backward_and_inverts_next() {
        let all = [
            TimeRange::Window,
            TimeRange::H24,
            TimeRange::D7,
            TimeRange::D30,
            TimeRange::All,
        ];
        for r in all {
            assert_eq!(r.next().prev(), r);
            assert_eq!(r.prev().next(), r);
        }
        assert_eq!(TimeRange::Window.prev(), TimeRange::All);
        assert_eq!(TimeRange::All.prev(), TimeRange::D30);
        assert_eq!(TimeRange::D30.prev(), TimeRange::D7);
        assert_eq!(TimeRange::D7.prev(), TimeRange::H24);
        assert_eq!(TimeRange::H24.prev(), TimeRange::Window);
    }

    #[test]
    fn handle_key_event_navigation_range_backward_and_open_dashboard() {
        let mut state = ViewState::default();

        // 'T' and 'W' cycle time range backward
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('T'), KeyModifiers::SHIFT, 4),
            KeyAction::None
        );
        assert_eq!(state.time_range, TimeRange::All);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('W'), KeyModifiers::NONE, 4),
            KeyAction::None
        );
        assert_eq!(state.time_range, TimeRange::D30);

        // Forward focus navigation: j / Down / Tab
        for key in [KeyCode::Char('j'), KeyCode::Down, KeyCode::Tab] {
            state.focus = None;
            assert_eq!(
                handle_key_event(&mut state, key, KeyModifiers::NONE, 3),
                KeyAction::None
            );
            assert_eq!(state.focus, Some(0));
            handle_key_event(&mut state, key, KeyModifiers::NONE, 3);
            assert_eq!(state.focus, Some(1));
            handle_key_event(&mut state, key, KeyModifiers::NONE, 3);
            assert_eq!(state.focus, Some(2));
            handle_key_event(&mut state, key, KeyModifiers::NONE, 3);
            assert_eq!(state.focus, Some(0));
        }

        // Backward focus navigation: k / Up / BackTab
        for key in [KeyCode::Char('k'), KeyCode::Up, KeyCode::BackTab] {
            state.focus = None;
            assert_eq!(
                handle_key_event(&mut state, key, KeyModifiers::NONE, 3),
                KeyAction::None
            );
            assert_eq!(state.focus, Some(2));
            handle_key_event(&mut state, key, KeyModifiers::NONE, 3);
            assert_eq!(state.focus, Some(1));
            handle_key_event(&mut state, key, KeyModifiers::NONE, 3);
            assert_eq!(state.focus, Some(0));
            handle_key_event(&mut state, key, KeyModifiers::NONE, 3);
            assert_eq!(state.focus, Some(2));
        }

        // '0' clears focus to grid view, same as Esc
        state.focus = Some(1);
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('0'), KeyModifiers::NONE, 3),
            KeyAction::None
        );
        assert_eq!(state.focus, None);

        // Safe when report_count == 0
        for key in [
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Tab,
            KeyCode::Char('k'),
            KeyCode::Up,
            KeyCode::BackTab,
        ] {
            assert_eq!(
                handle_key_event(&mut state, key, KeyModifiers::NONE, 0),
                KeyAction::None
            );
            assert_eq!(state.focus, None);
        }

        // 'o' triggers OpenDashboard
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('o'), KeyModifiers::NONE, 3),
            KeyAction::OpenDashboard
        );

        // Negative boundary: while help is open, new keys do not fire or mutate state
        state.show_help = true;
        state.focus = Some(1);
        let saved_range = state.time_range;
        for key in [
            KeyCode::Char('T'),
            KeyCode::Char('W'),
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Tab,
            KeyCode::Char('k'),
            KeyCode::Up,
            KeyCode::BackTab,
            KeyCode::Char('o'),
        ] {
            assert_eq!(
                handle_key_event(&mut state, key, KeyModifiers::NONE, 3),
                KeyAction::None
            );
            assert!(state.show_help);
            assert_eq!(state.focus, Some(1));
            assert_eq!(state.time_range, saved_range);
        }
        // Pressing '0' closes help without dropping the current focus
        assert_eq!(
            handle_key_event(&mut state, KeyCode::Char('0'), KeyModifiers::NONE, 3),
            KeyAction::None
        );
        assert!(!state.show_help);
        assert_eq!(state.focus, Some(1));
    }

    #[test]
    fn table_index_badges_keep_brackets_at_ten_and_above() {
        let base = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let mut reports = Vec::new();
        for i in 0..12 {
            let mut rep = base[0].clone();
            rep.group = format!("Bucket {:02}", i + 1);
            rep.bucket_id = format!("bucket-{:02}", i + 1);
            reports.push(rep);
        }

        let mut term = Terminal::new(TestBackend::new(120, 20)).unwrap();
        term.draw(|f| draw_table(f, &reports, f.area(), now, None, ClockFormat::H24))
            .unwrap();
        let buf = term.backend().buffer();
        let mut grid_text = String::new();
        for y in 0..20 {
            for x in 0..120 {
                grid_text.push_str(buf[(x, y)].symbol());
            }
            grid_text.push('\n');
        }
        for idx in [1, 9, 10, 11, 12] {
            let expected = format!("[{idx}] Bucket {idx:02}");
            assert!(
                grid_text.contains(&expected),
                "missing bracketed badge '{expected}' in table:\n{grid_text}"
            );
        }

        // Focused view at index 9 ([10]) and index 11 ([12]) also retains brackets
        for (focus_idx, badge) in [(9, "[10] Bucket 10"), (11, "[12] Bucket 12")] {
            let mut focus_term = Terminal::new(TestBackend::new(120, 6)).unwrap();
            focus_term
                .draw(|f| {
                    draw_table(
                        f,
                        &reports,
                        f.area(),
                        now,
                        Some(focus_idx),
                        ClockFormat::H24,
                    )
                })
                .unwrap();
            let fbuf = focus_term.backend().buffer();
            let mut focus_text = String::new();
            for y in 0..6 {
                for x in 0..120 {
                    focus_text.push_str(fbuf[(x, y)].symbol());
                }
                focus_text.push('\n');
            }
            assert!(
                focus_text.contains(badge),
                "missing bracketed badge '{badge}' in focused table:\n{focus_text}"
            );
        }
    }

    #[test]
    fn help_modal_documents_new_controls_and_scales_height_dynamically() {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| draw_help_modal(f, f.area())).unwrap();
        let buf = terminal.backend().buffer();
        let mut lines = Vec::new();
        for y in 0..40 {
            let mut row = String::new();
            for x in 0..120 {
                row.push_str(buf[(x, y)].symbol());
            }
            lines.push(row);
        }
        let text = lines.join("\n");

        for expected in [
            "j/k, ↑/↓",
            "Tab / BackTab",
            "Esc / 0",
            "T / W",
            "o          Open HTML dashboard in browser",
            "Cycle chart time range (Window/24h/7d/30d/All)",
            "Bucket inactive or weekly limit reached",
        ] {
            assert!(
                text.contains(expected),
                "missing '{expected}' in help modal:\n{text}"
            );
        }

        // Modal height is dynamically computed (> old hardcoded 18) and centered
        let modal_rows = lines
            .iter()
            .filter(|l| l.contains('┌') || l.contains('│') || l.contains('└'))
            .count();
        assert!(
            modal_rows > 18 && modal_rows < 40,
            "expected dynamic modal height > 18, got {modal_rows}:\n{text}"
        );

        // Constrained terminal caps modal cleanly to area.height without panic
        let mut short_term = Terminal::new(TestBackend::new(80, 12)).unwrap();
        short_term.draw(|f| draw_help_modal(f, f.area())).unwrap();
        let short_buf = short_term.backend().buffer();
        let top_row: String = (0..80).map(|x| short_buf[(x, 0)].symbol()).collect();
        let bot_row: String = (0..80).map(|x| short_buf[(x, 11)].symbol()).collect();
        assert!(top_row.contains('┌') && bot_row.contains('└'));
    }

    #[test]
    fn open_dashboard_and_browser_command_helpers() {
        let p = Path::new("/tmp/agy-usage/dashboard.html");
        let (prog, args) = browser_open_command("linux", p);
        assert_eq!(prog, "xdg-open");
        assert_eq!(args, vec![OsString::from(p)]);

        let (prog, args) = browser_open_command("macos", p);
        assert_eq!(prog, "open");
        assert_eq!(args, vec![OsString::from(p)]);

        let (prog, args) = browser_open_command("windows", p);
        assert_eq!(prog, "rundll32.exe");
        assert_eq!(
            args,
            vec![
                OsString::from("url.dll,FileProtocolHandler"),
                OsString::from(p),
            ]
        );

        let leading_dash = Path::new("-dash.html");
        let (_, linux_dash_args) = browser_open_command("linux", leading_dash);
        assert_eq!(linux_dash_args, vec![OsString::from("./-dash.html")]);
        let (_, mac_dash_args) = browser_open_command("macos", leading_dash);
        assert_eq!(mac_dash_args, vec![OsString::from("./-dash.html")]);

        let (prog, args) = browser_open_command("freebsd", p);
        assert_eq!(prog, "xdg-open");
        assert_eq!(args, vec![OsString::from(p)]);

        // Happy path: writes HTML with clock & history_days and passes absolute path to launcher
        let dir = tempfile::tempdir().unwrap();
        let reports = make_test_reports();
        let now = Utc.with_ymd_and_hms(2026, 10, 11, 17, 5, 0).unwrap();
        let mut launched_path = None;
        let msg = open_dashboard_with(dir.path(), &reports, now, 7, ClockFormat::H12, |target| {
            launched_path = Some(target.to_path_buf());
            Ok(())
        });
        assert!(msg.starts_with("Opened "), "unexpected msg: {msg}");
        let html_file = dir.path().join("dashboard.html");
        assert!(html_file.exists());
        let html = std::fs::read_to_string(&html_file).unwrap();
        assert!(html.contains("\"clock\":\"12h\""));
        assert!(launched_path.unwrap().is_absolute());

        // Launcher failure surfaces gracefully in status message without panic
        let err_msg = open_dashboard_with(dir.path(), &reports, now, 30, ClockFormat::H24, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "missing opener",
            ))
        });
        assert!(err_msg.contains("failed to open browser"), "{err_msg}");
        assert!(err_msg.contains("missing opener"), "{err_msg}");

        // Write failure (data_dir is an existing regular file) returns error without invoking launcher
        let bad_dir = dir.path().join("not_a_dir");
        std::fs::write(&bad_dir, "file").unwrap();
        let mut called = false;
        let write_err = open_dashboard_with(&bad_dir, &reports, now, 30, ClockFormat::H24, |_| {
            called = true;
            Ok(())
        });
        assert!(!called);
        assert!(
            write_err.starts_with("Failed to write dashboard HTML:"),
            "{write_err}"
        );

        // Missing browser binary fails cleanly
        let spawn_err = spawn_browser_command(
            "definitely-nonexistent-browser-binary-for-agy-test",
            &[OsString::from(html_file.as_os_str())],
        );
        assert!(spawn_err.is_err());
    }

    #[test]
    fn non_disabled_collecting_bucket_without_reset_time_renders_chart_block_and_zero_closes_help()
    {
        let t0 = Utc.with_ymd_and_hms(2026, 10, 12, 10, 0, 0).unwrap();
        let samples = vec![Sample {
            ts: t0,
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-5h".to_string(),
            window: "5h".to_string(),
            remaining: 0.72,
            reset_time: None,
            disabled: false,
        }];
        let reports = crate::forecast::analyze(&samples, 0.10);
        assert_eq!(reports[0].prognosis.status, Status::Collecting);
        assert_eq!(reports[0].prognosis.reset_time, None);

        let vp = chart_viewport(&reports[0], TimeRange::Window).unwrap();
        assert_eq!(vp.actual_pts.len(), 1);
        let rendered = render_plain(
            &reports,
            t0 + chrono::Duration::minutes(2),
            100,
            24,
            ClockFormat::H24,
        );
        assert!(
            rendered.contains("Gemini Models · 5h"),
            "expected bordered chart title in:\n{rendered}"
        );
        assert!(!rendered.contains("No samples yet"));

        let mut state = ViewState {
            show_help: true,
            focus: Some(0),
            ..Default::default()
        };
        let action = handle_key_event(&mut state, KeyCode::Char('0'), KeyModifiers::NONE, 1);
        assert!(matches!(action, KeyAction::None));
        assert!(!state.show_help);
        assert_eq!(state.focus, Some(0));
    }

    #[test]
    fn write_dashboard_html_filters_retired_buckets_and_honors_stale_threshold() {
        let now = Utc.with_ymd_and_hms(2026, 10, 20, 12, 0, 0).unwrap();
        let active_ts = now - chrono::Duration::minutes(40);
        let retired_ts = now - chrono::Duration::days(16);
        let samples = vec![
            Sample {
                ts: retired_ts,
                group: "Retired".to_string(),
                bucket_id: "old-bucket".to_string(),
                window: "5h".to_string(),
                remaining: 0.5,
                reset_time: Some(retired_ts + chrono::Duration::hours(5)),
                disabled: false,
            },
            Sample {
                ts: active_ts,
                group: "Gemini Models".to_string(),
                bucket_id: "active-bucket".to_string(),
                window: "5h".to_string(),
                remaining: 0.8,
                reset_time: Some(now + chrono::Duration::hours(4)),
                disabled: false,
            },
        ];
        let reports = crate::forecast::analyze(&samples, 0.10);
        let dir = tempfile::tempdir().unwrap();
        let out_path =
            write_dashboard_html(dir.path(), &reports, now, 7, ClockFormat::H24).unwrap();
        let html = std::fs::read_to_string(out_path).unwrap();
        assert!(html.contains("active-bucket"));
        assert!(!html.contains("old-bucket"));

        // 40m sample age: red (\x1b[31m) under default 15m, dark-gray (\x1b[90m) under 60m timer (120m threshold).
        let default_ansi =
            render_ansi_with_threshold(&reports, now, 100, 24, ClockFormat::H24, None);
        assert!(
            default_ansi.contains("\x1b[31mlast sample 40m ago"),
            "expected red stale footer under default 15m:\n{default_ansi}"
        );
        let custom_threshold = Some(crate::timer::stale_threshold_for_interval(Some(60)));
        let custom_ansi =
            render_ansi_with_threshold(&reports, now, 100, 24, ClockFormat::H24, custom_threshold);
        assert!(
            custom_ansi.contains("\x1b[90mlast sample 40m ago"),
            "expected non-stale dark-gray footer under 60m timer:\n{custom_ansi}"
        );
        assert!(!custom_ansi.contains("\x1b[31mlast sample"));
    }

    #[test]
    fn sanitizes_unicode_separators_renders_empty_status_clears_focus_and_caps_dense_grid() {
        let now = Utc.with_ymd_and_hms(2026, 11, 13, 12, 0, 0).unwrap();

        // 1. Unicode line/paragraph separators in labels/windows are sanitized in plain & ANSI output.
        let mut bad_reports = make_test_reports();
        bad_reports[0].group = "Group\u{2028}One\u{2029}Two".to_string();
        bad_reports[0].window = "5h\u{2028}win".to_string();
        let plain_bad = render_plain(&bad_reports, now, 120, 40, ClockFormat::H24);
        assert!(!plain_bad.contains('\u{2028}'));
        assert!(!plain_bad.contains('\u{2029}'));
        assert!(plain_bad.contains("Group One Two"));
        let ansi_bad = render_ansi(&bad_reports, now, 120, 40, ClockFormat::H24);
        assert!(!ansi_bad.contains('\u{2028}'));
        assert!(!ansi_bad.contains('\u{2029}'));

        // 2. Empty-store screen preserves status bar message and sanitizes ANSI/line breaks.
        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let empty_state = ViewState {
            message: Some("Skipped 2\x1b[31m corrupt\nlines\u{2028}ok".to_string()),
            ..Default::default()
        };
        terminal.draw(|f| draw(f, &[], &empty_state, now)).unwrap();
        let mut empty_text = String::new();
        for y in 0..24 {
            for cell in visible_cells(terminal.backend().buffer(), y, 100) {
                empty_text.push_str(cell.symbol());
            }
            empty_text.push('\n');
        }
        assert!(empty_text.contains("install-timer"));
        assert!(empty_text.contains("Skipped 2[31m corrupt lines ok"));
        assert!(!empty_text.contains('\x1b'));
        assert!(!empty_text.contains('\u{2028}'));

        // 3. `apply_reload` clears focus when bucket count shrinks below focus, keeping it when still valid.
        let make_n = |n: usize| -> Vec<BucketReport> {
            (0..n)
                .map(|i| {
                    let s = vec![Sample {
                        ts: now - chrono::Duration::minutes(10),
                        group: format!("Pool {i:02}"),
                        bucket_id: format!("b-{i:02}"),
                        window: "5h".to_string(),
                        remaining: 0.75,
                        reset_time: Some(now + chrono::Duration::hours(4)),
                        disabled: false,
                    }];
                    analyze(&s, 0.10).into_iter().next().unwrap()
                })
                .collect()
        };
        let mut current = make_n(6);
        let mut state = ViewState {
            focus: Some(4),
            ..Default::default()
        };
        let mut load_error = None;
        let path = Path::new("/tmp/test-reload.jsonl");
        // Negative boundary: count >= 2 keeps valid focus Some(1).
        let mut keep_state = ViewState {
            focus: Some(1),
            ..Default::default()
        };
        apply_reload(
            Ok(Reloaded {
                reports: Some(make_n(2)),
                skipped: 0,
            }),
            path,
            &mut current,
            &mut keep_state,
            &mut load_error,
        );
        assert_eq!(keep_state.focus, Some(1));

        // Out-of-range focus Some(4) resets to None when shrinking 6 -> 2, and stays None on 2 -> 6.
        apply_reload(
            Ok(Reloaded {
                reports: Some(make_n(2)),
                skipped: 0,
            }),
            path,
            &mut current,
            &mut state,
            &mut load_error,
        );
        assert_eq!(state.focus, None);
        apply_reload(
            Ok(Reloaded {
                reports: Some(make_n(6)),
                skipped: 0,
            }),
            path,
            &mut current,
            &mut state,
            &mut load_error,
        );
        assert_eq!(state.focus, None);

        // 4. 12-bucket dense grids render consecutive top rows + overflow hint cleanly at 110x24 and 110x30.
        let twelve = make_n(12);
        let dense_24 = render_plain(&twelve, now, 110, 24, ClockFormat::H24);
        assert!(dense_24.contains("[1] Pool 00"));
        assert!(dense_24.contains("[4] Pool 03"));
        assert!(dense_24.contains("+8 more bucket(s) in table below"));

        let dense_30 = render_plain(&twelve, now, 110, 30, ClockFormat::H24);
        assert!(dense_30.contains("[1] Pool 00"));
        assert!(dense_30.contains("[8] Pool 07"));
        assert!(dense_30.contains("+4 more bucket(s) in table below"));
    }

    #[test]
    fn window_viewport_shows_full_window_across_mid_window_refill_and_clears_legend_bleed() {
        let win_start = Utc.with_ymd_and_hms(2026, 12, 19, 23, 10, 0).unwrap();
        let reset = win_start + chrono::Duration::days(7);
        let mk = |hours: i64, rem: f64, disabled: bool| Sample {
            ts: win_start + chrono::Duration::hours(hours),
            group: "Gemini Models".to_string(),
            bucket_id: "gemini-weekly".to_string(),
            window: "weekly".to_string(),
            remaining: rem,
            reset_time: Some(reset),
            disabled,
        };

        // 5 days of normal burn (100% -> 55%), then a mid-window refill back to 99.9%
        // with the same reset_time, followed by slow burn near 97.7% whose projection
        // crosses the top-right legend area.
        let samples = vec![
            mk(0, 1.00, false),
            mk(24, 0.90, false),
            mk(48, 0.80, false),
            mk(72, 0.70, false),
            mk(96, 0.62, false),
            mk(120, 0.55, false),
            // Mid-window refill boundary at +121h
            mk(121, 0.999, false),
            mk(126, 0.985, false),
            mk(131, 0.977, false),
        ];
        let reports = analyze(&samples, 0.10);
        let rep = &reports[0];

        // Mid-window refill anchors Window view and Budget to the refill (+121h..reset),
        // giving full width to the active post-refill segment, while D7 retains all 9 samples
        // across both pre-refill and post-refill segments split at the refill boundary.
        assert_eq!(rep.window_start, Some(samples[6].ts));
        assert_eq!(rep.current.len(), 3);
        let vp_win = chart_viewport(rep, TimeRange::Window).unwrap();
        assert_eq!(vp_win.x_min, samples[6].ts.timestamp() as f64);
        assert_eq!(vp_win.actual_pts.len(), 3);

        let vp_7d = chart_viewport(rep, TimeRange::D7).unwrap();
        assert_eq!(vp_7d.actual_pts.len(), 9);
        assert_eq!(vp_7d.boundary_xs, vec![samples[6].ts.timestamp() as f64]);
        let segs_7d = actual_segments_for_viewport(rep, &vp_7d);
        assert_eq!(segs_7d.len(), 2);
        assert_eq!(segs_7d[0].len(), 6);
        assert_eq!(segs_7d[1].len(), 3);

        let now = samples.last().unwrap().ts + chrono::Duration::minutes(5);
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = ViewState {
            clock: ClockFormat::H24,
            ..Default::default()
        };
        terminal.draw(|f| draw(f, &reports, &state, now)).unwrap();
        let buf = terminal.backend().buffer();

        // Locate the legend box and assert:
        // 1. All 4 legend items exist exactly once (Actual is not duplicated).
        // 2. Zero Braille dots (\u{2800}..=\u{28FF}) bleed inside the legend box interior.
        // 3. The post-refill Actual curve renders in the left half of the Window chart.
        let mut budget_pos = None;
        let mut actual_count = 0usize;
        let mut left_half_cyan_braille = 0usize;
        for y in 0..36u16 {
            let mut row = String::new();
            for x in 0..120u16 {
                let cell = &buf[(x, y)];
                let sym = cell.symbol();
                row.push_str(sym);
                if x < 60
                    && y < 28
                    && cell.fg == Color::Cyan
                    && sym.chars().any(|c| ('\u{2800}'..='\u{28FF}').contains(&c))
                {
                    left_half_cyan_braille += 1;
                }
            }
            if let Some(col) = row.find("Budget") {
                budget_pos = Some((col as u16, y));
            }
            actual_count += row.matches("Actual").count();
        }
        assert!(
            left_half_cyan_braille > 5,
            "expected post-refill Actual curve in left half of Window chart, got {left_half_cyan_braille} cells"
        );
        assert_eq!(
            actual_count, 1,
            "split segments must not duplicate Actual in legend"
        );
        let (lx, ly) = budget_pos.expect("expected Budget in chart legend");
        for row_y in ly..ly + 4 {
            for col_x in lx..lx + 10 {
                let sym = buf[(col_x, row_y)].symbol();
                assert!(
                    !sym.chars().any(|c| ('\u{2800}'..='\u{28FF}').contains(&c)),
                    "Braille dot {sym:?} bled into legend interior at ({col_x}, {row_y})"
                );
            }
        }
    }

    #[test]
    fn window_viewport_without_window_start_uses_current_not_ancient_history() {
        let t_now = Utc.with_ymd_and_hms(2026, 12, 25, 8, 45, 0).unwrap();
        let old_reset = t_now - chrono::Duration::days(15);
        let samples = vec![
            Sample {
                ts: t_now - chrono::Duration::days(20),
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.25,
                reset_time: Some(old_reset),
                disabled: false,
            },
            Sample {
                ts: t_now - chrono::Duration::minutes(10),
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: false,
            },
            Sample {
                ts: t_now,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: false,
            },
        ];
        let rep = &analyze(&samples, 0.10)[0];
        assert_eq!(rep.window_start, None);
        let vp = chart_viewport(rep, TimeRange::Window).unwrap();
        assert_eq!(
            vp.x_min,
            (t_now - chrono::Duration::minutes(10)).timestamp() as f64
        );
        assert_eq!(vp.actual_pts.len(), 2);

        // When window_start is None and remaining < 0.995, Window caps x_min to at most one window length.
        let long_partial = vec![
            Sample {
                ts: t_now - chrono::Duration::days(20),
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.80,
                reset_time: None,
                disabled: false,
            },
            Sample {
                ts: t_now - chrono::Duration::days(5),
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.76,
                reset_time: None,
                disabled: false,
            },
            Sample {
                ts: t_now,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-weekly".to_string(),
                window: "weekly".to_string(),
                remaining: 0.72,
                reset_time: None,
                disabled: false,
            },
        ];
        let mut rep_partial = analyze(&long_partial, 0.10).into_iter().next().unwrap();
        let vp_partial = chart_viewport(&rep_partial, TimeRange::Window).unwrap();
        assert_eq!(
            vp_partial.x_min,
            (t_now - chrono::Duration::days(5)).timestamp() as f64
        );
        // Even if a report carries an unpruned current starting 20d ago, Window clamps x_min to 7d.
        rep_partial.current = long_partial.clone();
        let vp_clamped = chart_viewport(&rep_partial, TimeRange::Window).unwrap();
        assert_eq!(
            vp_clamped.x_min,
            (t_now - chrono::Duration::days(7)).timestamp() as f64
        );
    }

    #[test]
    fn actual_segments_split_across_disabled_outage_on_wide_range_and_subsecond_boundary() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
        // 5h bucket on D7 (show_boundaries == false): disabled outage from Mon to Thu must split segments.
        let outage_samples = vec![
            Sample {
                ts: t0,
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-5h".to_string(),
                window: "5h".to_string(),
                remaining: 0.40,
                reset_time: Some(t0 + chrono::Duration::hours(5)),
                disabled: false,
            },
            Sample {
                ts: t0 + chrono::Duration::minutes(5),
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-5h".to_string(),
                window: "5h".to_string(),
                remaining: 0.20,
                reset_time: Some(t0 + chrono::Duration::hours(5)),
                disabled: false,
            },
            Sample {
                ts: t0 + chrono::Duration::hours(1),
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-5h".to_string(),
                window: "5h".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: true,
            },
            Sample {
                ts: t0 + chrono::Duration::days(3),
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-5h".to_string(),
                window: "5h".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: false,
            },
            Sample {
                ts: t0 + chrono::Duration::days(3) + chrono::Duration::minutes(5),
                group: "Claude and GPT models".to_string(),
                bucket_id: "3p-5h".to_string(),
                window: "5h".to_string(),
                remaining: 1.0,
                reset_time: None,
                disabled: false,
            },
        ];
        let rep = &analyze(&outage_samples, 0.10)[0];
        let vp_7d = chart_viewport(rep, TimeRange::D7).unwrap();
        assert!(!vp_7d.show_boundaries);
        let segs = actual_segments_for_viewport(rep, &vp_7d);
        assert_eq!(
            segs.len(),
            2,
            "disabled outage must split Actual segments on D7"
        );
        assert_eq!(segs[0].len(), 2);
        assert_eq!(segs[1].len(), 2);

        // Sub-second boundary: two samples in the same second on opposite sides of a refill boundary split cleanly.
        let sub_a = t0 + chrono::Duration::milliseconds(100);
        let sub_b = t0 + chrono::Duration::milliseconds(900);
        let sub_reset = t0 + chrono::Duration::hours(5);
        let sub_samples = vec![
            Sample {
                ts: sub_a,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-5h".to_string(),
                window: "5h".to_string(),
                remaining: 0.50,
                reset_time: Some(sub_reset),
                disabled: false,
            },
            Sample {
                ts: sub_b,
                group: "Gemini Models".to_string(),
                bucket_id: "gemini-5h".to_string(),
                window: "5h".to_string(),
                remaining: 1.00,
                reset_time: Some(sub_reset),
                disabled: false,
            },
        ];
        let sub_rep = &analyze(&sub_samples, 0.10)[0];
        let sub_vp = chart_viewport(sub_rep, TimeRange::Window).unwrap();
        let sub_segs = actual_segments_for_viewport(sub_rep, &sub_vp);
        assert_eq!(
            sub_segs.len(),
            2,
            "same-second refill boundary must split segments"
        );
        assert_eq!(sub_segs[0], vec![(sub_a.timestamp() as f64, 50.0)]);
        assert_eq!(sub_segs[1], vec![(sub_b.timestamp() as f64, 100.0)]);
    }
}
