use std::{
  cell::RefCell,
  collections::{HashMap, VecDeque},
  rc::Rc,
  time::Duration,
};

use gpui::{
  DebugFrameOverlayMode, Div, Window, WindowId, div,
  prelude::*,
  profiler::{
    DrawPhases, FRAME_DURATION_BUCKETS_MS, FrameDurationSnapshot, FrameTiming,
    InputLatencySnapshot, ViewPhase, ViewTiming, histogram_bucket_counts,
    journal::{
      ForegroundEvent, ForegroundJournalCollector, ForegroundJournalEntry, IntervalBoundary,
    },
  },
  rgb,
};
use hdrhistogram::Histogram;

use crate::{
  Config,
  copy::text_clipboard_item,
  ui::{inspector_button, property, section},
};

pub(crate) const MAX_FRAMES: usize = 30;
const MAX_SLOWEST_VIEWS: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DurationStats {
  pub(crate) samples: u64,
  pub(crate) p50: Duration,
  pub(crate) p95: Duration,
  pub(crate) p99: Duration,
  pub(crate) max: Duration,
}

impl DurationStats {
  pub(crate) fn from_histogram(histogram: &Histogram<u64>) -> Self {
    if histogram.is_empty() {
      return Self::default();
    }
    let at = |quantile| Duration::from_nanos(histogram.value_at_quantile(quantile));
    Self {
      samples: histogram.len(),
      p50: at(0.5),
      p95: at(0.95),
      p99: at(0.99),
      max: Duration::from_nanos(histogram.max()),
    }
  }

