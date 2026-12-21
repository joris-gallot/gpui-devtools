use std::time::Duration;

use gpui::{
  App, Bounds, Decorations, Div, OperatingSystem, Pixels, PlatformTarget, Window, WindowAppearance,
  div, prelude::*,
};

use crate::{
  Config,
  box_model::{compact_pixels, compact_size},
  copy::text_clipboard_item,
  ui::{geometry_label, inspector_button, section},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WindowState {
  Windowed,
  Maximized,
  Fullscreen,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplaySnapshot {
  pub(crate) id: u64,
  pub(crate) bounds: Bounds<Pixels>,
  pub(crate) visible_bounds: Bounds<Pixels>,
  pub(crate) refresh_interval: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowSnapshot {
  pub(crate) title: String,
  pub(crate) state: WindowState,
  pub(crate) active: bool,
  pub(crate) resizable: bool,
  pub(crate) decorations: Decorations,
  pub(crate) appearance: WindowAppearance,
  pub(crate) bounds: Bounds<Pixels>,
  pub(crate) viewport: gpui::Size<Pixels>,
  pub(crate) scale_factor: f32,
  pub(crate) rem_size: Pixels,
  pub(crate) display: Option<DisplaySnapshot>,
  pub(crate) display_count: usize,
  pub(crate) window_count: usize,
  pub(crate) os: OperatingSystem,
  pub(crate) target: PlatformTarget,
  pub(crate) gpu: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InfoGroup {
  pub(crate) title: &'static str,
  pub(crate) rows: Vec<(&'static str, String)>,
}

impl WindowSnapshot {
  fn capture(window: &Window, cx: &App) -> Self {
    let state = if window.is_fullscreen() {
      WindowState::Fullscreen
    } else if window.is_maximized() {
      WindowState::Maximized
    } else {
      WindowState::Windowed
    };
    let platform = cx.platform_info();

    Self {
      title: window.window_title(),
      state,
      active: window.is_window_active(),
      resizable: window.is_resizable(),
      decorations: window.window_decorations(),
      appearance: window.appearance(),
      bounds: window.bounds(),
      viewport: window.viewport_size(),
      scale_factor: window.scale_factor(),
      rem_size: window.rem_size(),
      display: window.display(cx).map(|display| DisplaySnapshot {
        id: display.id().into(),
        bounds: display.bounds(),
        visible_bounds: display.visible_bounds(),
        refresh_interval: window.refresh_interval(cx),
      }),
      display_count: cx.displays().len(),
      window_count: cx.windows().len(),
      os: platform.os,
      target: platform.target,
      gpu: window.gpu_specs().map(|gpu| {
        if gpu.is_software_emulated {
          format!("{} (software)", gpu.device_name)
        } else {
          gpu.device_name
        }
      }),
    }
  }

  pub(crate) fn groups(&self) -> Vec<InfoGroup> {
    let mut window = Vec::new();
    if !self.title.is_empty() {
      window.push(("Title", self.title.clone()));
    }
    window.extend([
      ("State", window_state_label(self.state).to_owned()),
      ("Active", yes_no(self.active).to_owned()),
      ("Resizable", yes_no(self.resizable).to_owned()),
      ("Decorations", decorations_label(self.decorations)),
      ("Appearance", appearance_label(self.appearance).to_owned()),
    ]);

    let physical = gpui::size(
      self.viewport.width * self.scale_factor,
      self.viewport.height * self.scale_factor,
    );
    let geometry = vec![
      ("Bounds", bounds_label(self.bounds)),
      ("Viewport", compact_size(self.viewport)),
      ("Scale factor", format!("{}", self.scale_factor)),
      ("Physical viewport", compact_size(physical)),
      ("Rem size", format!("{}px", compact_pixels(self.rem_size))),
    ];

    let mut display = match &self.display {
      Some(current) => vec![
        ("ID", current.id.to_string()),
        ("Bounds", bounds_label(current.bounds)),
        ("Visible area", bounds_label(current.visible_bounds)),
        ("Refresh rate", refresh_rate_label(current.refresh_interval)),
      ],
      None => vec![("Current", "unknown".to_owned())],
    };
    display.push(("Displays", self.display_count.to_string()));

    let mut platform = vec![
      ("OS", os_label(self.os).to_owned()),
      ("Target", target_label(self.target).to_owned()),
      ("Open windows", self.window_count.to_string()),
    ];
    if let Some(gpu) = &self.gpu {
      platform.push(("GPU", gpu.clone()));
    }

    vec![
      InfoGroup {
        title: "Window",
        rows: window,
      },
      InfoGroup {
        title: "Geometry",
        rows: geometry,
      },
      InfoGroup {
        title: "Display",
        rows: display,
      },
      InfoGroup {
        title: "Platform",
        rows: platform,
      },
    ]
  }

  pub(crate) fn report(&self) -> String {
    let mut lines = Vec::new();
    for group in self.groups() {
      lines.push(format!("{}:", group.title));
      lines.extend(
        group
          .rows
          .iter()
          .map(|(label, value)| format!("  {label}: {value}")),
      );
    }
    lines.join("\n")
  }
}

fn window_state_label(state: WindowState) -> &'static str {
  match state {
    WindowState::Windowed => "windowed",
    WindowState::Maximized => "maximized",
    WindowState::Fullscreen => "fullscreen",
  }
}

fn appearance_label(appearance: WindowAppearance) -> &'static str {
  match appearance {
    WindowAppearance::Light => "light",
    WindowAppearance::VibrantLight => "vibrant light",
    WindowAppearance::Dark => "dark",
    WindowAppearance::VibrantDark => "vibrant dark",
  }
}

fn decorations_label(decorations: Decorations) -> String {
  match decorations {
    Decorations::Server => "server".to_owned(),
    Decorations::Client { tiling } => {
      let edges = [
        (tiling.top, "top"),
        (tiling.right, "right"),
        (tiling.bottom, "bottom"),
        (tiling.left, "left"),
      ]
      .into_iter()
      .filter_map(|(tiled, edge)| tiled.then_some(edge))
      .collect::<Vec<_>>();
      if edges.is_empty() {
        "client".to_owned()
      } else {
        format!("client, tiled {}", edges.join(" "))
      }
    }
  }
}

fn os_label(os: OperatingSystem) -> &'static str {
  match os {
    OperatingSystem::Mac => "macOS",
    OperatingSystem::Windows => "Windows",
    OperatingSystem::Linux => "Linux",
    OperatingSystem::FreeBsd => "FreeBSD",
    OperatingSystem::Ios => "iOS",
    OperatingSystem::Android => "Android",
    OperatingSystem::Unknown => "unknown",
  }
}

fn target_label(target: PlatformTarget) -> &'static str {
  match target {
    PlatformTarget::Native => "native",
    PlatformTarget::Web => "web",
  }
}

pub(crate) fn bounds_label(bounds: Bounds<Pixels>) -> String {
  format!(
    "{} at {}, {}",
    compact_size(bounds.size),
    compact_pixels(bounds.origin.x),
    compact_pixels(bounds.origin.y)
  )
}

fn refresh_rate_label(interval: Option<Duration>) -> String {
  interval.filter(|interval| !interval.is_zero()).map_or_else(
    || "unknown".to_owned(),
    |interval| format!("{:.0} Hz", 1.0 / interval.as_secs_f64()),
  )
}

fn yes_no(value: bool) -> &'static str {
  if value { "yes" } else { "no" }
}