  fn summary(&self) -> String {
    if self.samples == 0 {
      return "no samples".to_owned();
    }
    format!(
      "p50 {}, p95 {}, p99 {}, max {}",
      format_duration(self.p50),
      format_duration(self.p95),
      format_duration(self.p99),
      format_duration(self.max)
    )
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PacingStats {
  pub(crate) refresh_rate: Option<f64>,
  pub(crate) frames_drawn: u64,
  pub(crate) on_time: u64,
  pub(crate) late: u64,
  pub(crate) missed_refreshes: u64,
  pub(crate) input_late: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PerformanceSummary {
  pub(crate) draw: DurationStats,
  pub(crate) frame_latency: DurationStats,
  pub(crate) animation_interval: DurationStats,
  pub(crate) animation_fps: Option<f64>,
  pub(crate) input_latency: DurationStats,
  pub(crate) dropped_inputs: u64,
  pub(crate) draw_buckets: Vec<u64>,
  pub(crate) pacing: Vec<PacingStats>,
}

impl PerformanceSummary {
  pub(crate) fn new(
    frames: &FrameDurationSnapshot,
    input: &InputLatencySnapshot,
    baseline: Option<&Baseline>,
  ) -> Self {
    let since = |current: &Histogram<u64>, select: fn(&Baseline) -> &Histogram<u64>| {
      baseline.map_or_else(
        || current.clone(),
        |baseline| histogram_since(current, select(baseline)),
      )
    };
    let draw = since(&frames.draw_duration_histogram, |baseline| {
      &baseline.frames.draw_duration_histogram
    });
    let frame_latency = since(&frames.dirty_to_present_histogram, |baseline| {
      &baseline.frames.dirty_to_present_histogram
    });
    let animation_interval = since(&frames.present_interval_histogram, |baseline| {
      &baseline.frames.present_interval_histogram
    });
    let input_latency = since(&input.latency_histogram, |baseline| {
      &baseline.input.latency_histogram
    });

    let pacing = frames
      .by_refresh_interval
      .iter()
      .map(|current| {
        let previous = baseline.and_then(|baseline| {
          baseline
            .frames
            .by_refresh_interval
            .iter()
            .find(|frames| frames.refresh_interval == current.refresh_interval)
        });
        let count = |select: fn(&gpui::profiler::RefreshIntervalFrames) -> u64| {
          select(current).saturating_sub(previous.map_or(0, select))
        };
        PacingStats {
          refresh_rate: current
            .refresh_interval
            .filter(|interval| !interval.is_zero())
            .map(|interval| 1.0 / interval.as_secs_f64()),
          frames_drawn: count(|frames| frames.frames_drawn),
          on_time: count(|frames| frames.frames_on_time),
          late: count(|frames| frames.frames_late),
          missed_refreshes: count(|frames| frames.missed_refreshes),
          input_late: count(|frames| frames.input_frames_late),
        }
      })
      .filter(|pacing| pacing.on_time + pacing.late > 0)
      .collect();

    Self {
      draw: DurationStats::from_histogram(&draw),
      frame_latency: DurationStats::from_histogram(&frame_latency),
      animation_fps: (!animation_interval.is_empty() && animation_interval.mean() > 0.0)
        .then(|| 1e9 / animation_interval.mean()),
      animation_interval: DurationStats::from_histogram(&animation_interval),
      input_latency: DurationStats::from_histogram(&input_latency),
      dropped_inputs: input
        .mid_draw_events_dropped
        .saturating_sub(baseline.map_or(0, |baseline| baseline.input.mid_draw_events_dropped)),
      draw_buckets: histogram_bucket_counts(&draw, FRAME_DURATION_BUCKETS_MS.map(ms_to_nanos)),
      pacing,
    }
  }
}

fn histogram_since(current: &Histogram<u64>, baseline: &Histogram<u64>) -> Histogram<u64> {
  let mut histogram = current.clone();
  match histogram.subtract(baseline) {
    Ok(()) => histogram,
    Err(_) => current.clone(),
  }
}

fn ms_to_nanos(ms: u64) -> u64 {
  ms * 1_000_000
}

pub(crate) fn bucket_labels() -> Vec<String> {
  let mut labels = FRAME_DURATION_BUCKETS_MS
    .iter()
    .map(|ms| format!("<= {ms} ms"))
    .collect::<Vec<_>>();
  labels.push(format!(
    "> {} ms",
    FRAME_DURATION_BUCKETS_MS[FRAME_DURATION_BUCKETS_MS.len() - 1]
  ));
  labels
}

pub(crate) struct Baseline {
  frames: FrameDurationSnapshot,
  input: InputLatencySnapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ViewCost {
  pub(crate) name: &'static str,
  pub(crate) phase: ViewPhase,
  pub(crate) duration: Duration,
}

impl From<ViewTiming> for ViewCost {
  fn from(timing: ViewTiming) -> Self {
    Self {
      name: timing.name,
      phase: timing.phase,
      duration: timing.self_duration,
    }
  }
}

#[derive(Clone, Debug)]
pub(crate) struct FrameRecord {
  pub(crate) timing: FrameTiming,
  pub(crate) late: Option<bool>,
  pub(crate) latency: Option<Duration>,
  pub(crate) views: Vec<ViewCost>,
}

impl FrameRecord {
  fn draw(&self) -> Duration {
    self.timing.draw_duration()
  }
}

#[derive(Default)]
struct WindowPerformance {
  frames: VecDeque<FrameRecord>,
  baseline: Option<Baseline>,
}

pub(crate) struct PerformanceLog {
  collector: Option<ForegroundJournalCollector>,
  pending_views: Vec<ViewCost>,
  windows: HashMap<WindowId, WindowPerformance>,
}

impl PerformanceLog {
  pub(crate) fn new(collector: Option<ForegroundJournalCollector>) -> Self {
    Self {
      collector,
      pending_views: Vec::new(),
      windows: HashMap::new(),
    }
  }

  fn drain(&mut self) {
    if let Some(collector) = &mut self.collector {
      let entries = collector.collect_unseen().entries;
      self.ingest(entries);
    }
  }

  pub(crate) fn ingest(&mut self, entries: impl IntoIterator<Item = ForegroundJournalEntry>) {
    for entry in entries {
      match entry {
        ForegroundJournalEntry::Event(ForegroundEvent::View(timing)) => {
          self.pending_views.push(timing.into());
        }
        // Views are journaled during the draw that contains them, before the draw itself.
        ForegroundJournalEntry::Event(ForegroundEvent::Draw(timing)) => {
          let mut views = std::mem::take(&mut self.pending_views);
          views.sort_by_key(|view| std::cmp::Reverse(view.duration));
          let frames = &mut self.windows.entry(timing.window_id).or_default().frames;
          frames.push_front(FrameRecord {
            timing,
            late: None,
            latency: None,
            views,
          });
          frames.truncate(MAX_FRAMES);
        }
        ForegroundJournalEntry::Boundary(IntervalBoundary::Presented(presented)) => {
          let Some(window) = self.windows.get_mut(&presented.frame.window_id) else {
            continue;
          };
          if let Some(frame) = window
            .frames
            .iter_mut()
            .find(|frame| frame.timing.draw_start == presented.frame.draw_start)
          {
            frame.late = presented
              .frame
              .is_late(presented.presentation.present_start);
            frame.latency = presented.dirty_to_present_duration();
          }
        }
        ForegroundJournalEntry::Discontinuity { .. } => self.pending_views.clear(),
        _ => {}
      }
    }
  }

  pub(crate) fn frames(&self, window: WindowId) -> Vec<FrameRecord> {
    self
      .windows
      .get(&window)
      .map(|log| log.frames.iter().cloned().collect())
      .unwrap_or_default()
  }

  fn reset(&mut self, window: WindowId, baseline: Baseline) {
    let log = self.windows.entry(window).or_default();
    log.frames.clear();
    log.baseline = Some(baseline);
  }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewTotal {
  pub(crate) name: &'static str,
  pub(crate) total: Duration,
  pub(crate) frames: usize,
}

pub(crate) fn slowest_views(frames: &[FrameRecord]) -> Vec<ViewTotal> {
  let inspector = std::any::type_name::<gpui::Inspector>();
  let mut totals: Vec<ViewTotal> = Vec::new();
  for frame in frames {
    let mut seen = Vec::new();
    for view in frame.views.iter().filter(|view| view.name != inspector) {
      let index = match totals.iter().position(|total| total.name == view.name) {
        Some(index) => index,
        None => {
          totals.push(ViewTotal {
            name: view.name,
            total: Duration::ZERO,
            frames: 0,
          });
          totals.len() - 1
        }
      };
      totals[index].total += view.duration;
      if !seen.contains(&view.name) {
        seen.push(view.name);
        totals[index].frames += 1;
      }
    }
  }
  totals.sort_by_key(|total| std::cmp::Reverse(total.total));
  totals.truncate(MAX_SLOWEST_VIEWS);
  totals
}

pub(crate) struct PerformanceSnapshot {
  pub(crate) summary: PerformanceSummary,
  pub(crate) frames: Vec<FrameRecord>,
  pub(crate) overlay: DebugFrameOverlayMode,
}

impl PerformanceSnapshot {
  pub(crate) fn report(&self) -> String {
    let summary = &self.summary;
    let mut lines = vec![
      format!("Frames drawn: {}", summary.draw.samples),
      format!("Draw time: {}", summary.draw.summary()),
      format!(
        "Frame latency (invalidation to present): {}",
        summary.frame_latency.summary()
      ),
      format!(
        "Animation: {}",
        match summary.animation_fps {
          Some(fps) => format!(
            "{fps:.1} fps, interval {}",
            summary.animation_interval.summary()
          ),
          None => "no animated frames".to_owned(),
        }
      ),
    ];

    lines.extend(summary.pacing.iter().map(|pacing| {
      format!(
        "Pacing at {}: {} on time, {} late, {} missed refreshes, {} late after input",
        refresh_rate_label(pacing.refresh_rate),
        pacing.on_time,
        pacing.late,
        pacing.missed_refreshes,
        pacing.input_late
      )
    }));

    lines.push(format!(
      "Input latency: {}, {} dropped mid-draw",
      summary.input_latency.summary(),
      summary.dropped_inputs
    ));

    lines.push("Draw time distribution:".to_owned());
    lines.extend(
      bucket_labels()
        .iter()
        .zip(&summary.draw_buckets)
        .filter(|(_, count)| **count > 0)
        .map(|(label, count)| format!("  {label}: {count}")),
    );

    lines.push("Slowest views (recent frames):".to_owned());
    let views = slowest_views(&self.frames);
    if views.is_empty() {
      lines.push("  none".to_owned());
    }
    lines.extend(views.iter().map(|view| {
      format!(
        "  {} {} in {}",
        view.name,
        format_duration(view.total),
        count_label(view.frames as u64, "frame")
      )
    }));

    lines.push("Recent frames (newest first):".to_owned());
    if self.frames.is_empty() {
      lines.push("  none".to_owned());
    }
    for frame in &self.frames {
      lines.push(format!(
        "  {}{}: {}, {}",
        format_duration(frame.draw()),
        if frame.late == Some(true) {
          " late"
        } else {
          ""
        },
        phases_label(&frame.timing.phases),
        count_label(frame.timing.invalidations, "invalidation")
      ));
      lines.extend(frame.views.iter().map(|view| {
        format!(
          "    {} {} {}",
          view.name,
          view.phase.as_str(),
          format_duration(view.duration)
        )
      }));
    }

    lines.join("\n")
  }
}

pub(crate) fn format_duration(duration: Duration) -> String {
  let ms = duration.as_secs_f64() * 1000.0;
  if ms < 1.0 {
    format!("{ms:.2} ms")
  } else {
    format!("{ms:.1} ms")
  }
}

fn count_label(count: u64, noun: &str) -> String {
  if count == 1 {
    format!("1 {noun}")
  } else {
    format!("{count} {noun}s")
  }
}

fn refresh_rate_label(refresh_rate: Option<f64>) -> String {
  refresh_rate.map_or_else(
    || "unknown refresh rate".to_owned(),
    |hz| format!("{hz:.0} Hz"),
  )
}

fn phases_label(phases: &DrawPhases) -> String {
  format!(
    "layout {}, prepaint {}, paint {}",
    format_duration(phases.request_layout),
    format_duration(phases.prepaint),
    format_duration(phases.paint)
  )
}

pub(crate) fn short_type_name(name: &str) -> &str {
  let base_end = name.find('<').unwrap_or(name.len());
  let start = name[..base_end].rfind("::").map_or(0, |index| index + 2);
  &name[start..]
}

pub(crate) fn render_performance(
  window: &mut Window,
  log: &Rc<RefCell<PerformanceLog>>,
  config: &Config,
) -> Div {
  let window_id = window.window_handle().window_id();
  let frames = {
    let mut log = log.borrow_mut();
    log.drain();
    log.frames(window_id)
  };
  let summary = {
    let log = log.borrow();
    PerformanceSummary::new(
      &window.frame_duration_snapshot(),
      &window.input_latency_snapshot(),
      log
        .windows
        .get(&window_id)
        .and_then(|window| window.baseline.as_ref()),
    )
  };
  let snapshot = PerformanceSnapshot {
    summary,
    frames,
    overlay: window.debug_frame_overlay_mode(),
  };
  let report = snapshot.report();
  let reset_log = Rc::clone(log);

  let actions = div()
    .flex()
    .gap_2()
    .child(
      inspector_button(
        "gpui-devtools-reset-performance",
        "Reset".to_owned(),
        true,
        false,
        config,
      )
      .on_click(move |_, window, _| {
        let baseline = Baseline {
          frames: window.frame_duration_snapshot(),
          input: window.input_latency_snapshot(),
        };
        reset_log
          .borrow_mut()
          .reset(window.window_handle().window_id(), baseline);
        window.refresh();
      }),
    )
    .child(
      inspector_button(
        "gpui-devtools-copy-performance-report",
        "Copy report".to_owned(),
        false,
        false,
        config,
      )
      .on_click(move |_, _, cx| {
        cx.write_to_clipboard(text_clipboard_item(report.clone()));
      }),
    );

  div()
    .flex()
    .flex_col()
    .gap_3()
    .child(actions)
    .child(muted_line(
      "Values update when the window redraws and include the inspector's own rendering.",
      config,
    ))
    .child(render_summary(&snapshot.summary, config))
    .child(render_overlay(snapshot.overlay, config))
    .child(render_slowest_views(&snapshot.frames, config))
    .child(render_distribution(&snapshot.summary, config))
    .child(render_frames(&snapshot.frames, config))
}

fn render_summary(summary: &PerformanceSummary, config: &Config) -> Div {
  section("Frames", config)
    .child(property("Draw time", summary.draw.summary(), config))
    .child(property(
      "Frame latency",
      summary.frame_latency.summary(),
      config,
    ))
    .child(property(
      "Animation",
      summary.animation_fps.map_or_else(
        || "No animated frames".to_owned(),
        |fps| {
          format!(
            "{fps:.1} fps, p95 interval {}",
            format_duration(summary.animation_interval.p95)
          )
        },
      ),
      config,
    ))
    .children(summary.pacing.iter().map(|pacing| {
      property(
        "Pacing",
        format!(
          "{}: {} on time, {} late, {} missed",
          refresh_rate_label(pacing.refresh_rate),
          pacing.on_time,
          pacing.late,
          pacing.missed_refreshes
        ),
        config,
      )
    }))
    .child(property(
      "Input latency",
      summary.input_latency.summary(),
      config,
    ))
}

fn render_distribution(summary: &PerformanceSummary, config: &Config) -> Div {
  let largest = summary.draw_buckets.iter().copied().max().unwrap_or(0);
  section(
    format!("Draw time distribution ({} frames)", summary.draw.samples),
    config,
  )
  .when(largest == 0, |section| {
    section.child(muted_line("No frame drawn yet", config))
  })
  .when(largest > 0, |section| {
    section.children(
      bucket_labels()
        .into_iter()
        .zip(summary.draw_buckets.iter().copied())
        .enumerate()
        .map(|(index, (label, count))| {
          let slow = FRAME_DURATION_BUCKETS_MS
            .get(index)
            .is_none_or(|ms| *ms > 16);
          div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .font_family("monospace")
            .child(
              div()
                .w(gpui::px(72.0))
                .flex_shrink_0()
                .text_color(rgb(config.muted_text))
                .child(label),
            )
            .child(
              div().flex_1().h(gpui::px(8.0)).child(
                div()
                  .h_full()
                  .rounded_sm()
                  .bg(rgb(if slow { SLOW_COLOR } else { config.accent }))
                  .w(gpui::relative(count as f32 / largest as f32)),
              ),
            )
            .child(
              div()
                .w(gpui::px(40.0))
                .flex_shrink_0()
                .text_right()
                .child(count.to_string()),
            )
        }),
    )
  })
}

const SLOW_COLOR: u32 = 0xe5a050;

fn render_slowest_views(frames: &[FrameRecord], config: &Config) -> Div {
  let views = slowest_views(frames);
  section("Slowest views", config)
    .child(muted_line(
      "Own time of views over 0.5 ms in recent frames, without the inspector",
      config,
    ))
    .when(views.is_empty(), |section| {
      section.child(muted_line("No slow view recorded", config))
    })
    .children(views.into_iter().map(|view| {
      div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .text_xs()
        .font_family("monospace")
        .child(
          div()
            .w_0()
            .flex_1()
            .truncate()
            .child(short_type_name(view.name).to_owned()),
        )
        .child(
          div()
            .flex_shrink_0()
            .text_color(rgb(config.muted_text))
            .child(format!(
              "{} in {}",
              format_duration(view.total),
              count_label(view.frames as u64, "frame")
            )),
        )
    }))
}

fn render_frames(frames: &[FrameRecord], config: &Config) -> Div {
  section(format!("Recent frames ({})", frames.len()), config)
    .when(frames.is_empty(), |section| {
      section.child(muted_line(
        "Interact with the application to record frames.",
        config,
      ))
    })
    .children(frames.iter().map(|frame| frame_row(frame, config)))
}

fn frame_row(frame: &FrameRecord, config: &Config) -> Div {
  let late = frame.late == Some(true);
  div()
    .flex()
    .flex_col()
    .gap_1()
    .text_xs()
    .font_family("monospace")
    .child(
      div()
        .flex()
        .gap_2()
        .child(
          div()
            .flex_shrink_0()
            .text_color(rgb(if late { SLOW_COLOR } else { config.accent }))
            .child(format_duration(frame.draw())),
        )
        .child(
          div()
            .w_0()
            .flex_1()
            .truncate()
            .text_color(rgb(config.muted_text))
            .child(phases_label(&frame.timing.phases)),
        )
        .when(late, |row| {
          row.child(
            div()
              .flex_shrink_0()
              .text_color(rgb(SLOW_COLOR))
              .child("late"),
          )
        }),
    )
    .when_some(frame.views.first(), |row, view| {
      row.child(
        div()
          .truncate()
          .pl_2()
          .text_color(rgb(config.muted_text))
          .child(format!(
            "{} {} {}",
            short_type_name(view.name),
            view.phase.as_str(),
            format_duration(view.duration)
          )),
      )
    })
}

fn render_overlay(mode: DebugFrameOverlayMode, config: &Config) -> Div {
  let button = |selector: &'static str, label: &'static str, target: DebugFrameOverlayMode| {
    inspector_button(selector, label.to_owned(), false, mode == target, config).on_click(
      move |_, window, _| {
        window.set_debug_frame_overlay_mode(target);
        window.refresh();
      },
    )
  };
  section("Frame overlay", config)
    .child(muted_line(
      "Paints frame time statistics over the application window.",
      config,
    ))
    .child(
      div()
        .flex()
        .gap_2()
        .child(button(
          "gpui-devtools-overlay-hidden",
          "Off",
          DebugFrameOverlayMode::Hidden,
        ))
        .child(button(
          "gpui-devtools-overlay-minimal",
          "Minimal",
          DebugFrameOverlayMode::Minimal,
        ))
        .child(button(
          "gpui-devtools-overlay-full",
          "Full",
          DebugFrameOverlayMode::Full,
        )),
    )
}

fn muted_line(text: &'static str, config: &Config) -> Div {
  div()
    .text_xs()
    .text_color(rgb(config.muted_text))
    .child(text)
}

#[cfg(test)]
mod tests {
  use std::time::Instant;

  use gpui::profiler::{PresentTiming, journal::PresentedFrame};

  use super::*;

  fn histogram(values_ms: &[u64]) -> Histogram<u64> {
    let mut histogram = Histogram::new(3).unwrap();
    for value in values_ms {
      histogram.record(ms_to_nanos(*value)).unwrap();
    }
    histogram
  }

  fn frame_snapshot(draws_ms: &[u64]) -> FrameDurationSnapshot {
    FrameDurationSnapshot {
      dirty_to_present_histogram: histogram(draws_ms),
      draw_duration_histogram: histogram(draws_ms),
      present_interval_histogram: histogram(&[]),
      by_refresh_interval: Vec::new(),
    }
  }

  fn input_snapshot(latencies_ms: &[u64], dropped: u64) -> InputLatencySnapshot {
    InputLatencySnapshot {
      latency_histogram: histogram(latencies_ms),
      events_per_frame_histogram: histogram(&[]),
      mid_draw_events_dropped: dropped,
    }
  }

  fn frame_timing(window: u64, start: Instant, draw_ms: u64) -> FrameTiming {
    FrameTiming {
      window_id: WindowId::from(window),
      dirty_at: Some(start),
      invalidations: 1,
      draw_start: start,
      draw_end: start + Duration::from_millis(draw_ms),
      refresh_interval: Some(Duration::from_micros(16_667)),
      signal_at: Some(start),
      phases: DrawPhases {
        request_layout: Duration::from_millis(1),
        prepaint: Duration::from_millis(2),
        paint: Duration::from_millis(3),
      },
    }
  }

  fn view(name: &'static str, ms: u64) -> ForegroundJournalEntry {
    let start = Instant::now();
    ForegroundJournalEntry::Event(ForegroundEvent::View(ViewTiming {
      name,
      phase: ViewPhase::RequestLayout,
      start,
      end: start + Duration::from_millis(ms),
      self_duration: Duration::from_millis(ms),
    }))
  }

  fn draw(timing: FrameTiming) -> ForegroundJournalEntry {
    ForegroundJournalEntry::Event(ForegroundEvent::Draw(timing))
  }

  fn presented(frame: FrameTiming, after_ms: u64) -> ForegroundJournalEntry {
    let present_start = frame.draw_start + Duration::from_millis(after_ms);
    ForegroundJournalEntry::Boundary(IntervalBoundary::Presented(PresentedFrame {
      frame,
      presentation: PresentTiming {
        window_id: frame.window_id,
        present_start,
        present_end: present_start,
        animation_interval: None,
      },
    }))
  }

  #[test]
  fn duration_stats_read_percentiles_from_the_histogram() {
    let stats = DurationStats::from_histogram(&histogram(&(1..=100).collect::<Vec<_>>()));
    assert_eq!(stats.samples, 100);
    assert_eq!(stats.p50.as_millis(), 50);
    assert_eq!(stats.p95.as_millis(), 95);
    assert_eq!(stats.max.as_millis(), 100);
    assert_eq!(
      DurationStats::from_histogram(&histogram(&[])),
      DurationStats::default()
    );
  }

  #[test]
  fn summary_only_counts_frames_after_the_baseline() {
    let baseline = Baseline {
      frames: frame_snapshot(&[40, 40]),
      input: input_snapshot(&[30], 1),
    };
    let summary = PerformanceSummary::new(
      &frame_snapshot(&[40, 40, 2, 3]),
      &input_snapshot(&[30, 5], 3),
      Some(&baseline),
    );

    assert_eq!(summary.draw.samples, 2);
    assert_eq!(summary.draw.max.as_millis(), 3);
    assert_eq!(summary.input_latency.samples, 1);
    assert_eq!(summary.dropped_inputs, 2);
    let up_to_4ms = FRAME_DURATION_BUCKETS_MS
      .iter()
      .position(|&ms| ms == 4)
      .unwrap();
    assert_eq!(summary.draw_buckets[..=up_to_4ms].iter().sum::<u64>(), 2);
    assert_eq!(summary.draw_buckets.iter().sum::<u64>(), 2);
  }

  #[test]
  fn animation_rate_comes_from_present_intervals() {
    let mut frames = frame_snapshot(&[]);
    frames.present_interval_histogram = histogram(&[20, 20]);
    let summary = PerformanceSummary::new(&frames, &input_snapshot(&[], 0), None);
    let fps = summary.animation_fps.unwrap();
    assert!((fps - 50.0).abs() < 0.5, "{fps}");
  }

  #[test]
  fn journal_views_are_attached_to_the_next_draw_of_their_window() {
    let mut log = PerformanceLog::new(None);
    let start = Instant::now();
    let first = frame_timing(1, start, 4);
    let second = frame_timing(1, start + Duration::from_millis(20), 30);
    log.ingest([
      view("app::Sidebar", 1),
      view("app::Content", 2),
      draw(first),
      presented(first, 4),
      draw(second),
      presented(second, 30),
      draw(frame_timing(2, start, 1)),
    ]);

    let frames = log.frames(WindowId::from(1));
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].timing.draw_start, second.draw_start);
    assert_eq!(frames[0].late, Some(true));
    assert!(frames[0].views.is_empty());
    assert_eq!(frames[1].late, Some(false));
    assert_eq!(
      frames[1]
        .views
        .iter()
        .map(|view| view.name)
        .collect::<Vec<_>>(),
      ["app::Content", "app::Sidebar"]
    );
    assert_eq!(log.frames(WindowId::from(2)).len(), 1);
  }

  #[test]
  fn frame_log_keeps_the_newest_frames() {
    let mut log = PerformanceLog::new(None);
    let start = Instant::now();
    log.ingest(
      (0..MAX_FRAMES as u64 + 5)
        .map(|index| draw(frame_timing(1, start + Duration::from_millis(index), 1))),
    );
    let frames = log.frames(WindowId::from(1));
    assert_eq!(frames.len(), MAX_FRAMES);
    assert_eq!(
      frames[0].timing.draw_start,
      start + Duration::from_millis(MAX_FRAMES as u64 + 4)
    );
  }

  #[test]
  fn discontinuities_drop_views_without_a_draw() {
    let mut log = PerformanceLog::new(None);
    log.ingest([
      view("app::Lost", 3),
      ForegroundJournalEntry::Discontinuity { lost: 2 },
      draw(frame_timing(1, Instant::now(), 1)),
    ]);
    assert!(log.frames(WindowId::from(1))[0].views.is_empty());
  }

  #[test]
  fn slowest_views_sum_own_time_across_frames() {
    let mut log = PerformanceLog::new(None);
    let start = Instant::now();
    log.ingest([
      view("app::List", 3),
      view("app::Row", 1),
      view("app::Row", 1),
      draw(frame_timing(1, start, 6)),
      view("app::Row", 2),
      draw(frame_timing(1, start + Duration::from_millis(10), 2)),
    ]);

    assert_eq!(
      slowest_views(&log.frames(WindowId::from(1))),
      [
        ViewTotal {
          name: "app::Row",
          total: Duration::from_millis(4),
          frames: 2,
        },
        ViewTotal {
          name: "app::List",
          total: Duration::from_millis(3),
          frames: 1,
        },
      ]
    );
  }

  #[test]
  fn slowest_views_skip_the_inspector_panel() {
    let mut log = PerformanceLog::new(None);
    log.ingest([
      view(std::any::type_name::<gpui::Inspector>(), 5),
      view("app::List", 1),
      draw(frame_timing(1, Instant::now(), 6)),
    ]);
    let views = slowest_views(&log.frames(WindowId::from(1)));
    assert_eq!(
      views.iter().map(|view| view.name).collect::<Vec<_>>(),
      ["app::List"]
    );
  }

  #[test]
  fn report_lists_every_performance_section() {
    let mut log = PerformanceLog::new(None);
    let timing = frame_timing(1, Instant::now(), 30);
    log.ingest([view("app::Slow", 12), draw(timing), presented(timing, 30)]);
    let snapshot = PerformanceSnapshot {
      summary: PerformanceSummary::new(&frame_snapshot(&[30]), &input_snapshot(&[8], 0), None),
      frames: log.frames(WindowId::from(1)),
      overlay: DebugFrameOverlayMode::Hidden,
    };

    let report = snapshot.report();
    assert!(report.contains("Frames drawn: 1"), "{report}");
    assert!(report.contains("Draw time: p50 30.0 ms"), "{report}");
    assert!(report.contains("Animation: no animated frames"), "{report}");
    assert!(report.contains("Input latency: p50 8.0 ms"), "{report}");
    assert!(report.contains("  <= 33 ms: 1"), "{report}");
    assert!(
      report.contains("Slowest views (recent frames):\n  app::Slow 12.0 ms in 1 frame"),
      "{report}"
    );
    assert!(
      report.contains(
        "  30.0 ms late: layout 1.0 ms, prepaint 2.0 ms, paint 3.0 ms, 1 invalidation\n    app::Slow request_layout 12.0 ms"
      ),
      "{report}"
    );
  }

  #[test]
  fn empty_report_marks_missing_values() {
    let snapshot = PerformanceSnapshot {
      summary: PerformanceSummary::default(),
      frames: Vec::new(),
      overlay: DebugFrameOverlayMode::Hidden,
    };
    let report = snapshot.report();
    assert!(report.contains("Draw time: no samples"), "{report}");
    assert!(
      report.contains("Recent frames (newest first):\n  none"),
      "{report}"
    );
  }

  #[test]
  fn durations_keep_precision_below_one_millisecond() {
    assert_eq!(format_duration(Duration::from_micros(450)), "0.45 ms");
    assert_eq!(format_duration(Duration::from_micros(12_340)), "12.3 ms");
  }

  #[test]
  fn type_names_drop_their_module_path() {
    assert_eq!(short_type_name("app::views::List"), "List");
    assert_eq!(short_type_name("Plain"), "Plain");
    assert_eq!(
      short_type_name("app::Wrapper<core::Item>"),
      "Wrapper<core::Item>"
    );
  }
}