pub(crate) fn render_window_info(window: &Window, cx: &App, config: &Config) -> Div {
  let snapshot = WindowSnapshot::capture(window, cx);
  let report = snapshot.report();

  div()
    .flex()
    .flex_col()
    .gap_3()
    .children(snapshot.groups().into_iter().map(|group| {
      section(group.title, config).child(
        div().flex().flex_col().gap_1().children(
          group
            .rows
            .into_iter()
            .map(|(label, value)| geometry_label(label, value, config)),
        ),
      )
    }))
    .child(
      div().flex().child(
        inspector_button(
          "gpui-devtools-copy-window-report",
          "Copy report".to_owned(),
          false,
          false,
          config,
        )
        .on_click(move |_, _, cx| {
          cx.write_to_clipboard(text_clipboard_item(report.clone()));
        }),
      ),
    )
}

#[cfg(test)]
mod tests {
  use super::*;
  use gpui::{Tiling, point, px, size};

  fn snapshot() -> WindowSnapshot {
    WindowSnapshot {
      title: "Demo".into(),
      state: WindowState::Windowed,
      active: true,
      resizable: true,
      decorations: Decorations::Server,
      appearance: WindowAppearance::Dark,
      bounds: Bounds {
        origin: point(px(100.0), px(80.0)),
        size: size(px(1200.0), px(800.0)),
      },
      viewport: size(px(1200.0), px(772.0)),
      scale_factor: 2.0,
      rem_size: px(16.0),
      display: Some(DisplaySnapshot {
        id: 1,
        bounds: Bounds {
          origin: point(px(0.0), px(0.0)),
          size: size(px(1920.0), px(1080.0)),
        },
        visible_bounds: Bounds {
          origin: point(px(0.0), px(25.0)),
          size: size(px(1920.0), px(1055.0)),
        },
        refresh_interval: Some(Duration::from_secs(1) / 120),
      }),
      display_count: 2,
      window_count: 1,
      os: OperatingSystem::Mac,
      target: PlatformTarget::Native,
      gpu: None,
    }
  }

  #[test]
  fn report_lists_every_window_group() {
    assert_eq!(
      snapshot().report(),
      [
        "Window:",
        "  Title: Demo",
        "  State: windowed",
        "  Active: yes",
        "  Resizable: yes",
        "  Decorations: server",
        "  Appearance: dark",
        "Geometry:",
        "  Bounds: 1200 x 800 at 100, 80",
        "  Viewport: 1200 x 772",
        "  Scale factor: 2",
        "  Physical viewport: 2400 x 1544",
        "  Rem size: 16px",
        "Display:",
        "  ID: 1",
        "  Bounds: 1920 x 1080 at 0, 0",
        "  Visible area: 1920 x 1055 at 0, 25",
        "  Refresh rate: 120 Hz",
        "  Displays: 2",
        "Platform:",
        "  OS: macOS",
        "  Target: native",
        "  Open windows: 1",
      ]
      .join("\n")
    );
  }

  #[test]
  fn optional_values_are_skipped_or_marked_unknown() {
    let mut snapshot = snapshot();
    snapshot.title.clear();
    snapshot.display = None;
    snapshot.gpu = Some("llvmpipe (software)".into());

    let report = snapshot.report();
    assert!(!report.contains("Title"), "{report}");
    assert!(
      report.contains("Display:\n  Current: unknown\n  Displays: 2"),
      "{report}"
    );
    assert!(report.contains("  GPU: llvmpipe (software)"), "{report}");
  }

  #[test]
  fn client_decorations_list_tiled_edges() {
    assert_eq!(
      decorations_label(Decorations::Client {
        tiling: Tiling::default()
      }),
      "client"
    );
    assert_eq!(
      decorations_label(Decorations::Client {
        tiling: Tiling {
          top: true,
          left: true,
          right: false,
          bottom: false,
        }
      }),
      "client, tiled top left"
    );
  }

  #[test]
  fn refresh_rates_round_to_whole_hertz() {
    assert_eq!(
      refresh_rate_label(Some(Duration::from_secs(1) / 60)),
      "60 Hz"
    );
    assert_eq!(refresh_rate_label(Some(Duration::ZERO)), "unknown");
    assert_eq!(refresh_rate_label(None), "unknown");
  }
}
