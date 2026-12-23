//! Top-level layout: auto-hiding controls sidebar, central map, bottom timeline.

use crate::app::StormApp;
use crate::state::{AiTab, Mode, PaneMax, PwpfHit};
use radar_core::Moment;

mod ai;
pub(crate) mod alerts;
mod ambient;
mod ensemble;
pub(crate) mod forecast;
mod hrrr;
mod map;
mod midlevel;
mod model_compare;
mod radar_panes;
mod reports;
mod sounding;
mod synoptic;
pub(crate) mod totals;
mod trends;
mod vad;
mod verify;
mod volume3d;
mod youtube;

/// Fixed sidebar width (screen px) used by both the slide offset and the
/// hover hysteresis below — keep the two in sync.
const SIDEBAR_WIDTH: f32 = if cfg!(target_os = "android") {
    160.0
} else {
    250.0
};
/// Pointer distance from the left edge that peeks the sidebar open.
const SIDEBAR_EDGE_PX: f32 = 16.0;
/// Extra x-range past the sidebar that still counts as "inside" so popups,
/// sliders and combo boxes don't slam it shut mid-interaction.
const SIDEBAR_CLOSE_SLOP: f32 = 32.0;
/// Slide animation time (seconds).
const SIDEBAR_ANIM_SECS: f32 = 0.18;

/// Bigger type for the read-heavy phone popups (AI meteorologist, NWS
/// forecast): the default 14 pt body is too small to read on a phone.
pub(super) fn big_text_scale(app: &StormApp) -> f32 {
    if cfg!(target_os = "android") {
        (app.sidebar_scale * 1.45).clamp(1.4, 1.75)
    } else {
        app.sidebar_scale.max(0.5)
    }
}

/// Phone header for the AI window: title, the model name to its right, and a
/// painted ✕ at the far right — and none of the separator rules.
#[cfg(target_os = "android")]
fn ai_phone_header(ui: &mut egui::Ui, title: &str, model: &str) -> (bool, bool) {
    ui.add_space(4.0);
    let mut close = false;
    let mut minimize = false;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).strong().size(20.0));
        ui.add_space(6.0);
        ui.label(egui::RichText::new(model).small().weak());
        let gap = (ui.available_width() - 88.0).max(0.0);
        ui.add_space(gap);
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::click());
        let visuals = ui.style().interact(&resp);
        if resp.hovered() || resp.is_pointer_button_down_on() {
            ui.painter()
                .rect_filled(rect.shrink(4.0), 6.0, visuals.weak_bg_fill);
        }
        // Painted minus: the bundled fonts have no reliable symbol glyph.
        let arm = rect.shrink(14.0);
        let stroke = egui::Stroke::new(2.5, visuals.fg_stroke.color);
        ui.painter().line_segment(
            [
                egui::pos2(arm.left(), rect.center().y),
                egui::pos2(arm.right(), rect.center().y),
            ],
            stroke,
        );
        minimize = resp.clicked();

        let (rect, resp) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::click());
        let visuals = ui.style().interact(&resp);
        if resp.hovered() || resp.is_pointer_button_down_on() {
            ui.painter()
                .rect_filled(rect.shrink(4.0), 6.0, visuals.weak_bg_fill);
        }
        let arm = rect.shrink(14.0);
        let stroke = egui::Stroke::new(2.5, visuals.fg_stroke.color);
        ui.painter()
            .line_segment([arm.left_top(), arm.right_bottom()], stroke);
        ui.painter()
            .line_segment([arm.right_top(), arm.left_bottom()], stroke);
        close = resp.clicked();
    });
    (close, minimize)
}

/// A finger-sized header for the AI/forecast windows on Android: egui's stock
/// title bar sizes itself from the default Heading height, so the 26 pt
/// Android Heading pokes out of the top and loses the top of the title.
/// Returns true when the ✕ is tapped (the caller cannot write the window's
/// `open` flag inside `Window::show` — it is already borrowed).
#[cfg(target_os = "android")]
fn phone_header(ui: &mut egui::Ui, title: &str) -> bool {
    ui.add_space(4.0);
    let mut close = false;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).strong().size(20.0));
        // Put the close box at the real right edge of the row. The old
        // nested right-to-left layout painted the box beside the title but
        // hit-tested it at the far right, so tapping the painted ✕ missed.
        let gap = (ui.available_width() - 44.0).max(0.0);
        ui.add_space(gap);
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::click());
        let visuals = ui.style().interact(&resp);
        if resp.hovered() || resp.is_pointer_button_down_on() {
            ui.painter()
                .rect_filled(rect.shrink(4.0), 6.0, visuals.weak_bg_fill);
        }
        // Painted arms, not a glyph: the bundled fonts have no "✕"
        // (it rendered as a missing-glyph square).
        let arm = rect.shrink(14.0);
        let stroke = egui::Stroke::new(2.5, visuals.fg_stroke.color);
        ui.painter()
            .line_segment([arm.left_top(), arm.right_bottom()], stroke);
        ui.painter()
            .line_segment([arm.right_top(), arm.left_bottom()], stroke);
        close = resp.clicked();
    });
    ui.separator();
    close
}

/// Toggle the chrome-free fullscreen mode (map only; the status bar, timeline,
/// chips, badges and windows all hide). On Android the system status bar is
/// hidden too, so the radar truly fills the screen.
pub(crate) fn set_fullscreen(ctx: &egui::Context, app: &mut StormApp) {
    app.state.fullscreen = !app.state.fullscreen;
    if app.state.fullscreen {
        // The windows disappear with the chrome: drop text focus so Gboard
        // does not stay up over an invisible field.
        if let Some(id) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
    }
    #[cfg(target_os = "android")]
    crate::android_ime::set_system_bars_hidden(app.state.fullscreen);
}

/// Long-press the map (or the 3D pane) to enter/leave fullscreen. A touch
/// held still (egui's `long_touched`) or a mouse held still ~0.6 s both
/// count; the toggle is edge-triggered — one per press, re-armed on release.
pub(crate) fn long_press_toggle_fullscreen(
    ctx: &egui::Context,
    app: &mut StormApp,
    resp: &egui::Response,
) {
    let down = ctx.input(|i| i.pointer.any_down());
    if !down {
        app.state.fullscreen_press_handled = false;
        return;
    }
    if app.state.fullscreen_press_handled {
        return;
    }
    let held_long = resp.long_touched()
        || ctx.input(|i| {
            let p = &i.pointer;
            resp.is_pointer_button_down_on()
                && !p.is_decidedly_dragging()
                && p.press_start_time().is_some_and(|t| i.time - t > 0.6)
        });
    if held_long {
        app.state.fullscreen_press_handled = true;
        set_fullscreen(ctx, app);
    }
}

pub fn layout(ui: &mut egui::Ui, app: &mut StormApp) {
    #[cfg(target_os = "android")]
    {
        // Replay Gboard's commits into egui's event queue before any text
        // field of this frame reads it: egui rebuilds the queue from the new
        // frame's raw input on every frame boundary, so anything pushed after
        // the field has run would be dropped.
        crate::android_ime::pump(ui.ctx(), &mut app.state);
        // The first fix centres the map, loads the nearest radar and points
        // the forecast at the user; the GPS chip asks for a fresh one.
        crate::android_location::apply(ui.ctx(), app);
    }

    // Reset each frame; text fields below set it when they hold focus.
    app.state.text_focus = false;
    app.ensure_terrain();

    // The Android back gesture/button (KEYCODE_BACK) arrives as BrowserBack.
    // Use it to dismiss what is on top: first the chrome-free fullscreen view,
    // then the AI settings popup, then the AI meteorologist window.
    #[cfg(target_os = "android")]
    if ui.ctx().input(|i| i.key_pressed(egui::Key::BrowserBack)) {
        if app.state.fullscreen {
            set_fullscreen(ui.ctx(), app);
        } else if app
            .pane_apps
            .iter()
            .flatten()
            .any(|pane| pane.state.map_controls_open)
        {
            // A secondary pane owns its own Controls state; Back must close
            // it before falling through to the app-level sidebar/windows.
            for pane in app.pane_apps.iter_mut().flatten() {
                pane.state.map_controls_open = false;
            }
        } else if app.state.map_controls_open {
            // Back first returns from SPC outlook to Display, then closes.
            if app.state.map_controls_tab == crate::state::MapControlsTab::Outlook {
                app.state.map_controls_tab = crate::state::MapControlsTab::Display;
            } else {
                app.state.map_controls_open = false;
            }
        } else if app.state.view3d_controls_open {
            app.state.view3d_controls_open = false;
        } else if app.state.synoptic_settings_open {
            app.state.synoptic_settings_open = false;
        } else if app.state.ambient_settings_open {
            app.state.ambient_settings_open = false;
        } else if app.state.synoptic_open {
            app.state.synoptic_open = false;
        } else if app.state.ambient_open {
            app.state.ambient_open = false;
        } else if app.state.ai_settings_open {
            app.state.ai_settings_open = false;
        } else if app.state.ai_open {
            app.state.ai_open = false;
        } else if app.state.outlook_detail_open {
            app.state.outlook_detail_open = false;
        } else if app.state.forecast_pick_mode {
            // Cancel the map pick and bring the forecast back.
            app.state.forecast_pick_mode = false;
            app.state.forecast_reopen_after_pick = false;
            app.state.forecast_open = true;
        } else if app.state.hrrr_open {
            app.state.hrrr_open = false;
        } else if app.state.vad_open {
            app.state.vad_open = false;
        } else if app.state.sounding_open {
            app.state.sounding_open = false;
        } else if app.state.forecast_open && app.state.forecast_videos_tab {
            app.state.forecast_videos_tab = false;
        } else if app.state.forecast_open {
            app.state.forecast_open = false;
        } else if app.state.totals_open {
            app.state.totals_open = false;
        } else if app.state.alert_detail.is_some() {
            app.state.alert_detail = None;
        } else if app.state.alerts_popup_open {
            app.state.alerts_popup_open = false;
        } else if app.state.sidebar_pinned {
            // The Android Settings chip pins the full-screen controls/settings
            // drawer. Back should close that drawer before the system gets the
            // gesture and leaves the app.
            app.state.sidebar_pinned = false;
            app.state.sidebar_dismissed = true;
        }
    }

    // True fullscreen: nothing but the radar map — no status bar, timeline,
    // chips, badges or windows. Long-press again (or Esc on a desktop)
    // brings the chrome back.
    if app.state.fullscreen {
        if ui.ctx().input(|i| i.key_pressed(egui::Key::Escape)) {
            set_fullscreen(ui.ctx(), app);
        }
        // Dual/quad fullscreen: both radar panes stay visible, but every
        // app-level control, badge and timeline disappears.
        if app.state.radar_panes > 1 {
            egui::CentralPanel::default().show(ui, |ui| {
                radar_panes::show_fullscreen(ui, app);
            });
            return;
        }
        // Android fullscreen keeps the timeline scrubber: a long-press gives
        // the map the whole screen, but the user still needs to scrub the
        // loop without leaving fullscreen. Desktop stays map-only.
        #[cfg(target_os = "android")]
        egui::Panel::bottom("fullscreen_timeline").show(ui, |ui| {
            crate::timeline::timeline(ui, app);
            let inset = ui.ctx().input(|i| i.safe_area_insets().0.bottom).max(24.0);
            ui.add_space(inset);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            crate::ui::map::map(ui, app);
            app.map_rect_at = Some(ui.available_rect_before_wrap());
        });
        return;
    }

    // Android: the app window is full-screen and the system status bar is
    // drawn on top of it. Without a status panel above the map, the phone's
    // taller portrait status bar overlapped the sidebar header, clipping the
    // title and Close button. Reserve the full portrait safe height; landscape
    // keeps the smaller inset so it does not leave a dead band.
    #[cfg(target_os = "android")]
    egui::Panel::top("android_top_inset").show(ui, |ui| {
        let content = ui.ctx().content_rect();
        let portrait = content.height() > content.width();
        let inset = ui
            .ctx()
            .input(|i| i.safe_area_insets().0.top)
            .max(if portrait { 58.0 } else { 26.0 });
        ui.add_space(inset);
    });

    // Bottom timeline scrubber.
    egui::Panel::bottom("timeline").show(ui, |ui| {
        crate::timeline::timeline(ui, app);
        // Android 15 draws edge-to-edge, so the gesture bar can overlay the
        // bottom of the window even though the top inset is reported. Reserve
        // the bottom safe area inside the timeline panel: on the first frame
        // there is no scrub strip yet, and without this the short Play row was
        // clipped behind the gesture bar until radar frames arrived and made
        // the panel taller.
        #[cfg(target_os = "android")]
        {
            let inset = ui.ctx().input(|i| i.safe_area_insets().0.bottom).max(24.0);
            ui.add_space(inset);
        }
    });

    // Middle rect (between top/bottom bars) before CentralPanel consumes it —
    // the overlay sidebar is positioned in these screen coords so it never
    // covers the status bar or timeline.
    let middle = ui.available_rect_before_wrap();

    // Central area: the map, or the map split with the 3D volume pane. The
    // sidebar floats above the panes instead of reserving space, so peeking
    // it in never resizes them (and never triggers a radar re-raster).
    let mut pane_area = middle;
    egui::CentralPanel::default().show(ui, |ui| {
        // The AI window fills exactly this pane (the real map area, below the
        // status bar and above the timeline). `middle` above is captured
        // before the panel settles and can be a few points too high, which
        // tucked the window under the Android status bar.
        pane_area = ui.max_rect();
        central_panes(ui, app);
    });

    // Floating auto-hide sidebar, drawn over the map.
    sidebar_overlay(ui.ctx(), app, middle);

    // First-run radar loading: stay up until a live frame is actually painted.
    startup_loading_overlay(ui.ctx(), app);

    // Armed map pick: the forecast window is minimised, so tell the user
    // what the next tap does (and give them a way out).
    forecast_pick_hint(ui.ctx(), app, middle);

    // Downloaded radar history (from the timeline's "Downloaded…" button).
    crate::timeline::downloads_window(ui.ctx(), app);

    // Alerts browser and NOAA detail: both fill the map pane on a phone,
    // like the AI/forecast/totals windows.
    alerts::alerts_popup(ui.ctx(), app, pane_area);
    alerts::alert_detail_popup(ui.ctx(), app, pane_area);

    // AI meteorologist: the optional brief / question window and its settings.
    ai::ai_windows(ui.ctx(), app, pane_area);

    // NWS forecast window (station by default, or a point picked on the map).
    forecast::forecast_window(ui.ctx(), app, pane_area);
    sounding::sounding_window(ui.ctx(), app, pane_area);
    hrrr::hrrr_window(ui.ctx(), app, pane_area);
    ensemble::ensemble_window(ui.ctx(), app, pane_area);
    model_compare::model_compare_window(ui.ctx(), app, pane_area);
    midlevel::midlevel_window(ui.ctx(), app, pane_area);
    vad::vad_window(ui.ctx(), app, pane_area);
    totals::totals_window(ui.ctx(), app, pane_area);
    verify::verification_window(ui.ctx(), app, pane_area);
    trends::storm_trends_window(ui.ctx(), app, pane_area);
    youtube::youtube_window(ui.ctx(), app, pane_area);
    youtube::youtube_player_window(ui.ctx(), app, pane_area);
    synoptic::synoptic_window(ui.ctx(), app, pane_area);
    ambient::ambient_window(ui.ctx(), app, pane_area);
    synoptic::synoptic_settings_window(ui.ctx(), app, pane_area);
    ambient::ambient_settings_window(ui.ctx(), app, pane_area);

    // Archive popup (opened from Settings).
    archive_window(ui.ctx(), app, pane_area);

    // Self-update: centred modal offering a newer release.
    #[cfg(any(target_os = "android", windows, target_os = "linux"))]
    crate::ui::update_dialog(ui.ctx(), app);

    // Per-pane control windows (opened from each pane's bottom-right chip).
    // Secondary windows are drawn here, at the same app-level stage as pane
    // 1's window, so they use exactly the same template/rect instead of being
    // clipped by the pane that spawned them.
    map_controls_window(ui.ctx(), app, pane_area, 0, app.state.radar_panes > 1);
    for slot in 0..app.state.radar_panes.saturating_sub(1) {
        if let Some(mut pane_app) = app.pane_apps.get_mut(slot).and_then(Option::take) {
            map_controls_window(
                ui.ctx(),
                pane_app.as_mut(),
                pane_area,
                slot + 1,
                app.state.radar_panes > 1,
            );
            if let Some(slot_app) = app.pane_apps.get_mut(slot) {
                *slot_app = Some(pane_app);
            }
        }
    }
    view3d_controls_window(ui.ctx(), app);

    // Product explainer (the (i) beside the Product selector).
    product_help_window(ui.ctx(), app);

    // SPC discussion popup (clicking an outlook outline).
    outlook_detail_window(ui.ctx(), app, pane_area);
    // WPC WSSI impact popup (clicking a winter outlook outline).
    wpc_detail_window(ui.ctx(), app, pane_area);
    // WPC PWPF snow/ice amount popup (clicking a band or the ice raster).
    pwpf_detail_window(ui.ctx(), app, pane_area);
    reports::lsr_detail_window(ui.ctx(), app, pane_area);
    reports::mcd_detail_window(ui.ctx(), app, pane_area);

    // Archived NWS text for a historical warning (clicked on the map).
    alerts::archive_detail_popup(ui.ctx(), app, pane_area);

    // "Really load the last 2 hours?" confirmation, drawn over everything.
    last_two_hours_confirm(ui.ctx(), app);

    // "Really clear …?" confirmation, drawn over everything. Rendered after
    // the panels so it isn't clipped by them; the Settings menu closes
    // itself before opening this.
    confirm_clear_dialog(ui.ctx(), app);
}

/// Large first-run loading card. It is shown from app launch until the first
/// live radar raster has actually been painted, not merely until the download
/// reports complete. On cellular the newest Level II volume can take several
/// seconds, and a blank map otherwise looks like a stalled app.
fn startup_loading_overlay(ctx: &egui::Context, app: &mut StormApp) {
    if app.state.startup_radar_visible {
        return;
    }
    // No live radar is expected while FutureCast is the active map.
    if app.state.show_futurecast {
        app.state.startup_radar_visible = true;
        return;
    }
    // Do not cover a window the user has explicitly opened.
    if app.state.ai_open
        || app.state.forecast_open
        || app.state.map_controls_open
        || app
            .pane_apps
            .iter()
            .flatten()
            .any(|pane| pane.state.map_controls_open)
    {
        return;
    }

    let scale = app.sidebar_scale.max(0.5);
    let p = app.state.load_progress.clone();
    let finished = p.as_ref().is_some_and(|p| p.total > 0 && p.done >= p.total);
    let title = if finished {
        "Preparing the radar display"
    } else if p.as_ref().is_some_and(|p| p.cached) {
        "Loading radar data from the cache"
    } else if p.is_some() {
        "Downloading the latest radar data"
    } else {
        "Checking for the latest radar scan"
    };
    let detail = p.as_ref().map_or_else(
        || "The map will appear as soon as the newest volume is ready.".to_string(),
        |p| {
            if p.total > 0 {
                format!("{} · {} of {} scans", p.label, p.done, p.total)
            } else {
                p.label.clone()
            }
        },
    );
    let progress = p
        .as_ref()
        .filter(|p| p.total > 0)
        .map(|p| (p.done as f32 / p.total as f32, p.done, p.total));

    egui::Area::new(egui::Id::new("stormscope.startup_loading"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .constrain(true)
        .interactable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .fill(egui::Color32::from_black_alpha(242))
                .stroke(egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(150, 210, 255, 110),
                ))
                .show(ui, |ui| {
                    ui.set_min_width(520.0 * scale);
                    ui.add_space(8.0 * scale);
                    ui.vertical_centered(|ui| {
                        ui.add(egui::Spinner::new().size(38.0 * scale));
                        ui.add_space(12.0 * scale);
                        ui.label(egui::RichText::new(title).strong().size(23.0 * scale));
                        ui.add_space(6.0 * scale);
                        ui.label(egui::RichText::new(detail).size(14.0 * scale).weak());
                        if let Some((fraction, done, total)) = progress {
                            ui.add_space(14.0 * scale);
                            ui.add(
                                egui::ProgressBar::new(fraction)
                                    .desired_width(360.0 * scale)
                                    .text(format!("{done}/{total}")),
                            );
                        }
                        ui.add_space(4.0 * scale);
                    });
                    ui.add_space(6.0 * scale);
                });
        });
    ctx.request_repaint_after(std::time::Duration::from_millis(33));
}

/// While a map pick is armed the forecast window is minimised so the map is
/// tappable; this pill says what the next tap does and offers a way back.
fn forecast_pick_hint(ctx: &egui::Context, app: &mut StormApp, middle: egui::Rect) {
    if !app.state.forecast_pick_mode {
        return;
    }
    let scale = app.sidebar_scale.max(0.5);
    let top = middle.min.y - ctx.content_rect().min.y + 12.0 * scale;
    let mut cancel = false;
    egui::Area::new(egui::Id::new("stormscope.forecast_pick_hint"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_TOP, [0.0, top])
        .constrain(true)
        .fade_in(false)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .fill(egui::Color32::from_black_alpha(230))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Tap the map to forecast that spot")
                                .strong()
                                .size(if cfg!(target_os = "android") {
                                    15.0
                                } else {
                                    13.0 * scale
                                }),
                        );
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
        });
    if cancel {
        app.state.forecast_pick_mode = false;
        app.state.forecast_reopen_after_pick = false;
        app.state.forecast_open = true;
    }
}

/// Analysis windows a secondary radar pane can open from its map Controls.
/// They use the pane app's own state/data, and the same full-window treatment
/// as the primary app.
pub(crate) fn secondary_analysis_windows(
    ctx: &egui::Context,
    app: &mut StormApp,
    area: egui::Rect,
) {
    // Detail and analysis windows live with the pane that was clicked so
    // secondary panes are fully interactive (warnings, reports, outlooks,
    // stations, and analysis popups).
    alerts::alert_detail_popup(ctx, app, area);
    alerts::archive_detail_popup(ctx, app, area);
    outlook_detail_window(ctx, app, area);
    wpc_detail_window(ctx, app, area);
    pwpf_detail_window(ctx, app, area);
    reports::lsr_detail_window(ctx, app, area);
    reports::mcd_detail_window(ctx, app, area);
    synoptic::synoptic_window(ctx, app, area);
    ambient::ambient_window(ctx, app, area);
    sounding::sounding_window(ctx, app, area);
    hrrr::hrrr_window(ctx, app, area);
    ensemble::ensemble_window(ctx, app, area);
    model_compare::model_compare_window(ctx, app, area);
    midlevel::midlevel_window(ctx, app, area);
    vad::vad_window(ctx, app, area);
    totals::totals_window(ctx, app, area);
    verify::verification_window(ctx, app, area);
    trends::storm_trends_window(ctx, app, area);
}

/// The central area: 2D map alone, or side-by-side with the 3D volume pane.
///
/// Panes carry small chips in their top-right corner ("Max" / "Split" /
/// "Fit") drawn *after* the panes so they sit on top of the map's
/// interaction widget — the pointer lands on the chip, not the map. The
/// split divider is a drag strip between the two panes.
fn central_panes(ui: &mut egui::Ui, app: &mut StormApp) {
    let full = ui.available_rect_before_wrap();
    let scale = app.sidebar_scale.max(0.5);
    let chip_y = |rect: egui::Rect| rect.min.y + 8.0 * scale;

    if !app.state.view3d_open && radar_panes::show(ui, app) {
        return;
    }

    match (app.state.view3d_open, app.state.pane_max) {
        // 3D closed: the map. The 3D pane is opened from the sidebar's
        // "3D radar pane" checkbox; no map chip competes with the map.
        (false, _) => {
            crate::ui::map::map(ui, app);
            app.map_rect_at = Some(full);
            #[cfg(target_os = "android")]
            let controls = {
                // Bottom-left: Settings (AI sits above it). Bottom-right,
                // bottom to top: Controls, GPS.
                let side = map_chip_side(scale);
                let _settings = settings_chip(
                    ui,
                    egui::pos2(full.min.x + 8.0 * scale + side, bottom_right(full, scale).y),
                    app,
                    scale,
                );
                let controls = controls_chip(
                    ui,
                    bottom_right(full, scale),
                    scale,
                    "Map display controls (Min dBZ, opacity)",
                );
                gps_chip(
                    ui,
                    egui::pos2(controls.rect.max.x, controls.rect.min.y - 10.0 * scale),
                    app,
                    scale,
                );
                controls
            };
            #[cfg(not(target_os = "android"))]
            let controls = controls_chip(
                ui,
                bottom_right(full, scale),
                scale,
                "Map display controls (Min dBZ, opacity)",
            );
            if controls.clicked() {
                app.state.map_controls_open = !app.state.map_controls_open;
            }
            ai_chip(ui, full, app, scale);
        }
        // The 3D pane maximized: volume fills the middle, "Split" brings the
        // map back and "Fit" re-frames the camera.
        (true, PaneMax::View3d) => {
            crate::ui::volume3d::show_pane(ui, app, full);
            app.view3d_rect_at = Some(full);
            let fit = pane_chip(
                ui,
                egui::pos2(full.max.x - 8.0 * scale, chip_y(full)),
                "Fit",
                scale,
            )
            .on_hover_text("Re-fit the camera to this volume");
            let split = pane_chip(
                ui,
                egui::pos2(fit.rect.min.x - 6.0 * scale, chip_y(full)),
                "Split",
                scale,
            )
            .on_hover_text("Show the 2D map beside the 3D view again");
            if fit.clicked() {
                crate::ui::volume3d::fit_view(&mut app.state);
            }
            if split.clicked() {
                app.state.pane_max = PaneMax::None;
            }
            let controls = controls_chip(
                ui,
                bottom_right(full, scale),
                scale,
                "3D display controls (echo, opacity, height, tilt, altitude)",
            );
            if controls.clicked() {
                app.state.view3d_controls_open = !app.state.view3d_controls_open;
            }
        }
        // The map maximized (3D still on, one click away).
        (true, PaneMax::Map) => {
            crate::ui::map::map(ui, app);
            app.map_rect_at = Some(full);
            let split = pane_chip_bottom_centered(
                ui,
                full.center().x,
                full.max.y - 8.0 * scale,
                "Split",
                scale,
            )
            .on_hover_text("Show the 3D view beside the map again");
            if split.clicked() {
                app.state.pane_max = PaneMax::None;
            }
            #[cfg(target_os = "android")]
            let controls = {
                let side = map_chip_side(scale);
                let _settings = settings_chip(
                    ui,
                    egui::pos2(full.min.x + 8.0 * scale + side, bottom_right(full, scale).y),
                    app,
                    scale,
                );
                let controls = controls_chip(
                    ui,
                    bottom_right(full, scale),
                    scale,
                    "Map display controls (Min dBZ, opacity)",
                );
                gps_chip(
                    ui,
                    egui::pos2(controls.rect.max.x, controls.rect.min.y - 10.0 * scale),
                    app,
                    scale,
                );
                controls
            };
            #[cfg(not(target_os = "android"))]
            let controls = controls_chip(
                ui,
                bottom_right(full, scale),
                scale,
                "Map display controls (Min dBZ, opacity)",
            );
            if controls.clicked() {
                app.state.map_controls_open = !app.state.map_controls_open;
            }
            ai_chip(ui, full, app, scale);
        }
        // Side-by-side split with a draggable divider. On a phone in portrait
        // the split stacks vertically (map on top, volume below) instead —
        // side-by-side panes there are too narrow to be useful.
        (true, PaneMax::None) => {
            let portrait = cfg!(target_os = "android") && full.height() > full.width();
            let frac = app.state.pane_split.clamp(0.25, 0.75);
            // Wider on touch so a finger can grab it.
            let div_w = if cfg!(target_os = "android") {
                20.0
            } else {
                7.0
            };
            let (map_rect, div_rect, v3_rect) = if portrait {
                let usable = (full.height() - div_w).max(80.0);
                let map_rect =
                    egui::Rect::from_min_size(full.min, egui::vec2(full.width(), usable * frac));
                let div_rect = egui::Rect::from_min_size(
                    egui::pos2(full.min.x, map_rect.max.y),
                    egui::vec2(full.width(), div_w),
                );
                let v3_rect =
                    egui::Rect::from_min_max(egui::pos2(full.min.x, div_rect.max.y), full.max);
                (map_rect, div_rect, v3_rect)
            } else {
                let usable = (full.width() - div_w).max(80.0);
                let map_rect =
                    egui::Rect::from_min_size(full.min, egui::vec2(usable * frac, full.height()));
                let div_rect = egui::Rect::from_min_size(
                    egui::pos2(map_rect.max.x, full.min.y),
                    egui::vec2(div_w, full.height()),
                );
                let v3_rect =
                    egui::Rect::from_min_max(egui::pos2(div_rect.max.x, full.min.y), full.max);
                (map_rect, div_rect, v3_rect)
            };

            ui.scope_builder(egui::UiBuilder::new().max_rect(map_rect), |ui| {
                crate::ui::map::map(ui, app);
            });

            // Divider: drag to re-balance the panes (map keeps 25–75%).
            let resp = ui.interact(
                div_rect,
                egui::Id::new("stormscope.pane.divider"),
                egui::Sense::drag(),
            );
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(if portrait {
                    egui::CursorIcon::ResizeVertical
                } else {
                    egui::CursorIcon::ResizeHorizontal
                });
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    app.state.pane_split = if portrait {
                        ((p.y - full.min.y) / full.height().max(1.0)).clamp(0.25, 0.75)
                    } else {
                        ((p.x - full.min.x) / full.width().max(1.0)).clamp(0.25, 0.75)
                    };
                }
            }
            ui.painter()
                .rect_filled(div_rect, 0.0, egui::Color32::from_rgb(44, 48, 56));

            crate::ui::volume3d::show_pane(ui, app, v3_rect);

            ai_chip(ui, map_rect, app, scale);
            let map_max = pane_chip_bottom_centered(
                ui,
                map_rect.center().x,
                map_rect.max.y - 8.0 * scale,
                "Max",
                scale,
            )
            .on_hover_text("Maximize the 2D map");
            let fit = pane_chip(
                ui,
                egui::pos2(v3_rect.max.x - 8.0 * scale, chip_y(v3_rect)),
                "Fit",
                scale,
            )
            .on_hover_text("Re-fit the camera to this volume");
            let v3_max = pane_chip(
                ui,
                egui::pos2(fit.rect.min.x - 6.0 * scale, chip_y(v3_rect)),
                "Max",
                scale,
            )
            .on_hover_text("Maximize the 3D view");
            if map_max.clicked() {
                app.state.pane_max = PaneMax::Map;
            }
            if fit.clicked() {
                crate::ui::volume3d::fit_view(&mut app.state);
            }
            if v3_max.clicked() {
                app.state.pane_max = PaneMax::View3d;
            }
            app.map_rect_at = Some(map_rect);
            app.view3d_rect_at = Some(v3_rect);
            #[cfg(target_os = "android")]
            let map_controls = {
                let side = map_chip_side(scale);
                let _settings = settings_chip(
                    ui,
                    egui::pos2(
                        map_rect.min.x + 8.0 * scale + side,
                        bottom_right(map_rect, scale).y,
                    ),
                    app,
                    scale,
                );
                let controls = controls_chip(
                    ui,
                    bottom_right(map_rect, scale),
                    scale,
                    "Map display controls (Min dBZ, opacity)",
                );
                gps_chip(
                    ui,
                    egui::pos2(controls.rect.max.x, controls.rect.min.y - 10.0 * scale),
                    app,
                    scale,
                );
                controls
            };
            #[cfg(not(target_os = "android"))]
            let map_controls = controls_chip(
                ui,
                bottom_right(map_rect, scale),
                scale,
                "Map display controls (Min dBZ, opacity)",
            );
            let v3_controls = controls_chip(
                ui,
                bottom_right(v3_rect, scale),
                scale,
                "3D display controls (echo, opacity, height, tilt, altitude)",
            );
            if map_controls.clicked() {
                app.state.map_controls_open = !app.state.map_controls_open;
            }
            if v3_controls.clicked() {
                app.state.view3d_controls_open = !app.state.view3d_controls_open;
            }
        }
    }
}

/// Bottom-right anchor for a pane's chips.
fn bottom_right(rect: egui::Rect, scale: f32) -> egui::Pos2 {
    egui::pos2(rect.max.x - 8.0 * scale, rect.max.y - 8.0 * scale)
}

/// Side length of the phone/tablet icon chips. High-res tablets report a much
/// larger sidebar scale than phones; without a cap the Settings / Controls /
/// GPS targets become enormous. 1.1× the 62 pt phone target keeps them large
/// enough for touch while staying compact on a Pixel Tablet.
pub(crate) fn map_chip_side(scale: f32) -> f32 {
    62.0 * scale.min(1.1)
}

/// Android: a visible "Settings" chip that opens the controls sidebar. Touch
/// has no hover, so the auto-hide sidebar needs an explicit opener next to the
/// map's own Controls chip.
#[cfg(target_os = "android")]
#[derive(Clone, Copy)]
enum MapChipIcon {
    Gear,
    Sliders,
}

/// Big icon-only map control used by the phone stack.
#[cfg(target_os = "android")]
fn pane_icon_chip_bottom(
    ui: &mut egui::Ui,
    right_bottom: egui::Pos2,
    icon: MapChipIcon,
    label: &str,
    scale: f32,
) -> egui::Response {
    let side = map_chip_side(scale);
    let scale = side / 62.0;
    let rect = egui::Rect::from_min_size(
        egui::pos2(right_bottom.x - side, right_bottom.y - side),
        egui::vec2(side, side),
    );
    let response = ui
        .interact(
            rect,
            egui::Id::new((
                "stormscope.map_icon",
                label,
                right_bottom.x.to_bits(),
                right_bottom.y.to_bits(),
            )),
            egui::Sense::click(),
        )
        .on_hover_text(label);
    let pressed = response.is_pointer_button_down_on();
    ui.painter().rect_filled(
        rect,
        16.0 * scale,
        egui::Color32::from_black_alpha(if response.hovered() || pressed {
            255
        } else {
            242
        }),
    );
    ui.painter().rect_stroke(
        rect,
        16.0 * scale,
        egui::Stroke::new(
            1.2 * scale,
            egui::Color32::from_white_alpha(if response.hovered() { 120 } else { 65 }),
        ),
        egui::StrokeKind::Inside,
    );
    let c = rect.center();
    let ink = egui::Color32::from_gray(236);
    let stroke = egui::Stroke::new(2.6 * scale, ink);
    match icon {
        MapChipIcon::Gear => {
            let r = 10.5 * scale;
            ui.painter().circle_stroke(c, r, stroke);
            for tooth in 0..8 {
                let a = tooth as f32 * std::f32::consts::TAU / 8.0;
                let d = egui::vec2(a.cos(), a.sin());
                ui.painter().line_segment(
                    [c + d * (r + 2.0 * scale), c + d * (r + 6.5 * scale)],
                    egui::Stroke::new(3.4 * scale, ink),
                );
            }
            ui.painter().circle_filled(c, 3.2 * scale, ink);
        }
        MapChipIcon::Sliders => {
            for (i, xoff) in [-7.0_f32, 4.0, -2.0].into_iter().enumerate() {
                let y = c.y + (i as f32 - 1.0) * 10.0 * scale;
                ui.painter().line_segment(
                    [
                        egui::pos2(c.x - 15.0 * scale, y),
                        egui::pos2(c.x + 15.0 * scale, y),
                    ],
                    egui::Stroke::new(2.4 * scale, ink),
                );
                ui.painter()
                    .circle_filled(egui::pos2(c.x + xoff * scale, y), 3.6 * scale, ink);
            }
        }
    }
    response
}

#[cfg(target_os = "android")]
fn settings_chip(
    ui: &mut egui::Ui,
    right_bottom: egui::Pos2,
    app: &mut StormApp,
    scale: f32,
) -> egui::Response {
    let chip = pane_icon_chip_bottom(ui, right_bottom, MapChipIcon::Gear, "Settings", scale)
        .on_hover_text("Open or hide the controls sidebar");
    if chip.clicked() {
        // Toggle: tapping again (or the close button in the header) closes it.
        app.state.sidebar_pinned = !app.state.sidebar_pinned;
    }
    chip
}

/// The map/3D "Controls" chip: a big sliders icon on phones, the original
/// text chip on desktop.
fn controls_chip(
    ui: &mut egui::Ui,
    right_bottom: egui::Pos2,
    scale: f32,
    hover: &str,
) -> egui::Response {
    #[cfg(target_os = "android")]
    {
        pane_icon_chip_bottom(ui, right_bottom, MapChipIcon::Sliders, "Controls", scale)
            .on_hover_text(hover)
    }
    #[cfg(not(target_os = "android"))]
    {
        pane_chip_bottom(ui, right_bottom, "Controls", scale).on_hover_text(hover)
    }
}

/// Like [`pane_chip`], but pinned by its bottom-right corner.
fn pane_chip_bottom(
    ui: &mut egui::Ui,
    right_bottom: egui::Pos2,
    label: &str,
    scale: f32,
) -> egui::Response {
    let font = chip_font_size(ui) * scale;
    let galley = chip_galley(ui, label, font);
    let size = galley.size() + chip_padding() * scale;
    let rect = egui::Rect::from_min_size(
        egui::pos2(right_bottom.x - size.x, right_bottom.y - size.y),
        size,
    );
    chip_button(ui, rect, label, font)
}

/// A chip pinned by the bottom edge and centred horizontally (`centre_x` is
/// the chip's middle). Used for the 3D opener at the bottom of the map.
fn pane_chip_bottom_centered(
    ui: &mut egui::Ui,
    centre_x: f32,
    bottom_y: f32,
    label: &str,
    scale: f32,
) -> egui::Response {
    let font = chip_font_size(ui) * scale;
    let galley = chip_galley(ui, label, font);
    let size = galley.size() + chip_padding() * scale;
    let rect =
        egui::Rect::from_min_size(egui::pos2(centre_x - size.x / 2.0, bottom_y - size.y), size);
    chip_button(ui, rect, label, font)
}

/// Android: a compact "locate me" button above the map's Controls chip. A
/// painted crosshair (the bundled fonts have no GPS glyph) that turns amber
/// while a fix is outstanding.
#[cfg(target_os = "android")]
fn gps_chip(ui: &mut egui::Ui, right_bottom: egui::Pos2, app: &mut StormApp, scale: f32) {
    // Match the capped Settings/Controls icon target exactly.
    let size = egui::vec2(map_chip_side(scale), map_chip_side(scale));
    let rect = egui::Rect::from_min_size(
        egui::pos2(right_bottom.x - size.x, right_bottom.y - size.y),
        size,
    );
    let scale = map_chip_side(scale) / 62.0;
    let resp = ui
        .interact(
            rect,
            egui::Id::new("stormscope.gps_chip"),
            egui::Sense::click(),
        )
        .on_hover_text("Get a fresh GPS fix: centre the map here and select the nearest radar");
    let pressed = resp.is_pointer_button_down_on();
    ui.painter().rect_filled(
        rect,
        12.0,
        egui::Color32::from_black_alpha(if resp.hovered() || pressed { 255 } else { 240 }),
    );

    let waiting = app.state.gps_waiting;
    let color = if waiting {
        egui::Color32::from_rgb(255, 200, 80)
    } else {
        egui::Color32::from_gray(228)
    };
    let c = rect.center();
    let r = 11.0 * scale;
    let stroke = egui::Stroke::new(2.4 * scale, color);
    ui.painter().circle_stroke(c, r, stroke);
    ui.painter().circle_filled(c, 2.8 * scale, color);
    for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
        let d = egui::vec2(dx, dy);
        ui.painter().line_segment(
            [c + d * (r + 3.0 * scale), c + d * (r + 9.0 * scale)],
            stroke,
        );
    }
    if waiting {
        // A slow pulse makes the button legible as "working" on a phone
        // (hover text is not discoverable by touch).
        let pulse = 0.5 + 0.5 * (ui.ctx().input(|i| i.time) * 3.0).sin() as f32;
        ui.painter().circle_stroke(
            c,
            r + 6.0 * scale,
            egui::Stroke::new(1.5 * scale, color.gamma_multiply(pulse)),
        );
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
    }

    if resp.clicked() {
        crate::android_location::request(&mut app.state);
    }
}

/// The AI meteorologist opener, bottom-left of whichever 2D map is on screen.
/// A round button that pulses while the meteorologist is thinking or speaking.
/// Hidden until an AI API key is configured; Settings still exposes the AI
/// configuration so a key can be added later.
fn ai_chip(ui: &mut egui::Ui, rect: egui::Rect, app: &mut StormApp, scale: f32) {
    if app.state.ai_api_key.trim().is_empty() {
        return;
    }
    let android = cfg!(target_os = "android");
    // Desktop AI is a compact utility button; phone/tablet keeps a fingertip
    // target, capped so a high-res tablet does not get an oversized circle.
    let android_scale = if android {
        map_chip_side(scale) / 62.0
    } else {
        scale
    };
    let diameter = if android {
        58.0 * android_scale
    } else {
        36.0 * scale
    };
    // On Android the Settings gear owns the bottom-left corner; put the AI
    // circle directly above it. Desktops keep the AI button at the bottom.
    let lift = if android {
        map_chip_side(scale) + 10.0 * android_scale
    } else {
        0.0
    };
    let x = rect.min.x + 8.0 * scale + if android { 2.0 * scale } else { 0.0 };
    let bottom_left = egui::pos2(x, rect.max.y - 8.0 * scale - lift);
    let center = egui::pos2(
        bottom_left.x + diameter * 0.5,
        bottom_left.y - diameter * 0.5,
    );
    let circle = egui::Rect::from_center_size(center, egui::vec2(diameter, diameter));
    let resp = ui
        .interact(
            circle,
            egui::Id::new("stormscope.ai_circle"),
            egui::Sense::click(),
        )
        .on_hover_text(
            "AI meteorologist: ask about the radar, warnings and forecast. It can move the \
             2D/3D maps to show its answer.",
        );
    // Glow while either side is talking: the spotter's microphone level (or
    // an in-flight transcript) on one side, the model's audio on the other.
    let user_talking = app.state.voice_convo
        && (app.state.voice_level > 0.04 || !app.state.voice_partial.trim().is_empty());
    let active = app.state.voice_speaking
        || user_talking
        || app.state.ai_pending
        || app.live_ai.in_flight.is_some();
    let time = ui.ctx().input(|i| i.time) as f32;
    let pulse = 0.5 + 0.5 * (time * 6.0).sin();
    let accent = egui::Color32::from_rgb(90, 180, 255);
    if active {
        ui.painter().circle_filled(
            center,
            diameter * 0.5 + 5.0 * scale,
            accented_alpha(accent, 70.0 * pulse),
        );
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(60));
    }
    ui.painter().circle_filled(
        center,
        diameter * 0.5,
        egui::Color32::from_black_alpha(if resp.hovered() { 255 } else { 240 }),
    );
    let ring = if active {
        accent
    } else {
        egui::Color32::from_gray(228)
    };
    ui.painter()
        .circle_stroke(center, diameter * 0.5, egui::Stroke::new(2.0 * scale, ring));
    if active {
        ui.painter().circle_stroke(
            center,
            diameter * 0.5 + 4.0 * scale,
            egui::Stroke::new(2.0 * scale, ring.gamma_multiply(pulse)),
        );
    }
    ui.painter().text(
        center,
        egui::Align2::CENTER_CENTER,
        "AI",
        egui::FontId::proportional(if android {
            20.0 * android_scale
        } else {
            13.0 * scale
        }),
        egui::Color32::from_gray(235),
    );
    // Small green live dot plus unread count. The dot is deliberately outside
    // the AI text so it reads as a mode, not a status of the last answer.
    if app.state.live_ai_enabled {
        let dot = egui::pos2(center.x + diameter * 0.34, center.y - diameter * 0.34);
        ui.painter()
            .circle_filled(dot, 7.0 * scale, egui::Color32::from_rgb(110, 220, 150));
        ui.painter().circle_stroke(
            dot,
            7.0 * scale,
            egui::Stroke::new(1.0 * scale, egui::Color32::from_black_alpha(220)),
        );
        if app.live_ai.unread > 0 {
            ui.painter().text(
                dot,
                egui::Align2::CENTER_CENTER,
                app.live_ai.unread.min(9).to_string(),
                egui::FontId::proportional(9.0 * scale),
                egui::Color32::from_black_alpha(230),
            );
        }
    }
    if resp.clicked() {
        log::debug!("AI meteorologist circle clicked");
        if app.live_ai.unread > 0 && app.state.live_ai_enabled {
            app.state.ai_tab = AiTab::Live;
        }
        if app.state.ai_open && !app.state.ai_compact {
            app.state.ai_compact = true;
        } else {
            app.state.ai_open = true;
            app.state.ai_compact = false;
        }
    }
}

fn accented_alpha(color: egui::Color32, alpha: f32) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        alpha.clamp(0.0, 255.0) as u8,
    )
}

/// Place a controls window near the matching pane's bottom-right, clamped
/// into the screen. `pane` is the pane's last drawn rect (None before first
/// layout: falls back to the screen corner).
fn anchored_pos(
    ctx: &egui::Context,
    pane: Option<egui::Rect>,
    size: egui::Vec2,
    scale: f32,
) -> egui::Pos2 {
    let screen = ctx.content_rect();
    let bounds = pane.unwrap_or(screen);
    let margin = 12.0 * scale;
    let want = egui::pos2(
        bounds.max.x - size.x - margin,
        bounds.max.y - size.y - margin - 26.0 * scale,
    );
    egui::pos2(
        want.x.clamp(
            bounds.min.x + margin,
            (bounds.max.x - size.x - margin).max(bounds.min.x + margin),
        ),
        want.y.clamp(
            bounds.min.y + margin,
            (bounds.max.y - size.y - margin).max(bounds.min.y + margin),
        ),
    )
}

/// Wheel over one of a control window's sliders adjusts it (one notch, one
/// step) and consumes the event, so the pane underneath cannot zoom.
fn control_window_wheel(
    ui: &egui::Ui,
    sliders: &[(u8, egui::Rect)],
    mut apply: impl FnMut(u8, f32),
) {
    let Some((target, _)) = sliders.iter().find(|(_, r)| ui.rect_contains_pointer(*r)) else {
        return;
    };
    let acc_id = ui.id().with("wheel_acc");
    let mut acc = ui.ctx().data(|d| d.get_temp::<f32>(acc_id)).unwrap_or(0.0);
    let steps = ui
        .ctx()
        .input_mut(|i| map::consume_wheel_steps(&mut i.events, &mut acc));
    ui.ctx().data_mut(|d| d.insert_temp(acc_id, acc));
    if steps == 0.0 {
        return;
    }
    ui.ctx()
        .input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
    apply(*target, steps);
}

/// chrono → jiff for the date picker (egui_extras 0.36's datepicker speaks
/// jiff civil dates; the rest of the app is chrono).
fn jiff_from_naive(d: chrono::NaiveDate) -> jiff::civil::Date {
    use chrono::Datelike;
    jiff::civil::Date::new(d.year() as i16, d.month() as i8, d.day() as i8)
        .expect("valid civil date")
}

/// jiff → chrono, `None` for out-of-range dates (the picker clamps anyway).
fn naive_from_jiff(d: jiff::civil::Date) -> Option<chrono::NaiveDate> {
    chrono::NaiveDate::from_ymd_opt(d.year() as i32, d.month() as u32, d.day() as u32)
}

/// What one product shows, and how to read it. Copy lives with the UI
/// because that is where it is read.
struct ProductDoc {
    name: &'static str,
    what: &'static str,
    how: &'static str,
}

fn product_doc(m: Moment) -> ProductDoc {
    match m {
        Moment::Reflectivity => ProductDoc {
            name: "Base Reflectivity",
            what: "Returned power from precipitation, in dBZ — rain, hail, snow, and anything else \
                   that reflects. The core product: where the storm is, how it is shaped, how \
                   strong it is.",
            how: "40 dBZ is moderate rain, 50+ heavy, 60+ likely hail. Look for hook echoes, \
                  bowing lines and hail cores. Raise Min dBZ (map Controls) to thin light \
                  returns and see the structure.",
        },
        Moment::CompositeReflectivity => ProductDoc {
            name: "Composite Reflectivity",
            what: "The strongest return anywhere in each column, in dBZ — a storm's peak \
                   intensity rather than one tilt's slice.",
            how: "Use it like reflectivity when you care about the worst of a column: \
                  intense cores show even when the current tilt is above or below them.",
        },
        Moment::Velocity => ProductDoc {
            name: "Base Velocity",
            what: "How fast targets move toward or away from the radar, in m/s — only the \
                   component along the beam, so motion across the beam is invisible.",
            how: "Rotation reads as a tight inbound/outbound couplet; divergence as opposite \
                  colors spreading apart. Use the lowest tilts near the site: higher up, the \
                  beam is far from the storm's base.",
        },
        Moment::DealiasedVelocity => ProductDoc {
            name: "Dealiased Velocity",
            what: "Base velocity with whole-range-fold offsets removed by a simple \
                   range/azimuth continuity pass. Experimental.",
            how: "Use it when a velocity couplet is split by folded gates. It is still \
                  radial velocity, so cross-beam motion is invisible; check the base VEL \
                  product if a signature looks suspicious.",
        },
        Moment::SpectrumWidth => ProductDoc {
            name: "Spectrum Width",
            what: "The spread of velocities inside one gate, in m/s — turbulence, shear, and \
                   mixed targets (rain plus hail, debris, ground clutter).",
            how: "High width along a gust front or inside a turbulent core backs up a velocity \
                  signature, and it lights up debris.",
        },
        Moment::DifferentialReflectivity => ProductDoc {
            name: "Differential Reflectivity",
            what: "How different the target looks horizontally vs vertically, in dB — a shape \
                   clue about the hydrometeors.",
            how: "Big raindrops read 2–5 dB, hail and tumbling or round drops near 0. A \
                  low-ZDR column above a storm's inflow can mark hail.",
        },
        Moment::DifferentialPhase => ProductDoc {
            name: "Differential Phase",
            what: "Accumulated phase shift along the beam, in degrees — the raw field behind \
                   KDP.",
            how: "Rarely read directly; use KDP, the range derivative computed from it.",
        },
        Moment::SpecificDifferentialPhase => ProductDoc {
            name: "Specific Differential Phase",
            what: "How fast phase accumulates with range, in deg/km. Less affected by hail \
                   contamination and attenuation than reflectivity.",
            how: "Heavy-rain cores read 1–3 deg/km. High KDP, often where reflectivity is \
                  modest, flags hail; use it where hail makes dBZ ambiguous.",
        },
        Moment::CorrelationCoefficient => ProductDoc {
            name: "Correlation Coefficient",
            what: "How consistent the returned pulse shapes are, 0–1.",
            how: "Near 1 is uniform precipitation. Values below ~0.8 mark hail, the melting \
                  layer, debris and clutter; a tornado debris signature is low CC inside a \
                  velocity couplet.",
        },
        Moment::Vil => ProductDoc {
            name: "Vertically Integrated Liquid",
            what: "The total water in the column, in kg/m², integrated from reflectivity over \
                   the beam heights.",
            how: "20–40 is ordinary convection, 50+ strong, 60–70+ hail potential — pair it \
                  with MEHS. Hail inflates VIL, so treat it as a severity hint, not a rain \
                  gauge.",
        },
        Moment::EchoTops => ProductDoc {
            name: "Echo Tops",
            what: "The height of the top of the 18.5 dBZ echo, in kft (thousands of feet) — \
                   how tall the storm is.",
            how: "Climbing tops mean an intensifying updraft; 50+ kft is strong. Within \
                  150–200 km tops are true heights; farther out the beams themselves are \
                  high, so read it over the storms.",
        },
        Moment::Mesh => ProductDoc {
            name: "Maximum Estimated Hail Size",
            what: "A hail-size estimate in inches, from the VIL column (0.1·sqrt(VIL), \
                   Witt et al.).",
            how: "A quick hint — 1 in+ is worth watching. It is an estimate, not a \
                  measurement, and only as good as the VIL beneath it.",
        },
        Moment::StormRelativeVelocity => ProductDoc {
            name: "Storm-Relative Velocity",
            what: "Radial velocity minus the storm's own motion, in m/s, so the storm's \
                   translation cancels out.",
            how: "Set the storm motion (toward + speed) in the 3D Controls window. Rotation \
                  then reads as a cleaner couplet; a wrong motion smears the signature.",
        },
        Moment::Hydrometeor => ProductDoc {
            name: "Hydrometeor Classification",
            what: "What the radar thinks the targets are, in eight classes: rain, heavy rain, \
                   dry snow, wet snow, mixed, ice crystals, graupel/hail, clutter/debris. \
                   Built from Z, ZDR, CC and KDP on the lowest cut.",
            how: "The winter workhorse: dry snow reads white, wet snow pale ice, the melting \
                  layer lavender, rain blue. Read it with the 0 °C level and the snow rate — \
                  the probe names the class under the cursor.",
        },
        Moment::SnowRate => ProductDoc {
            name: "Snowfall Rate",
            what: "Snowfall rate in inches per hour from reflectivity, via a winter Z-S \
                   relation (20 dBZ ≈ 0.5 in/h, 30 dBZ ≈ 1.5 in/h, about a 10:1 ratio).",
            how: "A hint, not a gauge: it is masked above 38 dBZ (rain or hail, not snow) \
                  and below 5 dBZ (noise), and wherever dual-pol classifies the targets as \
                  rain, hail or clutter. The hover probe shows both in/h and the underlying dBZ.",
        },
        Moment::MeltingLayer => ProductDoc {
            name: "0 °C Level",
            what: "The melting-layer height in kft, from the correlation-coefficient bright \
                   band — the radar's view of the 0 °C level (a few hundred feet below it).",
            how: "Rain below, snow above; the map's 0 °C level overlay contours it every \
                  2 kft. A falling level means the snow is reaching lower.",
        },
    }
}

/// Reading habits that apply across the products, shown at the bottom of the
/// explainer.
const READING_TIPS: [&str; 5] = [
    "Tilt matters: low cuts show the storm base, high cuts the mid and upper structure.",
    "Trends beat single frames — scrub the timeline or play the loop.",
    "Hail inflates reflectivity and VIL; KDP, CC and ZDR help tell hail from heavy rain.",
    "The 3D pane, the cross-section and the probe show vertical structure and values at a point.",
    "Storm-relative velocity needs a plausible storm motion; the 3D Controls window has it.",
];

/// The product explainer, opened from the (i) beside the Product selector.
fn product_help_window(ctx: &egui::Context, app: &mut StormApp) {
    if !app.state.product_help_open {
        return;
    }
    let scale = app.sidebar_scale.max(0.5);
    let size = popup_size(ctx, scale, 560.0, 660.0);
    let mut open = true;
    egui::Window::new("Products — what they show")
        .id(egui::Id::new("stormscope.product_help"))
        .open(&mut open)
        .default_size(size)
        .max_height(popup_max_height(ctx, scale))
        .min_size(egui::vec2(420.0 * scale, 260.0 * scale))
        .default_pos(centered_popup_pos(ctx, size))
        .resizable(true)
        .show(ctx, |ui| {
            apply_text_scale(ui, scale);
            ui.label(
                egui::RichText::new(
                    "The selector lists what the current volume carries. Units follow each \
                     product — dBZ, m/s, deg/km, kg/m², kft, inches.",
                )
                .weak()
                .small(),
            );
            ui.separator();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height((ui.available_height() - 6.0).max(160.0))
                .show(ui, |ui| {
                    for m in crate::state::available_moments(&app.state) {
                        let doc = product_doc(m);
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(m.label())
                                    .strong()
                                    .monospace()
                                    .color(egui::Color32::from_rgb(255, 214, 90)),
                            );
                            ui.label(egui::RichText::new(doc.name).strong());
                            if !m.unit().is_empty() {
                                ui.label(
                                    egui::RichText::new(format!("({})", m.unit()))
                                        .weak()
                                        .small(),
                                );
                            }
                        });
                        ui.label(egui::RichText::new(format!("What: {}", doc.what)));
                        ui.label(egui::RichText::new(format!("Use: {}", doc.how)));
                    }
                    ui.add_space(10.0);
                    ui.separator();
                    ui.label(egui::RichText::new("Reading tips").strong());
                    for tip in READING_TIPS {
                        ui.label(egui::RichText::new(format!("• {tip}")).weak());
                    }
                });
        });
    if !open {
        app.state.product_help_open = false;
    }
}

/// Phone-only page swipe across the whole Map controls window. A quick
/// horizontal flick anywhere switches Display ↔ SPC outlook. The elapsed-time
/// guard keeps slow horizontal slider edits from changing pages.
#[cfg(target_os = "android")]
fn swipe_map_controls_tabs(
    ctx: &egui::Context,
    window: egui::Rect,
    tab: &mut crate::state::MapControlsTab,
    scale: f32,
) {
    use crate::state::MapControlsTab;
    let id = egui::Id::new("stormscope.map_controls.page_swipe");
    let (pressed, down, pos, latest, now) = ctx.input(|i| {
        (
            i.pointer.any_pressed(),
            i.pointer.any_down(),
            i.pointer.interact_pos(),
            i.pointer.latest_pos(),
            i.time,
        )
    });
    if pressed && let Some(p) = pos {
        if window.contains(p) {
            let held = ctx
                .data(|data| data.get_temp::<(egui::Pos2, f64)>(id))
                .is_some();
            if !held {
                ctx.data_mut(|data| data.insert_temp(id, (p, now)));
            }
        }
    }
    if !down {
        let start = ctx.data_mut(|data| data.remove_temp::<(egui::Pos2, f64)>(id));
        if let Some((start, started)) = start {
            let end = latest.or(pos).unwrap_or(start);
            let dx = end.x - start.x;
            let dy = end.y - start.y;
            if now - started <= 0.9 && dy.abs() <= 90.0 * scale && dx.abs() >= 80.0 * scale {
                // Three pages now: Display, SPC outlook, WPC winter. A left
                // flick advances, a right flick goes back, wrapping around.
                *tab = match (dx < 0.0, *tab) {
                    (true, MapControlsTab::Display) => MapControlsTab::Outlook,
                    (true, MapControlsTab::Outlook) => MapControlsTab::Wpc,
                    (true, MapControlsTab::Wpc) => MapControlsTab::Display,
                    (false, MapControlsTab::Display) => MapControlsTab::Wpc,
                    (false, MapControlsTab::Outlook) => MapControlsTab::Display,
                    (false, MapControlsTab::Wpc) => MapControlsTab::Outlook,
                };
            }
        }
    }
}

/// The 2D map's display controls (its bottom-right "Controls" chip).
///
/// Desktop uses two columns so every option stays visible in one window; the
/// phone keeps a single scrollable column because its width cannot carry two
/// readable controls side by side.
fn map_controls_window(
    ctx: &egui::Context,
    app: &mut StormApp,
    area: egui::Rect,
    key: usize,
    compact: bool,
) {
    if !app.state.map_controls_open {
        return;
    }
    let product_before = app.state.moment;
    let scale = app.sidebar_scale.max(0.5);
    let desktop = !cfg!(target_os = "android");
    // The controls window is a vertical stack. Keep text/UI the same scale as
    // pane 1 across all panes.
    let ui_scale = if desktop {
        (scale * 0.82).max(0.5)
    } else {
        popup_content_scale(ctx, scale * 1.3)
    };
    // Phone: use almost the whole map pane, leaving the status/timeline bars
    // visible. This is intentionally not an immersive fullscreen window.
    let phone_fill = area.shrink2(egui::vec2(8.0, 8.0));
    #[cfg(target_os = "android")]
    swipe_map_controls_tabs(ctx, phone_fill, &mut app.state.map_controls_tab, scale);
    let size = if desktop {
        let pane_h = app
            .map_rect_at
            .map(|rect| rect.height())
            .unwrap_or_else(|| ctx.content_rect().height());
        let max_h = if compact {
            (520.0 * scale).max(240.0)
        } else {
            (pane_h - 24.0).max(420.0)
        };
        egui::vec2(280.0 * scale, (pane_h - 24.0).min(max_h).max(220.0))
    } else {
        phone_fill.size()
    };
    let mut open = true;
    let title = if key == 0 {
        format!("Map controls · {}", app.state.site_id)
    } else {
        format!("Pane {} map controls · {}", key + 1, app.state.site_id)
    };
    // Always open centered. `default_pos` is only consulted the first time
    // egui sees a window (it remembers the user's last drag/size afterwards),
    // so anchor every frame instead; that keeps pane cards centered even on
    // reopen and after a rotate.
    let mut window = egui::Window::new(title.clone())
        .id(egui::Id::new(("stormscope.map_controls", key)))
        .open(&mut open)
        .resizable(false)
        .default_size(size);
    if cfg!(target_os = "android") {
        // Tablet/phone: pinned dead centre and not draggable, above the map.
        // Sizing follows the content so a short card doesn't cover the map.
        window = window
            .title_bar(false)
            .resizable(false)
            .movable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .constrain_to(phone_fill)
            .max_size(phone_fill.size());
    } else {
        // Desktop: a normal floating tool window — starts centred, then the
        // user can drag it wherever they like and it reopens where they left
        // it, exactly like the other desktop panels.
        window = window
            .default_pos(centered_popup_pos(ctx, size))
            .fixed_size(size);
    }
    #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
    let mut close_requested = false;
    window.show(ctx, |ui| {
        #[cfg(target_os = "android")]
        {
            close_requested |= phone_header(ui, &title);
        }
        apply_text_scale(ui, ui_scale);
        ui.spacing_mut().item_spacing.y = 3.0 * ui_scale;
        // Size to content on Android; don't force full height.
        // Product and tilt belong to this map (and therefore to this pane),
        // not to the app-wide Settings drawer.
        let moments = crate::state::available_moments(&app.state);
        let tilts = app.data.lock().unwrap().tilts.clone();
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("map-controls-product")
                .width(92.0 * ui_scale)
                .selected_text(app.state.moment.label())
                .show_ui(ui, |ui| {
                    for moment in &moments {
                        ui.selectable_value(&mut app.state.moment, *moment, moment.label());
                    }
                });
            egui::ComboBox::from_id_salt("map-controls-tilt")
                .width(70.0 * ui_scale)
                .selected_text(format!("{:.1}°", app.state.tilt_deg))
                .show_ui(ui, |ui| {
                    for tilt in &tilts {
                        ui.selectable_value(&mut app.state.tilt_deg, *tilt, format!("{tilt:.1}°"));
                    }
                });
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut app.state.map_controls_tab,
                crate::state::MapControlsTab::Display,
                "Display",
            );
            ui.selectable_value(
                &mut app.state.map_controls_tab,
                crate::state::MapControlsTab::Outlook,
                "SPC outlook",
            );
            ui.selectable_value(
                &mut app.state.map_controls_tab,
                crate::state::MapControlsTab::Wpc,
                "WPC winter",
            );
        });
        ui.separator();
        let scroll = egui::ScrollArea::vertical()
            .id_salt("stormscope.map_controls.scroll")
            .max_height((size.y - 44.0 * scale).max(120.0))
            .auto_shrink([false, true]);
        scroll.show(ui, |ui| {
            let mut sliders: Vec<(u8, egui::Rect)> = Vec::new();
            match app.state.map_controls_tab {
                crate::state::MapControlsTab::Display => {
                    map_controls_display(ui, app, &mut sliders);
                    map_controls_analysis(ui, app);
                    map_controls_alerts(ui, app, &mut sliders);
                }
                crate::state::MapControlsTab::Outlook => {
                    map_controls_outlook(ui, app);
                }
                crate::state::MapControlsTab::Wpc => {
                    map_controls_wpc(ui, app, &mut sliders);
                }
            }
            control_window_wheel(ui, &sliders, |target, steps| match target {
                0 => {
                    app.state.min_dbz = (app.state.min_dbz + 5.0 * steps).clamp(0.0, 75.0);
                }
                1 => {
                    app.state.opacity = (app.state.opacity + 0.05 * steps).clamp(0.0, 1.0);
                }
                10 => {
                    app.state.mrms_opacity =
                        (app.state.mrms_opacity + 0.05 * steps).clamp(0.05, 1.0);
                }
                11 => {
                    app.state.goes_opacity =
                        (app.state.goes_opacity + 0.05 * steps).clamp(0.05, 1.0);
                }
                12 => {
                    app.state.alerts_fill = (app.state.alerts_fill + 0.05 * steps).clamp(0.0, 1.0);
                }
                13 => {
                    app.state.futurecast_opacity =
                        (app.state.futurecast_opacity + 0.05 * steps).clamp(0.05, 1.0);
                }
                14 => {
                    app.state.qpe_opacity = (app.state.qpe_opacity + 0.05 * steps).clamp(0.05, 1.0);
                }
                15 => {
                    app.state.model_field_opacity =
                        (app.state.model_field_opacity + 0.05 * steps).clamp(0.05, 1.0);
                }
                16 => {
                    app.state.level3_opacity =
                        (app.state.level3_opacity + 0.05 * steps).clamp(0.05, 1.0);
                }
                17 => {
                    app.state.midlevel_opacity =
                        (app.state.midlevel_opacity + 0.05 * steps).clamp(0.05, 1.0);
                }
                18 => {
                    app.state.mcd_fill = (app.state.mcd_fill + 0.05 * steps).clamp(0.0, 1.0);
                }
                19 => {
                    app.state.qc_bias_db = (app.state.qc_bias_db + 0.5 * steps).clamp(-5.0, 5.0);
                }
                20 => {
                    app.state.watch_fill = (app.state.watch_fill + 0.05 * steps).clamp(0.0, 1.0);
                }
                21 => {
                    app.state.wpc_opacity = (app.state.wpc_opacity + 0.05 * steps).clamp(0.0, 1.0);
                }
                22 => {
                    app.state.pwpf_opacity =
                        (app.state.pwpf_opacity + 0.05 * steps).clamp(0.0, 1.0);
                }
                _ => {}
            });
        });
    });
    if close_requested {
        open = false;
    }
    if !open {
        app.state.map_controls_open = false;
    }
    if key == 0 && app.state.moment != product_before {
        app.state.persist_pane_defaults();
    }
}

/// Radar layer sliders and the small overlay toggles.
fn map_controls_display(
    ui: &mut egui::Ui,
    app: &mut StormApp,
    sliders: &mut Vec<(u8, egui::Rect)>,
) {
    let ref_moment = matches!(
        app.state.moment,
        Moment::Reflectivity | Moment::CompositeReflectivity
    );
    if ref_moment {
        let r = ui
            .add(
                egui::Slider::new(&mut app.state.min_dbz, 0.0..=75.0)
                    .step_by(5.0)
                    .text("Min dBZ"),
            )
            .on_hover_text("Filters weak returns on REF products.");
        sliders.push((0, r.rect));
    } else {
        ui.label(
            egui::RichText::new("Min dBZ applies to REF products only")
                .weak()
                .small(),
        );
    }
    let r = ui.add(egui::Slider::new(&mut app.state.opacity, 0.0..=1.0).text("Opacity"));
    sliders.push((1, r.rect));
    if app.state.show_mrms {
        let r = ui.add(egui::Slider::new(&mut app.state.mrms_opacity, 0.05..=1.0).text("MRMS"));
        sliders.push((10, r.rect));
    }
    if app.state.show_level3 {
        let r = ui.add(
            egui::Slider::new(&mut app.state.level3_opacity, 0.05..=1.0).text("N0Q Level III"),
        );
        sliders.push((16, r.rect));
    }
    if app.state.show_midlevel {
        let r = ui.add(
            egui::Slider::new(&mut app.state.midlevel_opacity, 0.05..=1.0).text("500 mb wind"),
        );
        sliders.push((17, r.rect));
    }
    if app.state.show_qpe {
        let r = ui.add(egui::Slider::new(&mut app.state.qpe_opacity, 0.05..=1.0).text("QPE"));
        sliders.push((14, r.rect));
        qpe_legend(ui, app.state.qpe_product);
    }
    if app.state.show_model_field {
        let r = ui.add(
            egui::Slider::new(&mut app.state.model_field_opacity, 0.05..=1.0).text("Model field"),
        );
        sliders.push((15, r.rect));
        model_field_legend(ui, app.state.model_field_kind);
    }
    if app.state.show_goes {
        let r = ui.add(egui::Slider::new(&mut app.state.goes_opacity, 0.05..=1.0).text("GOES"));
        sliders.push((11, r.rect));
        ui.horizontal(|ui| {
            ui.label("Satellite");
            egui::ComboBox::from_id_salt("goes-layer")
                .selected_text(app.state.goes_layer.label())
                .show_ui(ui, |ui| {
                    for layer in [
                        radar_data::goes::GoesLayer::Infrared,
                        radar_data::goes::GoesLayer::GeoColor,
                        radar_data::goes::GoesLayer::AirMass,
                        radar_data::goes::GoesLayer::WaterVapor,
                    ] {
                        ui.selectable_value(&mut app.state.goes_layer, layer, layer.label());
                    }
                });
        });
    }
    if app.state.show_futurecast {
        let r = ui.add(
            egui::Slider::new(&mut app.state.futurecast_opacity, 0.05..=1.0).text("FutureCast"),
        );
        sliders.push((13, r.rect));
        ui.checkbox(
            &mut app.state.futurecast_precip_type,
            "Color by precip type",
        )
        .on_hover_text(
            "Use HRRR's categorical type field: snow blue, ice pellets purple, \
             freezing rain pink; rain keeps the reflectivity ramp.",
        );
        if app.state.futurecast_precip_type {
            futurecast_type_legend(ui);
        }
    }
    ui.horizontal_wrapped(|ui| {
        #[cfg(not(target_os = "android"))]
        ui.checkbox(&mut app.state.map_probe, "Data probe")
            .on_hover_text(
                "Hover the map for the value under the cursor: product value, \
                 beam height, distance and bearing from the radar",
            );
        ui.checkbox(&mut app.state.show_melting_layer, "0 °C level")
            .on_hover_text(
                "Isohypses of the melting-layer product (the radar's 0 °C level, \
                 from the CC bright band) every 2 kft — rain below, snow above",
            );
    });
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut app.state.show_lightning, "Lightning (GLM)")
            .on_hover_text(
                match (&app.state.lightning_satellite, app.state.lightning.len()) {
                    (Some(satellite), flashes) if flashes > 0 => format!(
                        "{satellite} · {flashes} flashes in the last 20 minutes. NOAA GOES GLM, \
                         one 20-second file per minute (~0.4 GB/day while on)."
                    ),
                    _ => "NOAA GOES-East/West GLM flashes, last 20 minutes. One 20-second \
                          file per minute (~0.4 GB/day). Official public-domain data; off by default."
                        .to_string(),
                },
            );
        if app.state.show_lightning {
            ui.checkbox(&mut app.state.lightning_density, "Flash density")
                .on_hover_text(
                    "Aggregate the last 20 minutes of GLM flashes into a density field \
                     instead of drawing every individual strike.",
                );
        }
    });
    if app.state.show_lightning {
        let near = radar_core::sites::site(&app.state.site_id).map_or(0, |site| {
            app.state
                .lightning
                .iter()
                .filter(|strike| {
                    radar_render::surface_distance_m(
                        site.longitude,
                        site.latitude,
                        strike.lon,
                        strike.lat,
                    ) < 300_000.0
                })
                .count()
        });
        let status = if app.state.lightning_pending {
            "fetching the next GLM file…".to_string()
        } else {
            format!(
                "{} · {} total · {} within 186 mi",
                app.state.lightning_satellite.as_deref().unwrap_or("GOES"),
                app.state.lightning.len(),
                near
            )
        };
        ui.label(egui::RichText::new(status).small().weak());
    }
}

/// Station-layer switches.
fn map_controls_stations(_ui: &mut egui::Ui, _app: &mut StormApp) {
    // Moved to Settings.
}

/// Analysis windows and the two storm-feature switches.
fn map_controls_analysis(ui: &mut egui::Ui, app: &mut StormApp) {
    ui.add_space(4.0);
    ui.separator();
    ui.label(egui::RichText::new("Analysis").strong());
    // Pack the analysis buttons: tighter gaps and padding let the whole
    // controls window stay narrow without adding another button row.
    let tight_gap = ui.spacing().item_spacing.x * 0.35;
    let tight_pad_x = ui.spacing().button_padding.x * 0.55;
    let tight_pad_y = ui.spacing().button_padding.y * 0.7;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = tight_gap;
        ui.spacing_mut().button_padding.x = tight_pad_x;
        ui.spacing_mut().button_padding.y = tight_pad_y;
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Sounding")
                .on_hover_text(
                    "Model, RAP or observed RAOB sounding for the selected radar site; \
                     pick a map point inside the window",
                )
                .clicked()
            {
                app.state.sounding_open = !app.state.sounding_open;
            }
            if ui
                .button("Storm trends")
                .on_hover_text(
                    "Multi-scan peak-reflectivity and core-area history for tracked cells",
                )
                .clicked()
            {
                app.state.storm_trends_open = !app.state.storm_trends_open;
            }
            if ui
                .button("VAD wind profile")
                .on_hover_text("Radar-derived vertical wind profile for the current volume")
                .clicked()
            {
                app.state.vad_open = !app.state.vad_open;
            }
            if ui
                .button("HRRR forecast")
                .on_hover_text("Hourly HRRR point forecast profiles and time-height")
                .clicked()
            {
                app.state.hrrr_open = !app.state.hrrr_open;
            }
            if ui
                .button("Ensemble plume")
                .on_hover_text(
                    "GEFS member plumes with mean and 10–90% range for the selected site",
                )
                .clicked()
            {
                app.state.ensemble_open = !app.state.ensemble_open;
            }
            if ui
                .button("Mid-level wind")
                .on_hover_text("Animated HRRR 500 mb wind speed, height contours and wind barbs")
                .clicked()
            {
                app.state.midlevel_open = !app.state.midlevel_open;
            }
            if ui
                .button("Model comparison")
                .on_hover_text(
                    "Side-by-side Open-Meteo model, RAP analysis, HRRR forecast and \
                     optional observed RAOB",
                )
                .clicked()
            {
                app.state.model_compare_open = !app.state.model_compare_open;
            }
            if ui
                .button("💧 Rain & snow totals")
                .on_hover_text(
                    "What nearby NWS stations measured: rolling rain/snow buckets \
                     and an event total summed from their hourly observations",
                )
                .clicked()
            {
                app.state.totals_open = !app.state.totals_open;
            }
            if ui
                .button("QPE vs gauges")
                .on_hover_text(
                    "Compare MRMS QPE with nearby NWS rain gauges for 1, 3, 6 or 24 hours",
                )
                .clicked()
            {
                app.state.verification_open = !app.state.verification_open;
            }
        });
    });
    // Moved to Settings.
}

/// WPC Winter Storm Severity Index: impact-based snow/ice guidance from the
/// Weather Prediction Center, next to the convective outlooks.
fn map_controls_wpc(ui: &mut egui::Ui, app: &mut StormApp, sliders: &mut Vec<(u8, egui::Rect)>) {
    use radar_core::wssi::{WssiComponent as C, WssiImpact, WssiPeriod as P};

    let winter_active = app.winter_mode_active();
    let auto_on = app.auto_winter_mode;
    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(winter_active, "Winter mode")
            .on_hover_text(
                "Toggle the winter preset manually. Pressing this turns automatic \
                 mode off, so it also works as an override when you want normal \
                 mode in winter (or winter mode on a warm day).",
            )
            .clicked()
        {
            app.toggle_winter_mode();
        }
        let auto_label = if auto_on {
            "Disable automatic snow mode"
        } else {
            "Enable automatic snow mode"
        };
        if ui
            .button(auto_label)
            .on_hover_text(
                "Automatic switching uses the selected radar, GPS fix, forecast \
                 pin and map markers: 35 °F or wintry weather enters winter mode; \
                 45 °F everywhere for 45 minutes leaves it. The Winter mode button \
                 is a manual override.",
            )
            .clicked()
        {
            app.set_auto_winter_mode(!auto_on);
        }
        let (dot, text, color) = if auto_on {
            ("●", "AUTO ON", egui::Color32::from_rgb(90, 210, 120))
        } else {
            ("○", "AUTO OFF", egui::Color32::from_gray(145))
        };
        ui.colored_label(color, egui::RichText::new(format!("{dot} {text}")).strong());
    });
    if auto_on {
        if let Some(check) = app
            .auto_winter_check
            .as_ref()
            .filter(|check| !check.is_empty())
        {
            let coldest = check
                .iter()
                .filter_map(|point| point.temperature_c)
                .fold(f64::INFINITY, f64::min);
            if coldest.is_finite() {
                ui.label(
                    egui::RichText::new(format!(
                        "Auto winter: coldest watched point {:.0}°F · {} point(s) · \
                         35°F in / 45°F out",
                        coldest * 9.0 / 5.0 + 32.0,
                        check.len()
                    ))
                    .weak()
                    .small(),
                );
            }
            if app.winter_mode_active()
                && let Some((elapsed, total)) = app.auto_winter_warm_hold()
            {
                ui.label(
                    egui::RichText::new(format!(
                        "Winter mode is on; warm hold {elapsed}/{total} min"
                    ))
                    .weak()
                    .small(),
                );
            }
        } else if let Some(error) = &app.auto_winter_error {
            ui.label(
                egui::RichText::new(format!("Auto winter: conditions unavailable ({error})"))
                    .weak()
                    .small(),
            );
        } else {
            ui.label(
                egui::RichText::new("Auto winter: checking current conditions…")
                    .weak()
                    .small(),
            );
        }
    } else {
        ui.label(
            egui::RichText::new(
                "Automatic switching is off — Winter mode is manual until you enable it.",
            )
            .weak()
            .small(),
        );
    }
    ui.label(
        egui::RichText::new(
            "Snowfall-rate radar · low dBZ floor · 0 °C level · WPC snow amounts (WSSI off by default).",
        )
        .weak()
        .small(),
    );
    ui.add_space(4.0);
    ui.separator();

    ui.label(egui::RichText::new("WPC winter storm severity (WSSI)").strong());
    let toggled = ui
        .checkbox(&mut app.state.show_wpc, "Show WPC winter outlook")
        .on_hover_text(
            "WPC's impact-based winter outlook: snow amount, snow load, ice \
             accumulation, blowing snow, and the combined overall impact. \
             Guidance only — not an official watch or warning.",
        )
        .changed();
    if toggled {
        app.state.wpc_layers.clear();
        app.state.wpc_hover = None;
        if !app.state.show_wpc {
            app.state.wpc_detail = None;
        }
        if app.state.show_wpc && !app.is_secondary {
            app.load_wpc();
        }
    }
    if !app.state.show_wpc {
        ui.label(
            egui::RichText::new("Turn this on to draw WPC winter impacts over the radar.")
                .weak()
                .small(),
        );
    }
    if app.state.show_wpc {
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(app.state.wpc_all_components, "ALL")
                .on_hover_text("Show every WSSI component for the selected period")
                .clicked()
                && !app.state.wpc_all_components
            {
                app.state.wpc_all_components = true;
                app.state.wpc_layers.clear();
                if !app.is_secondary {
                    app.load_wpc();
                }
            }
            for component in C::ALL {
                let selected =
                    !app.state.wpc_all_components && app.state.wpc_component == component;
                if ui.selectable_label(selected, component.label()).clicked()
                    && (app.state.wpc_all_components || app.state.wpc_component != component)
                {
                    app.state.wpc_all_components = false;
                    app.state.wpc_component = component;
                    app.state.wpc_layers.clear();
                    if !app.is_secondary {
                        app.load_wpc();
                    }
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            for period in P::ALL {
                if ui
                    .selectable_label(app.state.wpc_period == period, period.label())
                    .clicked()
                    && app.state.wpc_period != period
                {
                    app.state.wpc_period = period;
                    app.state.wpc_layers.clear();
                    if !app.is_secondary {
                        app.load_wpc();
                    }
                }
            }
        });
        let r = ui.add(
            egui::Slider::new(&mut app.state.wpc_opacity, 0.0..=1.0)
                .text("WSSI fill")
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
        );
        sliders.push((21, r.rect));
        r.on_hover_text("WPC impact-area fill opacity; 0% keeps just the impact outlines.");

        ui.add_space(4.0);
        ui.label(egui::RichText::new("Impact scale").strong());
        for impact in [
            WssiImpact::WinterWeatherArea,
            WssiImpact::Minor,
            WssiImpact::Moderate,
            WssiImpact::Major,
            WssiImpact::Extreme,
        ] {
            let [red, green, blue] = impact.color();
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 2.0, egui::Color32::from_rgb(red, green, blue));
                ui.label(egui::RichText::new(impact.label()).small())
                    .on_hover_text(impact.description());
            });
        }
        ui.label(
            egui::RichText::new(
                "WSSI is impact-based, not inches: it combines forecast snow and ice \
             with wind, climatology, population, roads and tree cover. Click an \
             impact outline for the full WPC description.",
            )
            .weak()
            .small(),
        );
        if app.state.wpc_pending {
            ui.label(
                egui::RichText::new("Loading WPC winter outlook…")
                    .weak()
                    .small(),
            );
        } else if let Some(layer) = app.state.wpc_layers.first() {
            if !layer.issue.is_empty() || !layer.valid.is_empty() {
                ui.label(
                    egui::RichText::new(format!("Issued {} · valid {}", layer.issue, layer.valid))
                        .weak()
                        .small(),
                );
            }
        } else {
            ui.label(
                egui::RichText::new("No WPC winter impacts for this period.")
                    .weak()
                    .small(),
            );
        }
    } // show_wpc

    ui.add_space(6.0);
    ui.separator();
    ui.label(egui::RichText::new("Winter amounts (WPC PWPF)").strong());
    let pwpf_toggled = ui
        .checkbox(&mut app.state.show_pwpf, "Show snow/ice amounts")
        .on_hover_text(
            "WPC Probabilistic Winter Precipitation Forecasts: 50th-percentile \
             accumulation in inches, or the probability of exceeding a threshold.",
        )
        .changed();
    if pwpf_toggled {
        app.state.pwpf_layer = None;
        app.state.pwpf_image = None;
        app.state.pwpf_tex = None;
        app.state.pwpf_hover = None;
        app.state.pwpf_detail = None;
        if app.state.show_pwpf && !app.is_secondary {
            app.load_pwpf();
        }
    }
    if !app.state.show_pwpf {
        ui.label(
            egui::RichText::new("Turn this on to draw WPC snow/ice amounts over the radar.")
                .weak()
                .small(),
        );
    } else {
        ui.horizontal_wrapped(|ui| {
            for product in radar_core::pwpf::PwpfProduct::ALL {
                let selected = app.state.pwpf_product == product;
                if ui
                    .selectable_label(selected, product.label())
                    .on_hover_text(if product.is_probability() {
                        "Probability of exceeding this snow/ice threshold."
                    } else {
                        "50th-percentile accumulation in inches."
                    })
                    .clicked()
                    && !selected
                {
                    app.state.pwpf_product = product;
                    app.state.pwpf_layer = None;
                    app.state.pwpf_image = None;
                    app.state.pwpf_tex = None;
                    app.state.pwpf_hover = None;
                    app.state.pwpf_detail = None;
                    if !app.is_secondary {
                        app.load_pwpf();
                    }
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            for day in radar_core::pwpf::PwpfDay::ALL {
                let selected = app.state.pwpf_day == day;
                if ui.selectable_label(selected, day.label()).clicked() && !selected {
                    app.state.pwpf_day = day;
                    app.state.pwpf_layer = None;
                    app.state.pwpf_image = None;
                    app.state.pwpf_tex = None;
                    app.state.pwpf_hover = None;
                    app.state.pwpf_detail = None;
                    if !app.is_secondary {
                        app.load_pwpf();
                    }
                }
            }
        });
        let r = ui.add(
            egui::Slider::new(&mut app.state.pwpf_opacity, 0.0..=1.0)
                .text("PWPF fill")
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
        );
        sliders.push((22, r.rect));
        r.on_hover_text("Fill opacity for the WPC amount/probability bands.");

        let mut legend_pick: Option<PwpfHit> = None;
        if app.state.pwpf_pending {
            ui.label(
                egui::RichText::new("Loading WPC snow/ice amounts…")
                    .weak()
                    .small(),
            );
        } else if let Some(layer) = app.state.pwpf_layer.as_ref() {
            let site = radar_core::sites::site(&app.state.site_id);
            if !layer.issue.is_empty() || !layer.valid.is_empty() {
                ui.label(
                    egui::RichText::new(format!("Issued {} · valid {}", layer.issue, layer.valid))
                        .weak()
                        .small(),
                );
            }
            match &layer.geometry {
                radar_core::pwpf::PwpfGeometry::Vector(features) => {
                    let mut seen = std::collections::HashSet::new();
                    let mut shown = 0usize;
                    for (index, feature) in features.iter().enumerate() {
                        if let Some(site) = site
                            && !map::pwpf_feature_near_site(
                                feature,
                                site.latitude,
                                site.longitude,
                                crate::state::STATION_ALERT_RADIUS_KM,
                            )
                        {
                            continue;
                        }
                        if !seen.insert((feature.label.clone(), feature.color)) {
                            continue;
                        }
                        if shown >= 12 {
                            break;
                        }
                        shown += 1;
                        let [red, green, blue] = feature.color;
                        let detail = if layer.product.is_probability() {
                            format!(
                                "{} — chance ≥{}",
                                feature.label,
                                pwpf_threshold_short(layer.product)
                            )
                        } else {
                            format!("{} — median {}", feature.label, pwpf_kind(layer.product))
                        };
                        ui.horizontal(|ui| {
                            let (rect, swatch) = ui.allocate_exact_size(
                                egui::vec2(10.0, 10.0),
                                egui::Sense::click(),
                            );
                            ui.painter().rect_filled(
                                rect,
                                2.0,
                                egui::Color32::from_rgb(red, green, blue),
                            );
                            let row = ui
                                .selectable_label(
                                    false,
                                    egui::RichText::new(detail).small(),
                                )
                                .on_hover_text(
                                    "Click to center the map on this band and open its WPC explanation",
                                );
                            if swatch.clicked() || row.clicked() {
                                legend_pick = Some(PwpfHit::Feature(index));
                            }
                        });
                    }
                    if shown == 0 {
                        let message = if let Some(site) = site {
                            format!(
                                "No WPC bands within {} mi of {}.",
                                (crate::state::STATION_ALERT_RADIUS_KM * 0.621_371).round() as u32,
                                site.id
                            )
                        } else {
                            "No WPC bands for this product/day.".to_string()
                        };
                        ui.label(egui::RichText::new(message).weak().small());
                    } else {
                        let message = if let Some(site) = site {
                            format!(
                                "Nearby bands only (within {} mi of {}). Click one to center the map.",
                                (crate::state::STATION_ALERT_RADIUS_KM * 0.621_371).round() as u32,
                                site.id
                            )
                        } else {
                            "Click a band to center the map and open its explanation.".to_string()
                        };
                        ui.label(egui::RichText::new(message).weak().small());
                    }
                }
                radar_core::pwpf::PwpfGeometry::Raster(_) => {
                    let detail = if layer.product.is_probability() {
                        "≥0.25\" ice — probability"
                    } else {
                        "0.01–10 in — median ice"
                    };
                    let row = ui
                        .selectable_label(false, egui::RichText::new(detail).small())
                        .on_hover_text(
                            "Click to center the map on this ice area and open its WPC explanation",
                        );
                    if row.clicked() {
                        legend_pick = Some(PwpfHit::Raster);
                    }
                    ui.label(
                        egui::RichText::new(
                            "WPC ice is a color raster; colors follow WPC's 0.01–10 inch scale.",
                        )
                        .weak()
                        .small(),
                    );
                }
            }
        } else {
            ui.label(
                egui::RichText::new("No WPC amounts for this product/day.")
                    .weak()
                    .small(),
            );
        }
        if let Some(hit) = legend_pick {
            match hit {
                PwpfHit::Feature(index) => map::focus_pwpf_feature(app, index),
                PwpfHit::Raster => map::focus_pwpf_raster(app),
            }
            app.state.pwpf_detail = Some(hit);
            app.state.wpc_detail = None;
            // Close Controls so the centered map and the detail card are
            // visible; the user can reopen it for another band.
            app.state.map_controls_open = false;
        }
        ui.label(
            egui::RichText::new(
                "50th-percentile values are 24-hour accumulation in inches; probability \
                 layers are the chance of reaching or exceeding the threshold. Click a band \
                 for the WPC explanation. Source: WPC PWPF.",
            )
            .weak()
            .small(),
        );
    }
}

/// Display-level QC and calibration.
fn map_controls_qc(_ui: &mut egui::Ui, _app: &mut StormApp, _sliders: &mut Vec<(u8, egui::Rect)>) {}

/// Watch, MCD and warning-polygon display.
fn map_controls_alerts(ui: &mut egui::Ui, app: &mut StormApp, sliders: &mut Vec<(u8, egui::Rect)>) {
    ui.add_space(4.0);
    ui.separator();
    ui.label(egui::RichText::new("Alerts").strong());
    ui.checkbox(&mut app.state.show_watches, "Show watches & advisories")
        .on_hover_text(
            "NWS watch and advisory boxes (tornado, severe thunderstorm, \
             flood, winter storm, winter weather, wind, heat…). Both are \
             zone-based, broad-area boxes on this shared layer. The fill \
             slider below sets how strongly they are shaded; the default is \
             5% so the radar and basemap stay readable.",
        );
    let watch = ui.add(
        egui::Slider::new(&mut app.state.watch_fill, 0.0..=1.0)
            .text("Watch/advisory fill")
            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
    );
    sliders.push((20, watch.rect));
    watch.on_hover_text(
        "Watch and advisory box fill opacity, including Winter Weather \
         Advisories. The default is 5% (95% transparent); 0% leaves only \
         the outline. The pointer still clears the fill locally so the radar \
         is readable there.",
    );
    let mcd = ui.add(
        egui::Slider::new(&mut app.state.mcd_fill, 0.0..=1.0)
            .text("MCD fill")
            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
    );
    sliders.push((18, mcd.rect));
    mcd.on_hover_text(
        "Mesoscale discussion area fill opacity. The default is 5% \
         (95% transparent); 0% leaves only the outline. The pointer still \
         clears the fill locally so the radar is readable there.",
    );
    let fill = warning_fill_slider(ui, app);
    sliders.push((12, fill));
}

/// SPC convective outlook controls and legend.
///
/// Lives on its own page of the map Controls window: the outlook has four
/// product types and a long legend, and keeping it out of the main display
/// stack is what lets the display controls fit without scrolling.
fn map_controls_outlook(ui: &mut egui::Ui, app: &mut StormApp) {
    use radar_core::outlooks::OutlookType as T;

    ui.label(egui::RichText::new("SPC convective outlook").strong());
    let toggled = ui
        .checkbox(&mut app.state.show_outlook, "Show SPC outlook")
        .changed();
    if toggled && app.state.show_outlook {
        // The coordinator fetches every available product for the day; the
        // selected type only controls which legend is in front.
        let _ = app.tx.send(crate::app::DataCmd::LoadOutlook(
            app.state.outlook_day,
            app.state.outlook_type,
        ));
    }
    if !app.state.show_outlook {
        ui.label(
            egui::RichText::new("Turn this on to draw SPC risk areas over the radar.")
                .weak()
                .small(),
        );
        return;
    }

    ui.horizontal_wrapped(|ui| {
        for d in 1u8..=3 {
            if ui
                .selectable_label(app.state.outlook_day == d, format!("Day {d}"))
                .clicked()
                && app.state.outlook_day != d
            {
                app.state.outlook_day = d;
                app.state.outlooks.clear();
                app.state.outlook = None;
                if d == 3 && app.state.outlook_type.is_probability() {
                    app.state.outlook_type = T::Categorical;
                }
                let _ = app
                    .tx
                    .send(crate::app::DataCmd::LoadOutlook(d, app.state.outlook_type));
            }
        }
    });

    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(app.state.outlook_all_types, "ALL")
            .on_hover_text("Show every available outlook product and its legend")
            .clicked()
        {
            app.state.outlook_all_types = true;
            app.state.outlook_type = T::Categorical;
            let _ = app.tx.send(crate::app::DataCmd::LoadOutlook(
                app.state.outlook_day,
                T::Categorical,
            ));
        }
        for t in [T::Categorical, T::Tornado, T::Wind, T::Hail] {
            let enabled = t == T::Categorical || app.state.outlook_day < 3;
            let selected = !app.state.outlook_all_types && app.state.outlook_type == t;
            let resp = ui.selectable_label(selected, t.label());
            let resp = if enabled {
                resp
            } else {
                resp.on_hover_text("SPC publishes no probability outlooks for day 3")
            };
            if enabled && resp.clicked() {
                app.state.outlook_all_types = false;
                app.state.outlook_type = t;
                let _ = app
                    .tx
                    .send(crate::app::DataCmd::LoadOutlook(app.state.outlook_day, t));
            }
        }
    });

    ui.label(
        egui::RichText::new(if app.state.outlook_all_types {
            "ALL: every available product is listed and drawn together."
        } else {
            "Only the selected product is listed and drawn."
        })
        .weak()
        .small(),
    );

    let day = app.state.outlook_day;
    let primary = app
        .state
        .outlooks
        .iter()
        .find(|o| o.day == day && o.ty == T::Categorical)
        .or_else(|| {
            app.state
                .outlooks
                .iter()
                .find(|o| o.day == day && o.ty == app.state.outlook_type)
        });
    if let Some(o) = primary {
        let issued = o
            .issue
            .map(|t| crate::timefmt::fmt_central(&t))
            .unwrap_or_else(|| "?".into());
        ui.label(
            egui::RichText::new(format!("{} — issued {issued}", o.forecaster))
                .weak()
                .small(),
        );
        if let Some(expire) = o.expire {
            ui.label(
                egui::RichText::new(format!(
                    "valid until {}",
                    crate::timefmt::fmt_central(&expire)
                ))
                .weak()
                .small(),
            );
        }
    }

    if app.state.outlook_all_types {
        for ty in [T::Categorical, T::Tornado, T::Wind, T::Hail] {
            if ty.is_probability() && !radar_core::outlooks::probabilities_available(day) {
                continue;
            }
            ui.add_space(4.0);
            ui.separator();
            ui.label(egui::RichText::new(ty.label()).strong());
            match app
                .state
                .outlooks
                .iter()
                .find(|o| o.day == day && o.ty == ty)
            {
                Some(o) => outlook_legend(ui, o),
                None => {
                    ui.label(
                        egui::RichText::new(format!("loading {}…", ty.label().to_lowercase()))
                            .weak()
                            .small(),
                    );
                }
            }
        }
    } else {
        match app
            .state
            .outlooks
            .iter()
            .find(|o| o.day == day && o.ty == app.state.outlook_type)
        {
            Some(o) => outlook_legend(ui, o),
            None => {
                ui.label(
                    egui::RichText::new(format!(
                        "loading {} outlook day {day}…",
                        app.state.outlook_type.label()
                    ))
                    .weak()
                    .small(),
                );
            }
        }
    }

    ui.add_space(6.0);
    ui.label("Outlook fill");
    ui.add(egui::Slider::new(&mut app.state.outlook_opacity, 0.0..=1.0));
    ui.label(
        egui::RichText::new(
            "categorical fills sit under the radar; all product outlines are drawn on top",
        )
        .weak()
        .small(),
    );
}

/// One product's legend: risk levels for categorical, probabilities for
/// tornado/wind/hail.
fn outlook_legend(ui: &mut egui::Ui, o: &radar_core::outlooks::Outlook) {
    if o.ty == radar_core::outlooks::OutlookType::Categorical {
        let mut features: Vec<&radar_core::outlooks::OutlookFeature> = o.features.iter().collect();
        features.sort_by_key(|f| std::cmp::Reverse(f.risk_level().unwrap_or(0)));
        if features.is_empty() {
            ui.label(
                egui::RichText::new("no risk areas in this outlook")
                    .weak()
                    .small(),
            );
        }
        for f in features {
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                ui.painter().rect_filled(
                    rect,
                    2.0,
                    egui::Color32::from_rgb(f.stroke[0], f.stroke[1], f.stroke[2]),
                );
                ui.label(egui::RichText::new(f.headline()).strong());
            });
            ui.label(egui::RichText::new(f.description()).weak().small());
        }
    } else {
        if o.features.is_empty() {
            ui.label(
                egui::RichText::new(format!("no {} areas in this outlook", o.ty.noun()))
                    .weak()
                    .small(),
            );
        }
        for f in &o.features {
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                ui.painter().rect_filled(
                    rect,
                    2.0,
                    egui::Color32::from_rgb(f.stroke[0], f.stroke[1], f.stroke[2]),
                );
                let text = if f.name.is_empty() {
                    f.probability_text()
                } else {
                    f.name.clone()
                };
                ui.label(egui::RichText::new(text).strong());
            });
        }
        if !o.features.is_empty() {
            ui.label(
                egui::RichText::new(format!(
                    "chance of {} within 25 miles of a point",
                    o.ty.noun()
                ))
                .weak()
                .small(),
            );
        }
    }
}

fn qpe_legend(ui: &mut egui::Ui, product: radar_data::mrms::MrmsProduct) {
    let ffg = product.is_ffg();
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new(if ffg { "rain needed in" } else { "rainfall in" })
                .small()
                .weak(),
        );
        for (label, inches) in [
            ("0.1", 0.1f32),
            ("0.5", 0.5),
            ("1", 1.0),
            ("2", 2.0),
            ("4", 4.0),
        ] {
            let mm = inches * 25.4;
            let c = map::qpe_rgba(mm, ffg);
            let (swatch, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().rect_filled(
                swatch,
                2.0,
                egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], 255),
            );
            ui.label(egui::RichText::new(label).small().weak());
        }
    });
}

fn model_field_legend(ui: &mut egui::Ui, kind: radar_data::HrrrFieldKind) {
    let (unit, samples): (&str, &[(f32, &str)]) = match kind {
        radar_data::HrrrFieldKind::Qpf => (
            "in",
            &[
                (0.1, "0.1"),
                (0.5, "0.5"),
                (1.0, "1"),
                (2.0, "2"),
                (4.0, "4"),
            ],
        ),
        radar_data::HrrrFieldKind::Cape => (
            "J/kg",
            &[
                (250.0, "250"),
                (500.0, "500"),
                (1000.0, "1k"),
                (2000.0, "2k"),
                (4000.0, "4k"),
            ],
        ),
        radar_data::HrrrFieldKind::Shear => (
            "m/s",
            &[
                (5.0, "5"),
                (10.0, "10"),
                (15.0, "15"),
                (20.0, "20"),
                (30.0, "30"),
            ],
        ),
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(unit).small().weak());
        for (value, label) in samples {
            let mm = if kind == radar_data::HrrrFieldKind::Qpf {
                *value * 25.4
            } else {
                *value
            };
            let c = map::model_field_rgba(kind, mm);
            let (swatch, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().rect_filled(
                swatch,
                2.0,
                egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], 255),
            );
            ui.label(egui::RichText::new(*label).small().weak());
        }
    });
}

/// Small key for FutureCast's winter palette.
fn futurecast_type_legend(ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        for (label, color) in [
            ("rain", egui::Color32::from_rgb(0, 200, 0)),
            ("snow", egui::Color32::from_rgb(100, 160, 255)),
            ("ice", egui::Color32::from_rgb(170, 80, 230)),
            ("freezing rain", egui::Color32::from_rgb(230, 50, 170)),
        ] {
            let (swatch, _) = ui.allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
            ui.painter().rect_filled(swatch, 2.0, color);
            ui.label(egui::RichText::new(label).small().weak());
        }
    });
}

/// The 3D pane's display controls (its bottom-right "Controls" chip).
fn view3d_controls_window(ctx: &egui::Context, app: &mut StormApp) {
    if !app.state.view3d_controls_open || !app.state.view3d_open {
        return;
    }
    let scale = app.sidebar_scale.max(0.5);
    let size = egui::vec2(330.0 * scale, 470.0 * scale);
    let mut open = true;
    egui::Window::new("3D controls")
        .id(egui::Id::new("stormscope.view3d_controls"))
        .open(&mut open)
        .resizable(false)
        .default_size(size)
        .default_pos(anchored_pos(ctx, app.view3d_rect_at, size, scale))
        .show(ctx, |ui| {
            apply_text_scale(ui, scale);
            let mut sliders: Vec<(u8, egui::Rect)> = Vec::new();
            ui.horizontal(|ui| {
                ui.label("Product");
                let before = app.state.view3d_moment;
                egui::ComboBox::from_id_salt("view3d-product")
                    .selected_text(app.state.view3d_moment.label())
                    .show_ui(ui, |ui| {
                        for moment in crate::state::available_moments(&app.state) {
                            let label = if moment.unit().is_empty() {
                                moment.label().to_string()
                            } else {
                                format!("{} ({})", moment.label(), moment.unit())
                            };
                            ui.selectable_value(&mut app.state.view3d_moment, moment, label);
                        }
                    });
                if app.state.view3d_moment != before {
                    let (lo, hi) =
                        radar_render::ColorTable::for_moment(app.state.view3d_moment).range();
                    app.state.view3d_threshold = app.state.view3d_threshold.clamp(lo, hi);
                    app.view3d_section_key = None;
                }
            });
            let (lo, hi) = radar_render::ColorTable::for_moment(app.state.view3d_moment).range();
            let threshold_span = (hi - lo).abs();
            let threshold_step = if threshold_span <= 2.0 {
                0.02
            } else if threshold_span <= 15.0 {
                0.25
            } else {
                1.0
            };
            let threshold_wheel_step = if threshold_span <= 2.0 {
                0.05
            } else if threshold_span <= 15.0 {
                0.5
            } else {
                2.0
            };
            ui.horizontal(|ui| {
                ui.label("Echo ≥");
                let r = ui.add(
                    egui::Slider::new(&mut app.state.view3d_threshold, lo..=hi)
                        .step_by(threshold_step),
                );
                sliders.push((0, r.rect));
            });
            let r =
                ui.add(egui::Slider::new(&mut app.state.view3d_alpha, 0.1..=1.0).text("Opacity"));
            sliders.push((1, r.rect));
            let r = ui.add(
                egui::Slider::new(&mut app.state.view3d_ve, 1.0..=20.0)
                    .step_by(0.5)
                    .text("Height ×"),
            );
            sliders.push((2, r.rect));

            let mut tilts: Vec<f32> = app
                .state
                .display_volume_for(app.state.view3d_moment)
                .map(|vol| {
                    vol.sweeps
                        .iter()
                        .filter(|sw| sw.moment(app.state.view3d_moment).is_some())
                        .map(|sw| sw.elevation_deg)
                        .collect()
                })
                .unwrap_or_default();
            tilts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            tilts.dedup_by(|a, b| (*a - *b).abs() < 0.01);
            ui.horizontal(|ui| {
                ui.label("Tilt");
                let label =
                    |v: Option<f32>| v.map_or_else(|| "all".to_string(), |t| format!("{t:.1}°"));
                egui::ComboBox::from_id_salt("view3d-tilt-lo")
                    .selected_text(label(app.state.view3d_tilt_lo))
                    .width(64.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.state.view3d_tilt_lo, None, "all");
                        for t in &tilts {
                            ui.selectable_value(
                                &mut app.state.view3d_tilt_lo,
                                Some(*t),
                                format!("{t:.1}°"),
                            );
                        }
                    });
                ui.label("to");
                egui::ComboBox::from_id_salt("view3d-tilt-hi")
                    .selected_text(label(app.state.view3d_tilt_hi))
                    .width(64.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.state.view3d_tilt_hi, None, "all");
                        for t in &tilts {
                            ui.selectable_value(
                                &mut app.state.view3d_tilt_hi,
                                Some(*t),
                                format!("{t:.1}°"),
                            );
                        }
                    });
            });
            if let (Some(lo), Some(hi)) = (app.state.view3d_tilt_lo, app.state.view3d_tilt_hi) {
                if lo > hi {
                    app.state.view3d_tilt_hi = Some(lo);
                }
            }

            let r = ui.add(
                egui::Slider::new(&mut app.state.view3d_alt_lo_ft, 0.0..=65_000.0)
                    .step_by(1_000.0)
                    .text("Altitude from")
                    .suffix(" ft"),
            );
            sliders.push((3, r.rect));
            let r = ui.add(
                egui::Slider::new(&mut app.state.view3d_alt_hi_ft, 0.0..=65_000.0)
                    .step_by(1_000.0)
                    .text("Altitude to")
                    .suffix(" ft"),
            );
            sliders.push((4, r.rect));
            if app.state.view3d_alt_lo_ft > app.state.view3d_alt_hi_ft {
                app.state.view3d_alt_hi_ft = app.state.view3d_alt_lo_ft;
            }

            ui.horizontal(|ui| {
                ui.label("Detail");
                egui::ComboBox::from_id_salt("view3d-detail")
                    .selected_text(app.state.view3d_detail.label())
                    .show_ui(ui, |ui| {
                        for d in radar_render::MeshDetail::ALL {
                            ui.selectable_value(&mut app.state.view3d_detail, d, d.label());
                        }
                    });
                if ui
                    .button("Fit view")
                    .on_hover_text("Re-fit the camera to this volume")
                    .clicked()
                {
                    crate::ui::volume3d::fit_view(&mut app.state);
                }
            });

            // --- Cross-section curtain (RHI) -----------------------------
            ui.separator();
            ui.checkbox(&mut app.state.view3d_section, "Cross-section")
                .on_hover_text(
                    "Cut a vertical slice through the volume along one azimuth \
                     (solid = data, transparent = no measurement)",
                );
            if app.state.view3d_section {
                ui.horizontal(|ui| {
                    ui.label("Azimuth");
                    let r = ui.add(
                        egui::Slider::new(&mut app.state.view3d_section_az, 0.0..=359.0)
                            .step_by(1.0)
                            .suffix("°"),
                    );
                    sliders.push((5, r.rect));
                });
            }

            // --- Isosurfaces (echo shells) -------------------------------
            let ref_like = matches!(
                app.state.view3d_moment,
                Moment::Reflectivity | Moment::CompositeReflectivity
            );
            ui.horizontal(|ui| {
                ui.label("Shells");
                for (i, dbz) in app.state.view3d_shell_preset.dbz().into_iter().enumerate() {
                    let mut on = app.state.view3d_iso[i];
                    let resp =
                        ui.add_enabled(ref_like, egui::Checkbox::new(&mut on, format!("{dbz:.0}")));
                    if resp.changed() {
                        app.state.view3d_iso[i] = on;
                    }
                }
                ui.label(
                    egui::RichText::new(if ref_like { "dBZ" } else { "REF only" })
                        .weak()
                        .small(),
                );
                egui::ComboBox::from_id_salt("view3d-shell-preset")
                    .selected_text(app.state.view3d_shell_preset.label())
                    .width(88.0 * scale)
                    .show_ui(ui, |ui| {
                        for preset in crate::state::ShellPreset::ALL {
                            ui.selectable_value(
                                &mut app.state.view3d_shell_preset,
                                preset,
                                preset.label(),
                            );
                        }
                    })
                    .response
                    .on_hover_text(
                        "Which dBZ the three shells mean: the convective set \
                         (30/50/65) or winter (10/20/30, where snow lives)",
                    );
            });

            // --- Storm-relative motion (the SRM product's inputs) --------
            if app.state.view3d_moment == Moment::StormRelativeVelocity {
                ui.separator();
                ui.label(
                    egui::RichText::new("Storm motion (SRM subtracts this)")
                        .small()
                        .weak(),
                );
                let r = ui.add(
                    egui::Slider::new(&mut app.state.srm_dir_deg, 0.0..=359.0)
                        .step_by(1.0)
                        .text("Toward")
                        .suffix("°"),
                );
                sliders.push((6, r.rect));
                let r = ui.add(
                    egui::Slider::new(&mut app.state.srm_speed_kt, 0.0..=80.0)
                        .step_by(1.0)
                        .text("Speed")
                        .suffix(" kt"),
                );
                sliders.push((7, r.rect));
                if let Some((toward, kt)) = app.mean_storm_motion() {
                    if ui
                        .button(format!("Auto from tracks ({toward:.0}° / {kt:.0} kt)"))
                        .on_hover_text(
                            "Use the mean motion of the tracked cells to seed the SRM product",
                        )
                        .clicked()
                    {
                        app.state.srm_dir_deg = toward;
                        app.state.srm_speed_kt = kt.clamp(0.0, 80.0);
                    }
                } else {
                    ui.label(
                        egui::RichText::new("No storm tracks yet for auto motion")
                            .weak()
                            .small(),
                    );
                }
            }

            // --- Ground overlays -----------------------------------------
            ui.checkbox(&mut app.state.view3d_alerts, "Warning polygons")
                .on_hover_text(
                    "NWS warning polygons draped on the 3D ground — its own \
                     switch, so the map's alert layer can differ",
                );
            if app.state.view3d_alerts {
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.label("Fill");
                    let r = ui.add(
                        egui::Slider::new(&mut app.state.view3d_alerts_fill, 0.0..=1.0)
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                    );
                    sliders.push((8, r.rect));
                });
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.label("Walls ≤");
                    let r = ui.add(
                        egui::Slider::new(&mut app.state.view3d_alerts_top_kft, 0.0..=70.0)
                            .step_by(5.0)
                            .suffix(" k ft"),
                    );
                    sliders.push((9, r.rect));
                })
                .response
                .on_hover_text(
                    "How high the warning walls rise: the polygon wraps the storm in \
                     3D instead of lying flat on the ground (0 = flat)",
                );
            }
            ui.checkbox(&mut app.state.view3d_probe, "Data probe")
                .on_hover_text(
                    "Hover the pane: first echo and strongest echo under the \
                     cursor, with height and distance",
                );

            control_window_wheel(ui, &sliders, |target, steps| match target {
                0 => {
                    app.state.view3d_threshold =
                        (app.state.view3d_threshold + threshold_wheel_step * steps).clamp(lo, hi);
                }
                1 => {
                    app.state.view3d_alpha =
                        (app.state.view3d_alpha + 0.05 * steps).clamp(0.1, 1.0);
                }
                2 => {
                    app.state.view3d_ve = (app.state.view3d_ve + 0.5 * steps).clamp(1.0, 20.0);
                }
                3 => {
                    app.state.view3d_alt_lo_ft = (app.state.view3d_alt_lo_ft + 1_000.0 * steps)
                        .clamp(0.0, app.state.view3d_alt_hi_ft);
                }
                4 => {
                    app.state.view3d_alt_hi_ft = (app.state.view3d_alt_hi_ft + 1_000.0 * steps)
                        .clamp(app.state.view3d_alt_lo_ft, 65_000.0);
                }
                5 => {
                    app.state.view3d_section_az =
                        (app.state.view3d_section_az + steps).rem_euclid(360.0);
                }
                6 => {
                    app.state.srm_dir_deg = (app.state.srm_dir_deg + steps).rem_euclid(360.0);
                }
                7 => {
                    app.state.srm_speed_kt = (app.state.srm_speed_kt + steps).clamp(0.0, 80.0);
                }
                8 => {
                    app.state.view3d_alerts_fill =
                        (app.state.view3d_alerts_fill + 0.05 * steps).clamp(0.0, 1.0);
                }
                9 => {
                    app.state.view3d_alerts_top_kft =
                        (app.state.view3d_alerts_top_kft + 5.0 * steps).clamp(0.0, 70.0);
                }
                _ => {}
            });
        });
    if !open {
        app.state.view3d_controls_open = false;
    }
}

/// A small chip button pinned by its right edge at `right_top`, used for the
/// pane controls. Sized to its label so "Max"/"Split"/"Fit" all fit.
/// Map-chip type size. The phone chips are primary touch targets and the
/// stock 10 pt "Small" is hard to read and hit on a phone; desktops keep the
/// compact look.
fn chip_font_size(ui: &egui::Ui) -> f32 {
    if cfg!(target_os = "android") {
        14.0
    } else {
        egui::TextStyle::Small.resolve(ui.style()).size
    }
}

/// Padding around a chip's label (phone chips get a ~40 pt-tall target).
fn chip_padding() -> egui::Vec2 {
    if cfg!(target_os = "android") {
        egui::vec2(20.0, 11.0)
    } else {
        egui::vec2(16.0, 9.0)
    }
}

fn chip_button(ui: &mut egui::Ui, rect: egui::Rect, label: &str, font: f32) -> egui::Response {
    ui.put(
        rect,
        egui::Button::new(egui::RichText::new(label).size(font))
            .fill(egui::Color32::from_black_alpha(240))
            .corner_radius(12.0),
    )
}

fn chip_galley(ui: &egui::Ui, label: &str, font: f32) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(font),
        egui::Color32::WHITE,
    )
}

fn pane_chip(ui: &mut egui::Ui, right_top: egui::Pos2, label: &str, scale: f32) -> egui::Response {
    let font = chip_font_size(ui) * scale;
    let galley = chip_galley(ui, label, font);
    let size = galley.size() + chip_padding() * scale;
    let rect = egui::Rect::from_min_size(egui::pos2(right_top.x - size.x, right_top.y), size);
    chip_button(ui, rect, label, font)
}

/// Extra text/element scale for the sidebar on high-res monitors.
///
/// Keyed off the *monitor's physical height* (`monitor points × native
/// scale`), not the window size: a small window on a 4K screen still gets
/// the boost. The boost tops the sidebar up so its total on-screen size
/// matches a 1080p baseline — i.e. `extra = (phys / 1080) / os_scale`:
///
/// * 4K @1x OS scale → 2.5x sidebar text (capped)
/// * 4K at 150% OS scale → ~1.67x on top of the 1.5x
/// * 4K @2x OS scale → 1.0 (the OS already doubled everything)
/// * 1080p → 1.0
///
/// Unknown monitor falls back to the window's physical height. Boost is
/// doubled past the baseline and capped at 2.5x.
fn hidpi_text_scale(
    monitor_points_h: Option<f32>,
    native_ppp: Option<f32>,
    pixels_per_point: f32,
    window_logical_h: f32,
) -> f32 {
    let phys_h = match (monitor_points_h, native_ppp) {
        (Some(mh), Some(nppp)) => mh * nppp,
        _ => window_logical_h * pixels_per_point,
    };
    let raw = (phys_h / 1080.0) / pixels_per_point.max(0.5);
    (1.0 + (raw - 1.0) * 2.0).clamp(1.0, 2.5)
}

/// Content scale for the phone-tuned windows (Map controls, Settings).
///
/// The inflation above exists so popup type is readable on a phone, where the
/// content rect is only ~360 pt wide. A tablet has room to spare, so the same
/// scale lands oversized there; pull it back a notch on wide Android windows
/// only — phones and desktop keep exactly what they had.
pub(crate) fn popup_content_scale(ctx: &egui::Context, scale: f32) -> f32 {
    let r = ctx.content_rect();
    let tablet = cfg!(target_os = "android") && r.width().min(r.height()) >= 600.0;
    // The cap matters: a tablet's sidebar scale (x2.0 here) multiplied by the
    // phone inflation lands near x3, which is larger than any desktop panel.
    if tablet {
        (scale * 0.7).min(1.8)
    } else {
        scale
    }
}

/// Enlarge fonts + spacing by `scale` (see [`hidpi_text_scale`]). Applied to
/// a panel/window's root Ui each frame (a fresh style copy per frame, so
/// sizes never compound). Combo/menu popups live in their own layers and
/// keep context style.
pub(crate) fn apply_text_scale(ui: &mut egui::Ui, scale: f32) {
    if (scale - 1.0).abs() < 0.01 {
        return;
    }
    let style = ui.style_mut();
    for font in style.text_styles.values_mut() {
        font.size = (font.size * scale).clamp(9.0, 64.0);
    }
    style.spacing.item_spacing *= scale;
    style.spacing.button_padding *= scale;
    #[cfg(target_os = "android")]
    {
        // Touch settings need real finger-sized rows, not just larger text.
        style.spacing.interact_size.x = (style.spacing.interact_size.x * scale).max(44.0);
        style.spacing.interact_size.y = (style.spacing.interact_size.y * scale).max(40.0);
    }
    style.spacing.indent *= scale;
    style.spacing.slider_width *= scale;
    style.spacing.combo_width *= scale;
    style.spacing.text_edit_width *= scale;
}

/// Pure open/close decision for the auto-hide sidebar (kept free of egui
/// input plumbing so it can be unit-tested).
///
/// * `pinned` — user asked to keep the sidebar open.
/// * `was_open` — the target from last frame (drives the hysteresis: a
///   narrow edge zone opens it, a wider zone keeps it open).
/// * `pressing` — any pointer button held: suppresses peeking open so a map
///   pan ending at the left edge doesn't pop the sidebar mid-drag.
/// * `pointer` — latest pointer position in screen coords (`None` when the
///   pointer left the window / touch without hover).
/// * `middle` — the rect between the top status bar and bottom timeline.
fn sidebar_want_open(
    pinned: bool,
    was_open: bool,
    pressing: bool,
    pointer: Option<egui::Pos2>,
    middle: egui::Rect,
    panel_w: f32,
) -> bool {
    if pinned {
        return true;
    }
    let Some(p) = pointer else {
        return false;
    };
    if !middle.y_range().contains(p.y) {
        return false;
    }
    // Narrow zone at the left edge peeks it open (never mid-gesture).
    if !pressing && p.x - middle.min.x < SIDEBAR_EDGE_PX {
        return true;
    }
    // Wide zone keeps it open while interacting (sliders, combos, popups).
    was_open && p.x < middle.min.x + panel_w + SIDEBAR_CLOSE_SLOP
}

/// Full-height target for the sidebar panel: the middle rect minus a small
/// margin, floored so it stays usable on short windows.
/// Height of the panel's *content* inside its frame: the frame's own vertical
/// padding (side_top_panel = Margin::symmetric(8, 2) → 4 pt) is subtracted so
/// the visible panel ends exactly at `middle.max.y` — flush against the
/// timeline bar instead of leaving a gap above the Play button.
fn sidebar_content_height(middle: egui::Rect, frame_vertical_margin: f32) -> f32 {
    (middle.height() - frame_vertical_margin).max(120.0)
}

/// Auto-hiding controls sidebar: slides in from the left when the pointer
/// touches the left edge (or when pinned), slides back out once the pointer
/// leaves the sidebar zone.
fn sidebar_overlay(ctx: &egui::Context, app: &mut StormApp, middle: egui::Rect) {
    // High-res auto-scale from the *monitor*: larger panel + text on tall
    // physical displays (e.g. 4K), topping up whatever OS scaling exists.
    let ppp = ctx.pixels_per_point();
    let (mon_h, nppp) = ctx.input(|i| {
        (
            i.viewport().monitor_size.map(|s| s.y),
            i.viewport().native_pixels_per_point,
        )
    });
    let auto_scale = hidpi_text_scale(mon_h, nppp, ppp, middle.height());
    // The Settings slider (persisted in site.json) multiplies the automatic
    // HiDPI scale for the whole chrome — sidebar, popups, map buttons/chips
    // and the bottom timeline bar.
    let scale = (auto_scale * crate::state::sanitize_ui_scale(app.state.ui_scale))
        .clamp(crate::state::UI_SCALE_MIN, 4.0);
    app.sidebar_scale = scale;
    // The phone sidebar is the Settings page; the desktop-sized type is hard
    // to read and tap. Keep the base scale for popups, but enlarge the drawer
    // itself on Android.
    let ui_scale = if cfg!(target_os = "android") {
        popup_content_scale(ctx, scale * 1.5)
    } else {
        scale
    };
    let panel_w = if cfg!(target_os = "android") {
        // The map's Settings chip pins the sidebar; on a phone that is the
        // settings page, so give it the full map area instead of a narrow
        // half-width drawer. Hover/edge peeks keep the compact width.
        if app.state.sidebar_pinned {
            middle.width()
        } else {
            (middle.width() * 0.5).max(220.0)
        }
    } else {
        SIDEBAR_WIDTH * scale
    };

    let pointer = ctx.pointer_latest_pos();
    // Don't peek open mid-gesture: a map pan ending at the left edge must
    // not pop the sidebar over the map mid-drag.
    let pressing = ctx.input(|i| i.pointer.any_down());
    // Clear the touch-close latch only once the pointer is outside the panel
    // and no button is held: the tap that hit Close is itself inside it.
    if app.state.sidebar_dismissed {
        let outside = pointer.is_none_or(|p| {
            p.x > middle.min.x + panel_w + SIDEBAR_CLOSE_SLOP || !middle.y_range().contains(p.y)
        });
        if outside && !pressing {
            app.state.sidebar_dismissed = false;
        }
    }
    let want_open = !app.state.sidebar_dismissed
        && sidebar_want_open(
            app.state.sidebar_pinned,
            app.sidebar_open,
            pressing,
            pointer,
            middle,
            panel_w,
        );
    app.sidebar_open = want_open;

    let frac = ctx.animate_bool_with_time(
        egui::Id::new("stormscope.sidebar"),
        want_open,
        SIDEBAR_ANIM_SECS,
    );

    if frac <= 0.001 {
        edge_hint(ctx, app, middle, scale);
        return;
    }
    if frac < 1.0 {
        ctx.request_repaint();
    }

    // Slide from fully off-screen (left of the middle rect) to docked.
    let x_off = -(panel_w + 12.0) * (1.0 - frac);
    let pos = egui::pos2(middle.min.x + x_off, middle.min.y);

    egui::Area::new(egui::Id::new("stormscope.sidebar.area"))
        .fixed_pos(pos)
        .movable(false)
        .interactable(true)
        .constrain(false)
        .fade_in(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            apply_text_scale(ui, ui_scale);
            let frame = egui::Frame::side_top_panel(ui.style());
            let frame_v = f32::from(frame.inner_margin.top) + f32::from(frame.inner_margin.bottom);
            let frame_h = f32::from(frame.inner_margin.left) + f32::from(frame.inner_margin.right);
            frame.show(ui, |ui| {
                // panel_w includes the frame padding. Constraining the content
                // to the inside width stops long labels/buttons running off
                // the right edge of a phone screen.
                let inner_w = (panel_w - frame_h).max(1.0);
                ui.set_min_width(inner_w);
                ui.set_max_width(inner_w);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                // Pin the middle height: a bare Area sizes to its content,
                // which left the sidebar as a short floating box. Subtracting
                // the frame's own padding makes the visible panel reach the
                // timeline instead of stopping 16 pt short of it.
                let h = sidebar_content_height(middle, frame_v);
                ui.set_min_height(h);
                ui.set_max_height(h);
                sidebar_header(ui, app);
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(ui.available_height())
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        controls_body(ui, app);
                    });
            });
        });
}

/// Slim "›" tab at the left edge while the sidebar is hidden — a visual cue
/// that controls live there. Non-interactive (clicks pass through to the
/// map); hovering it already peeks the sidebar via the edge zone.
fn edge_hint(ctx: &egui::Context, app: &mut StormApp, middle: egui::Rect, scale: f32) {
    let cy = middle.center().y;
    let pos = egui::pos2(middle.min.x + 3.0, cy - 26.0);
    let resp = egui::Area::new(egui::Id::new("stormscope.sidebar.hint"))
        .fixed_pos(pos)
        .movable(false)
        .interactable(true)
        .constrain(false)
        .fade_in(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(egui::Color32::from_black_alpha(150))
                .corner_radius(6.0)
                .inner_margin(egui::Margin::symmetric(5, 10))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new("❯")
                            .color(egui::Color32::from_white_alpha(200))
                            .size(14.0 * scale),
                    );
                });
        })
        .response;
    if resp.clicked() {
        app.state.sidebar_pinned = true;
    }
    if resp.hovered() {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// The fixed sidebar header. It lives outside the scroll area so the title and
/// the Close button never clip at the top, even when the controls below are
/// scrolled.
fn sidebar_header(ui: &mut egui::Ui, app: &mut StormApp) {
    // The taller Close button touches the very top edge of the floating area
    // with only a 2 pt lead; its rounded top (and the heading's cap height)
    // were clipped by the area's clip rect on the phone.
    ui.add_space(if cfg!(target_os = "android") {
        12.0
    } else {
        2.0
    });
    ui.horizontal(|ui| {
        let title_size = if cfg!(target_os = "android") {
            20.0
        } else {
            26.0
        };
        ui.label(egui::RichText::new("Settings").strong().size(title_size));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let close = if cfg!(target_os = "android") {
                ui.add(egui::Button::new("Close").min_size(egui::vec2(88.0, 48.0)))
            } else {
                ui.add(egui::Button::new("Close").min_size(egui::vec2(52.0, 24.0)))
            };
            if close.on_hover_text("Hide the controls").clicked() {
                app.state.sidebar_pinned = false;
                app.state.sidebar_dismissed = true;
            }
            // Android opens/closes the sidebar from the map's Settings chip
            // and Close here, so the Pin toggle is a desktop-only affordance.
            if !cfg!(target_os = "android") {
                ui.checkbox(&mut app.state.sidebar_pinned, "Pin")
                    .on_hover_text("Keep the sidebar open instead of auto-hiding");
            }
        });
    });
    // The old top status bar's useful identity line lives here now: site,
    // product/tilt, and version. Scan age, latency, alert count and status
    // text are deliberately not repeated anywhere.
    ui.label(
        egui::RichText::new(format!(
            "site {} · {} {:.1}° · v{}",
            app.state.site_id,
            app.state.moment.label(),
            app.state.tilt_deg,
            crate::display_version()
        ))
        .weak()
        .small(),
    );
    if !app.state.sidebar_pinned {
        ui.label(
            egui::RichText::new(if cfg!(target_os = "android") {
                "tap Settings (map corner) to open · Close to hide"
            } else {
                "hover the left edge to peek · Pin to keep open"
            })
            .weak()
            .small(),
        );
    }
    if (app.sidebar_scale - 1.0).abs() > 0.01 {
        ui.label(
            egui::RichText::new(format!("UI scale ×{:.2}", app.sidebar_scale))
                .weak()
                .small(),
        );
    }
}

fn controls_body(ui: &mut egui::Ui, app: &mut StormApp) {
    ui.add_space(6.0);

    // Site selector.
    ui.add_space(6.0);
    ui.label("Radar site");
    let sites: Vec<&str> = app
        .data
        .lock()
        .unwrap()
        .sites
        .iter()
        .map(|s| s.id)
        .collect();
    let draft_id = egui::Id::new("stormscope.settings.site_draft");
    let mut selected = ui
        .ctx()
        .data(|d| d.get_temp::<(String, String)>(draft_id))
        .filter(|(active, _)| active == &app.state.site_id)
        .map(|(_, draft)| draft)
        .unwrap_or_else(|| app.state.site_id.clone());
    egui::ComboBox::from_id_salt("site")
        .selected_text(selected.clone())
        .show_ui(ui, |ui| {
            for id in sites {
                ui.selectable_value(&mut selected, id.to_string(), id);
            }
        });
    ui.ctx()
        .data_mut(|d| d.insert_temp(draft_id, (app.state.site_id.clone(), selected.clone())));
    ui.horizontal(|ui| {
        if ui.button("Apply site").clicked() {
            app.open_site(&selected);
        }
        if ui
            .button("Set default")
            .on_hover_text(
                "Use this site every time Stormscope starts, overriding the \
                 GPS/nearest default",
            )
            .clicked()
        {
            app.state.default_site = Some(selected.clone());
            app.state.persist_default_site();
            app.open_site(&selected);
        }
    });
    match &app.state.default_site {
        Some(id) => ui.label(egui::RichText::new(format!("default: {id}")).weak().small()),
        None => ui.label(
            egui::RichText::new(if cfg!(target_os = "android") {
                "default: nearest radar to GPS"
            } else {
                "default: Norman (KTLX)"
            })
            .weak()
            .small(),
        ),
    };

    radar_panes::settings_controls(ui, app);

    // Product and tilt now live in each pane's own Map Controls window, so
    // the app-wide Settings drawer stays site/layer focused.

    // The radar display sliders (opacity / Min dBZ) moved into the map's
    // "Controls" window, bottom-right of the map itself.

    // Alerts toggle.
    ui.add_space(6.0);
    ui.checkbox(&mut app.state.show_mrms, "MRMS mosaic")
        .on_hover_text(match &app.state.mrms {
            Some((m, at)) => {
                let first = m.first();
                format!(
                    "{} — the multi-radar composite ({} · fetched {} min ago, \
                     CONUS + a sharp radar window). Downloads the newest file when \
                     enabled and every 10 minutes.",
                    first.map_or("MRMS", |x| x.product.label()),
                    first.map_or("--:--Z".to_string(), |x| x
                        .time
                        .format("%H:%MZ")
                        .to_string()),
                    at.elapsed().as_secs() / 60
                )
            }
            None if app.state.mrms_requested_at.is_some() => {
                "Downloading the multi-radar composite…".to_string()
            }
            None => "Multi-radar composite reflectivity, under the radar layer — \
                     downloads on enable."
                .to_string(),
        });
    let level3_before = app.state.show_level3;
    ui.checkbox(&mut app.state.show_level3, "N0Q Level III composite")
        .on_hover_text(match &app.state.level3 {
            Some((_image, at)) => format!(
                "IEM N0Q base-reflectivity composite (official Level III feed) · \
                 fetched {} min ago",
                at.elapsed().as_secs() / 60
            ),
            None if app.state.level3_pending => "Downloading N0Q Level III…".to_string(),
            None => "Official NEXRAD Level III N0Q composite from the Iowa Environmental \
                     Mesonet, under the radar layer. Downloads on enable."
                .to_string(),
        });
    if app.state.show_level3 && !level3_before {
        app.state.level3 = None;
        app.state.level3_site.clear();
        app.fetch_level3_now();
    }
    if app.state.show_level3
        && let Some(err) = &app.state.level3_error
    {
        ui.label(egui::RichText::new(format!("N0Q: {err}")).weak().small());
    }
    ui.checkbox(&mut app.state.show_qpe, "QPE / FFG rainfall")
        .on_hover_text(
            "MRMS quantitative precipitation estimate or FLASH flash-flood guidance \
             (rain needed), under the radar layer.",
        );
    if app.state.show_qpe {
        let mut product = app.state.qpe_product;
        egui::ComboBox::from_id_salt("qpe-product")
            .selected_text(product.label())
            .show_ui(ui, |ui| {
                for p in [
                    radar_data::mrms::MrmsProduct::MultiSensorQpe01h,
                    radar_data::mrms::MrmsProduct::MultiSensorQpe03h,
                    radar_data::mrms::MrmsProduct::MultiSensorQpe06h,
                    radar_data::mrms::MrmsProduct::MultiSensorQpe24h,
                    radar_data::mrms::MrmsProduct::RadarOnlyQpe01h,
                    radar_data::mrms::MrmsProduct::RadarOnlyQpe03h,
                    radar_data::mrms::MrmsProduct::RadarOnlyQpe06h,
                    radar_data::mrms::MrmsProduct::RadarOnlyQpe24h,
                    radar_data::mrms::MrmsProduct::FlashFfg01h,
                    radar_data::mrms::MrmsProduct::FlashFfg03h,
                    radar_data::mrms::MrmsProduct::FlashFfg06h,
                ] {
                    ui.selectable_value(&mut product, p, p.label());
                }
            });
        if product != app.state.qpe_product {
            app.state.qpe_product = product;
            app.state.qpe = None;
            app.state.qpe_requested_at = None;
        }
        // Opacity lives in the map's Controls window; keep this Settings
        // section to the product choice and its legend.
        qpe_legend(ui, app.state.qpe_product);
    }

    ui.checkbox(&mut app.state.show_model_field, "Model 2D field")
        .on_hover_text(
            "Local HRRR or RAP 2D fields: QPF, CAPE or 0–6 km shear. One field at a \
             time; forecast hour selectable. Not a model workstation.",
        );
    if app.state.show_model_field {
        let mut model = app.state.model_field_model;
        egui::ComboBox::from_id_salt("model-field-model")
            .selected_text(model.label())
            .show_ui(ui, |ui| {
                for m in [radar_data::FieldModel::Hrrr, radar_data::FieldModel::Rap] {
                    ui.selectable_value(&mut model, m, m.label());
                }
            });
        if model != app.state.model_field_model {
            app.state.model_field_model = model;
            app.state.model_field = None;
            app.state.model_field_requested_at = None;
        }
        let mut kind = app.state.model_field_kind;
        egui::ComboBox::from_id_salt("model-field-kind")
            .selected_text(kind.label())
            .show_ui(ui, |ui| {
                for k in [
                    radar_data::HrrrFieldKind::Qpf,
                    radar_data::HrrrFieldKind::Cape,
                    radar_data::HrrrFieldKind::Shear,
                ] {
                    ui.selectable_value(&mut kind, k, k.label());
                }
            });
        if kind != app.state.model_field_kind {
            app.state.model_field_kind = kind;
            app.state.model_field = None;
            app.state.model_field_requested_at = None;
        }
        let mut hour = app.state.model_field_hour;
        egui::ComboBox::from_id_salt("model-field-hour")
            .selected_text(format!("f{hour:02}"))
            .show_ui(ui, |ui| {
                for h in [1u16, 3, 6, 9, 12, 15, 18] {
                    ui.selectable_value(&mut hour, h, format!("f{h:02}"));
                }
            });
        if hour != app.state.model_field_hour {
            app.state.model_field_hour = hour;
            app.state.model_field = None;
            app.state.model_field_requested_at = None;
        }
        // Opacity lives in the map's Controls window; keep this Settings
        // section to the model/field/hour choice and its legend.
        model_field_legend(ui, app.state.model_field_kind);
    }

    let futurecast_before = app.state.show_futurecast;
    let mut futurecast_setting = app.state.show_futurecast;
    ui.checkbox(&mut futurecast_setting, "FutureCast (HRRR)")
        .on_hover_text(match &app.state.futurecast {
            Some(fc) => format!(
                "HRRR {}Z run — {} of {} frames loaded; showing f{:02} valid {}.                  Simulated composite reflectivity: a model forecast, not observed radar.",
                fc.init.format("%H"),
                fc.loaded(),
                fc.plan.len(),
                fc.selected_info().map_or(0, |i| i.hour),
                fc.selected_info().map_or_else(
                    || "--".to_string(),
                    |i| i.valid
                        .with_timezone(crate::timefmt::central())
                        .format("%-I:%M %p")
                        .to_string()
                )
            ),
            None if app.state.futurecast_pending => {
                "Downloading the full 18-hour HRRR simulated reflectivity run…".to_string()
            }
            None => concat!(
                "The complete simulated composite reflectivity run from NOAA's HRRR ",
                "model, over the whole CONUS. The bar's 48 hr button loads ",
                "the extended cycle; both are model forecasts, not live radar."
            )
            .to_string(),
        });
    if futurecast_setting != app.state.show_futurecast {
        app.set_futurecast(futurecast_setting);
    }
    if app.state.show_futurecast != futurecast_before {
        if app.state.show_futurecast {
            app.state.loop_state = crate::state::LoopState::Paused;
            app.state.futurecast_playing = true;
            app.state.futurecast_last_step = ui.input(|i| i.time);
            app.state.futurecast_requested_at = None;
        } else {
            app.state.futurecast_playing = false;
        }
    }
    ui.checkbox(&mut app.state.show_goes, "GOES satellite")
        .on_hover_text(match &app.state.goes {
            Some((img, at)) => {
                let first = img.first();
                format!(
                    "{} from {} — {}, fetched {} min ago (CONUS + a sharp \
                     radar window; refreshes every 10 minutes)",
                    first.map_or("Satellite", |x| x.layer.label()),
                    first.map_or("GOES", |x| if x.west_satellite {
                        "GOES-West"
                    } else {
                        "GOES-East"
                    }),
                    first.map_or("satellite", |x| x.layer.source_label()),
                    at.elapsed().as_secs() / 60
                )
            }
            None if app.state.goes_pending.is_some() => {
                "Downloading the satellite frame…".to_string()
            }
            None => "GOES infrared/GeoColor composite under the radar — downloads on \
                     enable."
                .to_string(),
        });
    ui.checkbox(&mut app.state.show_alerts, "Show warnings")
        .on_hover_text(
            "NWS storm-based warning polygons (tornado, severe thunderstorm, \
             flash flood, winter storm warnings). Watches and advisories, \
             including Winter Weather Advisories, share their own switch and \
             fill in Map controls → Alerts.",
        );
    ui.checkbox(&mut app.state.show_tracks, "Show storm tracks");
    ui.checkbox(&mut app.state.show_county_borders, "County borders")
        .on_hover_text(
            "County and state outlines under the radar return, plus the county \
             grid of any zone-based watch. Only drawn when zoomed in close \
             (roughly radar-range scale); they stay off at wider regional \
             views to keep dragging smooth.",
        );
    ui.checkbox(&mut app.state.show_lsrs, "Storm reports")
        .on_hover_text("NWS Preliminary Local Storm Reports from the last 12 hours, plotted where the report places them; white-ringed dots are trained spotters");
    ui.checkbox(&mut app.state.show_mcds, "Mesoscale discussions")
        .on_hover_text(
            "SPC mesoscale discussion areas — hover for the watch chance, click for the full text",
        );
    ui.checkbox(&mut app.state.show_totals, "Station totals on map")
        .on_hover_text(
            "Diamonds at the NWS stations in this site's area, tagged with their \
             strongest rain/snow number; hover for the table, click for the totals window",
        );
    // 3D volume pane: the split/max controls live on the panes themselves
    // (top-right corner chips); this is the on/off + the display settings.
    ui.add_space(6.0);
    let mut view3d_open = app.state.view3d_open;
    if ui
        .checkbox(&mut view3d_open, "3D radar pane")
        .on_hover_text(
            "All elevation cuts of the current scan as one rotatable volume, \
             beside the map: drag the 3D pane to orbit, right-drag (or \
             middle-drag) to pan freely, wheel to zoom, double-click (or \
             Fit) to re-frame, and the bottom-right \"Controls\" chip opens \
             the display sliders. The \"Max\" chip maximizes either pane; \
             the divider between them drags",
        )
        .changed()
    {
        app.state.view3d_open = view3d_open;
        if view3d_open && app.state.radar_panes > 1 {
            app.state.radar_panes = 1;
            app.state.maximized_pane = None;
            app.pane_apps.clear();
            app.state.persist_pane_defaults();
        }
        if !view3d_open {
            app.state.pane_max = crate::state::PaneMax::None;
        }
    }
    // The 3D display controls (echo / opacity / height / tilt / altitude /
    // detail) live in the pane's own "Controls" window now.
    // --- Measure tool (RadarScope-style distance line + blue bubble) -----
    ui.add_space(8.0);
    ui.label("Measure");
    ui.horizontal(|ui| {
        let label = if app.state.measure_mode {
            "✕ Stop measuring"
        } else {
            "📏 Measure distance"
        };
        if ui
            .button(label)
            .on_hover_text("Drag on the map to measure — ends snap to pins")
            .clicked()
        {
            app.state.measure_mode = !app.state.measure_mode;
            app.state.measure_drag = None;
        }
        if (app.state.measure_a.is_some() || app.state.measure_b.is_some())
            && ui
                .button("Clear")
                .on_hover_text("Clear the measurement")
                .clicked()
        {
            app.state.measure_a = None;
            app.state.measure_b = None;
            app.state.measure_drag = None;
            app.state.measure_bubble_rect = None;
        }
    });
    match (
        app.state.measure_mode,
        app.state.measure_a,
        app.state.measure_b,
    ) {
        (true, Some(a), Some(b)) => {
            let m = radar_render::surface_distance_m(a.0, a.1, b.0, b.1);
            ui.label(
                egui::RichText::new(format!(
                    "{} · tap bubble for km/brg",
                    crate::ui::map::format_miles(m / 1609.344)
                ))
                .strong(),
            );
        }
        (true, _, _) => {
            ui.label(
                egui::RichText::new("drag on the map — ends snap to pins")
                    .weak()
                    .small(),
            );
        }
        (false, _, _) => {}
    }

    // --- User-placed map markers ------------------------------------------
    ui.add_space(8.0);
    ui.label("Markers");
    ui.horizontal(|ui| {
        let label = if app.state.add_marker_mode {
            "✕ Cancel placement"
        } else {
            "＋ Place marker"
        };
        if ui
            .button(label)
            .on_hover_text("Then click the map (Shift+click works too)")
            .clicked()
        {
            app.state.add_marker_mode = !app.state.add_marker_mode;
        }
        if !app.state.markers.is_empty()
            && ui
                .button("Clear all")
                .on_hover_text("Remove every marker")
                .clicked()
        {
            app.state.markers.clear();
            app.state.pending_marker = None;
            app.state.pending_marker_label.clear();
            app.state.persist_markers();
        }
    });

    // Rows: click = pan to it, ✎ = rename, ✕ = delete.
    let mut pan_to: Option<(f64, f64)> = None;
    let mut edit: Option<usize> = None;
    let mut del: Option<usize> = None;
    for (i, m) in app.state.markers.iter().enumerate() {
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new(m.display()).wrap())
                .on_hover_text(format!(
                    "{:.4}, {:.4} — click to center the map",
                    m.lat, m.lon
                ))
                .clicked()
            {
                pan_to = Some((m.lon, m.lat));
            }
            if ui.small_button("✎").on_hover_text("Rename").clicked() {
                edit = Some(i);
            }
            if ui.small_button("✕").on_hover_text("Delete").clicked() {
                del = Some(i);
            }
        });
        // Incoming-cell ETA under the row, when the tracker has one.
        if let Some(eta) = app.marker_etas.get(i).and_then(|e| e.as_ref()) {
            ui.label(
                egui::RichText::new(format!(
                    "⛈ ~{} · {:.0} mph {}",
                    crate::ui::map::fmt_eta(eta.minutes),
                    eta.speed_mph,
                    eta.compass
                ))
                .weak()
                .small(),
            );
        }
    }
    if app.state.markers.is_empty() {
        ui.label(
            egui::RichText::new("Shift+click the map to drop a pin")
                .weak()
                .small(),
        );
    }
    if let Some((lon, lat)) = pan_to {
        app.state.view.center_lon = lon;
        app.state.view.center_lat = lat;
    }
    if let Some(i) = edit {
        // Seed the persistent draft the popup edits (immediate-mode TextEdit).
        app.state.pending_marker_label = app
            .state
            .markers
            .get(i)
            .map(|m| m.label.clone())
            .unwrap_or_default();
        app.state.pending_marker = Some(i);
    }
    if let Some(i) = del {
        if i < app.state.markers.len() {
            app.state.markers.remove(i);
            match app.state.pending_marker {
                Some(p) if p == i => {
                    app.state.pending_marker = None;
                    app.state.pending_marker_label.clear();
                }
                Some(p) if p > i => {
                    app.state.pending_marker = Some(p - 1);
                }
                _ => {}
            }
        }
        app.state.persist_markers();
    }

    // App-level settings follow the map controls in the same slide-out.
    ui.add_space(12.0);
    ui.separator();
    settings_body(ui, app);
}

/// App-level settings: live per-section cache usage and one clear button per
/// section (each gated behind [`confirm_clear_dialog`]).
fn settings_body(ui: &mut egui::Ui, app: &mut StormApp) {
    {
        ui.label(egui::RichText::new("AI").strong());
        ui.add_space(4.0);
        if ui
            .button("AI meteorologist…")
            .on_hover_text("Configure the endpoint, model and API key for the brief")
            .clicked()
        {
            app.state.ai_settings_open = true;
            app.state.archive_popup_open = false;
            app.state.sidebar_pinned = false;
            app.state.sidebar_dismissed = true;
        }
        let anthropic = app
            .state
            .ai_base_url
            .to_ascii_lowercase()
            .contains("anthropic.com");
        ui.label(
            egui::RichText::new(if anthropic {
                "Claude · claude-sonnet-5-5 by default"
            } else {
                "OpenCode Go · deepseek-v4.1-flash by default"
            })
            .weak()
            .small(),
        );

        {
            ui.separator();
            ui.label(egui::RichText::new("Synoptic (Mesowest)").strong());
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Broad-coverage station network: NWS ASOS/AWOS + state \
                     mesonets + personal weather stations, behind one free token.",
                )
                .weak()
                .small(),
            );
            if ui
                .button("Synoptic settings…")
                .on_hover_text("Enter the Synoptic API token")
                .clicked()
            {
                app.state.synoptic_settings_open = true;
                app.state.ambient_settings_open = false;
                app.state.archive_popup_open = false;
                app.state.ai_settings_open = false;
                app.state.sidebar_pinned = false;
                app.state.sidebar_dismissed = true;
            }
            if app.state.synoptic_pending {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading…");
                });
            } else if let Some(e) = &app.state.synoptic_error {
                ui.label(
                    egui::RichText::new(format!("error: {e}"))
                        .small()
                        .color(egui::Color32::from_rgb(255, 120, 120)),
                );
            } else if !app.state.synoptic_stations.is_empty() {
                ui.label(
                    egui::RichText::new(format!(
                        "{} station{} loaded",
                        app.state.synoptic_stations.len(),
                        if app.state.synoptic_stations.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ))
                    .weak()
                    .small(),
                );
            } else if app.state.synoptic_token.is_empty() {
                ui.label(egui::RichText::new("No token set").weak().small());
            }
        }
        {
            ui.separator();
            ui.label(egui::RichText::new("My Ambient Weather station").strong());
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Your own personal weather station, shown as a green \
                     thermometer next to the Synoptic network.",
                )
                .weak()
                .small(),
            );
            if ui
                .button("Ambient station settings…")
                .on_hover_text("Enter your Ambient Weather API + application keys")
                .clicked()
            {
                app.state.ambient_settings_open = true;
                app.state.synoptic_settings_open = false;
                app.state.archive_popup_open = false;
                app.state.ai_settings_open = false;
                app.state.sidebar_pinned = false;
                app.state.sidebar_dismissed = true;
            }
            if app.state.ambient_pending {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading…");
                });
            } else if let Some(e) = &app.state.ambient_error {
                ui.label(
                    egui::RichText::new(format!("error: {e}"))
                        .small()
                        .color(egui::Color32::from_rgb(255, 120, 120)),
                );
            } else if !app.state.ambient_stations.is_empty() {
                ui.label(
                    egui::RichText::new(format!(
                        "{} station{} loaded",
                        app.state.ambient_stations.len(),
                        if app.state.ambient_stations.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    ))
                    .weak()
                    .small(),
                );
            } else if app.state.ambient_api_key.is_empty() || app.state.ambient_app_key.is_empty() {
                ui.label(egui::RichText::new("No keys set").weak().small());
            }
        }
        {
            ui.separator();
            ui.label(egui::RichText::new("Local Weather Stations").strong());
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Show NWS/mesonet/PWS stations and METARs on the map.")
                    .weak()
                    .small(),
            );
            let mut synoptic = app.state.show_synoptic;
            if ui
                .checkbox(&mut synoptic, "Show weather stations on map")
                .on_hover_text("Synoptic network: NWS/mesonet/PWS stations (thermometer badges)")
                .changed()
            {
                app.state.show_synoptic = synoptic;
                app.state.persist_synoptic();
                if synoptic {
                    app.fetch_synoptic_now();
                }
            }
            let mut metar = app.state.show_metar;
            if ui
                .checkbox(&mut metar, "METAR airport observations")
                .on_hover_text(
                    "Free aviationweather.gov METARs inside the radar window. \
                     Merged into the same station layer as Synoptic.",
                )
                .changed()
            {
                app.state.show_metar = metar;
                if metar {
                    app.fetch_metar_now();
                }
            }
            if app.state.show_metar {
                let status = if app.state.metar_pending {
                    "fetching METARs…".to_string()
                } else if let Some(err) = &app.state.metar_error {
                    format!("METAR: {err}")
                } else {
                    let n = app
                        .state
                        .synoptic_stations
                        .iter()
                        .filter(|s| s.source == radar_data::synoptic::StationSource::Metar)
                        .count();
                    format!("{n} METAR stations · 10 min refresh")
                };
                ui.label(egui::RichText::new(status).small().weak());
            }
        }
        {
            ui.separator();
            ui.label(egui::RichText::new("Storm features").strong());
            ui.add_space(4.0);
            ui.checkbox(&mut app.state.show_rotation, "Rotation / TVS signatures")
                .on_hover_text(
                    "Mark low-level inbound/outbound velocity couplets. Experimental; \
                     each mark is a single-radar, single-scan detection.",
                );
            ui.checkbox(&mut app.state.show_hail_cores, "Hail cores / swath (MEHS)")
                .on_hover_text(
                    "Mark hail cores from the maximum estimated hail size product and \
                     accumulate their positions across the loaded loop.",
                );
        }
        {
            ui.separator();
            ui.label(egui::RichText::new("QC / calibration (REF)").strong());
            ui.add_space(4.0);
            ui.checkbox(&mut app.state.qc_clutter, "Clutter filter (CC)")
                .on_hover_text(
                    "Mask low-CC gates in weak echo. Targets ground clutter and biological \
                     returns; strong hail/debris is left alone.",
                );
            ui.checkbox(
                &mut app.state.qc_attenuation,
                "Attenuation correction (KDP)",
            )
            .on_hover_text(
                "Apply a small KDP-based path correction to reflectivity behind heavy \
                     rain. Display-level only.",
            );
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label("Reflectivity bias");
                let mut bias = app.state.qc_bias_db;
                if ui
                    .add(
                        egui::Slider::new(&mut bias, -5.0..=5.0)
                            .step_by(0.5)
                            .suffix(" dB")
                            .clamping(egui::SliderClamping::Always),
                    )
                    .changed()
                {
                    app.state.qc_bias_db = bias;
                }
            })
            .response
            .on_hover_text(
                "Manual display bias applied to the REF raster. Raw values and the probe \
                 are unchanged. Useful for quick comparisons.",
            );
        }
        {
            ui.separator();
            ui.label(egui::RichText::new("Voice alerts").strong());
            ui.add_space(4.0);
            let mut changed = false;
            let mut enabled = app.state.voice_alerts;
            if ui
                .checkbox(&mut enabled, "Read new alerts aloud")
                .on_hover_text(
                    "Only alerts within 50 miles of the GPS fix or a manual \
                     marker are read. Zone-only alerts have no polygon to \
                     measure, so they are not spoken.",
                )
                .changed()
            {
                app.state.voice_alerts = enabled;
                changed = true;
            }
            ui.add_enabled_ui(app.state.voice_alerts, |ui| {
                ui.indent("voice-alert-families", |ui| {
                    let mut tornado = app.state.voice_tornado;
                    if ui
                        .checkbox(&mut tornado, "Tornado warnings")
                        .on_hover_text("Tornado warnings; tornado watches use the Watches switch")
                        .changed()
                    {
                        app.state.voice_tornado = tornado;
                        changed = true;
                    }
                    let mut severe = app.state.voice_severe_thunderstorm;
                    if ui
                        .checkbox(&mut severe, "Severe thunderstorm warnings")
                        .on_hover_text(
                            "Severe thunderstorm warnings; watches use the Watches switch",
                        )
                        .changed()
                    {
                        app.state.voice_severe_thunderstorm = severe;
                        changed = true;
                    }
                    let mut watches = app.state.voice_watches;
                    if ui
                        .checkbox(&mut watches, "Watches")
                        .on_hover_text(
                            "Tornado, severe thunderstorm, flash flood and other watches",
                        )
                        .changed()
                    {
                        app.state.voice_watches = watches;
                        changed = true;
                    }
                    let mut other = app.state.voice_other_warnings;
                    if ui
                        .checkbox(&mut other, "Other warnings")
                        .on_hover_text("Flash flood, winter storm, extreme wind and other warnings")
                        .changed()
                    {
                        app.state.voice_other_warnings = other;
                        changed = true;
                    }
                });
            });
            if changed {
                app.state.persist_voice_alerts();
            }

            #[cfg(target_os = "android")]
            {
                ui.add_space(6.0);
                let mut storm = app.state.storm_watch_enabled;
                if ui
                    .checkbox(&mut storm, "Storm Watch in the background")
                    .on_hover_text(
                        "Keeps a persistent notification and speaks new warnings while \
                         Stormscope is closed. Uses the last GPS fix and restarts after a \
                         reboot. Android may ask to exempt Stormscope from battery \
                         optimization so it is not stopped in the background.",
                    )
                    .changed()
                {
                    app.state.storm_watch_enabled = storm;
                    app.state.storm_watch_polled_at = ui.input(|input| input.time);
                    crate::android_storm_watch::set_enabled(storm);
                }
                ui.label(
                    egui::RichText::new(
                        "Persistent notification; new alerts within 50 miles of the last GPS fix. \
                         While backgrounded, live radar downloads only while a watch or warning \
                         covers your GPS fix or a map marker. Restarts after reboot; allow the \
                         battery-optimization prompt so Android does not stop alerts.",
                    )
                    .weak()
                    .small(),
                );
            }

            #[cfg(not(target_os = "android"))]
            {
                let voices = crate::voice::voices();
                if voices.is_empty() {
                    ui.label(
                        egui::RichText::new(
                            "Piper neural voice not found; using the system voice.",
                        )
                        .weak()
                        .small(),
                    );
                } else {
                    ui.add_space(4.0);
                    let selected = app
                        .state
                        .voice_model
                        .as_deref()
                        .and_then(|id| voices.iter().find(|voice| voice.id == id))
                        .or_else(|| crate::voice::default_voice());
                    let selected_label = selected
                        .map(|voice| voice.label.as_str())
                        .unwrap_or("System voice");
                    if voices.len() == 1 {
                        // The Windows bundle has exactly one voice; a label is
                        // enough (and avoids a combo box in the slide-out).
                        ui.label(format!("Voice: {selected_label}"));
                    } else {
                        ui.label("Voice");
                        egui::ComboBox::from_id_salt("voice-model")
                            .selected_text(selected_label)
                            .show_ui(ui, |ui| {
                                for voice in voices {
                                    let is_selected = selected
                                        .map(|selected| selected.id == voice.id)
                                        .unwrap_or(false);
                                    if ui.selectable_label(is_selected, &voice.label).clicked() {
                                        app.state.voice_model = Some(voice.id.clone());
                                        crate::voice::set_voice(Some(voice.id.clone()));
                                        app.state.persist_voice_alerts();
                                    }
                                }
                            });
                    }
                    ui.label(
                        egui::RichText::new(
                            "Piper neural voice; lessac high is the female default.",
                        )
                        .weak()
                        .small(),
                    );
                }
            }

            if app.state.markers.is_empty() && app.state.gps_fix.is_none() {
                ui.label(
                    egui::RichText::new(
                        "Add a map marker (or get a GPS fix on Android) to enable spoken alerts.",
                    )
                    .weak()
                    .small(),
                );
            }
            if ui
                .button("Test voice")
                .on_hover_text("Speak a short test phrase with the selected voice")
                .clicked()
            {
                crate::voice::announce("Stormscope voice alerts are working.");
            }
            let engine_note = if cfg!(target_os = "android") {
                "Android system text-to-speech."
            } else {
                "Piper neural voices, or the system voice if Piper is unavailable."
            };
            ui.label(egui::RichText::new(engine_note).weak().small());
        }
    }
    ui.separator();
    ui.label(egui::RichText::new("Disk cache").strong());
    ui.add_space(4.0);
    cache_row(
        ui,
        "Radar data",
        "Downloaded radar volumes",
        app.state.cache_radar_bytes,
        crate::app::ClearTarget::Radar,
        app,
    );
    ui.separator();
    cache_row(
        ui,
        "Map data",
        "Cached basemap tiles",
        app.state.cache_tile_bytes,
        crate::app::ClearTarget::Tiles,
        app,
    );
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new("cap 10 GB across both — oldest evicted first")
            .weak()
            .small(),
    );
    ui.separator();
    ui.add_space(8.0);
    ui.label(egui::RichText::new("Archive").strong());
    ui.add_space(4.0);
    if ui
        .button("Browse archive…")
        .on_hover_text(
            "Browse the past: pick a day and a time of day, page through \
             the day's scans, and loop them",
        )
        .clicked()
    {
        // Settings is a drawer, not a stack: open the requested window and
        // close the drawer so the map/window is visible.
        app.state.archive_popup_open = true;
        app.state.ai_settings_open = false;
        app.state.sidebar_pinned = false;
        app.state.sidebar_dismissed = true;
    }
    ui.add_space(8.0);
    ui.separator();
    ui.label(
        egui::RichText::new("Map tiles © OpenStreetMap contributors")
            .weak()
            .small(),
    );
    ui.add_space(10.0);
    ui.separator();
    ui.label(egui::RichText::new("Radar display").strong());
    let mut sweep_animate = app.state.radar_sweep_animation;
    if ui
        .checkbox(&mut sweep_animate, "Radar sweep animation")
        .on_hover_text(
            "Show the rotating antenna sweep around the selected live radar \
             site. Turning this off leaves the site marker static and stops \
             its continuous high-frame-rate repaint.",
        )
        .changed()
    {
        app.state.radar_sweep_animation = sweep_animate;
        app.state.persist_pane_defaults();
    }
    ui.add_space(8.0);
    ui.separator();
    ui.label(egui::RichText::new("UI scale").strong());
    let mut ui_scale = crate::state::sanitize_ui_scale(app.state.ui_scale);
    if ui
        .add(
            egui::Slider::new(
                &mut ui_scale,
                crate::state::UI_SCALE_MIN..=crate::state::UI_SCALE_MAX,
            )
            .step_by(crate::state::UI_SCALE_STEP as f64)
            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
        )
        .on_hover_text(
            "Scales the buttons, map chips and bottom timeline bar. Saved automatically.",
        )
        .changed()
    {
        app.state.ui_scale = crate::state::sanitize_ui_scale(ui_scale);
        app.state.persist_pane_defaults();
    }
    ui.label(
        egui::RichText::new("buttons, chips and bottom bar")
            .weak()
            .small(),
    );
}

/// The Archive popup (opened from Settings): day + time-of-day pickers, the
/// load actions, paging, and real feedback — the times of what is loaded and
/// where the window sits in the day, instead of bare "earlier/later".
fn archive_window(ctx: &egui::Context, app: &mut StormApp, area: egui::Rect) {
    if !app.state.archive_popup_open {
        return;
    }
    // Feedback stays fresh while a load streams in.
    ctx.request_repaint_after(std::time::Duration::from_millis(400));
    let scale = app.sidebar_scale.max(0.5);
    let fill = cfg!(target_os = "android");
    let size = popup_size(ctx, scale, 560.0, 520.0);
    let mut open = app.state.archive_popup_open;

    #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
    let mut window = egui::Window::new("Archive")
        .id(egui::Id::new("stormscope.archive"))
        .default_pos(centered_popup_pos(ctx, size));
    #[cfg(target_os = "android")]
    {
        window = window.title_bar(false);
    }
    let window = if fill {
        let inset = area.shrink2(egui::vec2(4.0, 8.0));
        window
            .fixed_rect(inset)
            .movable(false)
            .resizable(false)
            .constrain_to(inset)
    } else {
        window.fixed_size(size).resizable(false)
    };
    let window = window.open(&mut open);
    #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
    let mut close_requested = false;
    window.show(ctx, |ui| {
        #[cfg(target_os = "android")]
        {
            close_requested |= phone_header(ui, "Archive");
        }
        apply_text_scale(ui, scale);
        // Mode.
        ui.horizontal(|ui| {
            let mut live = app.state.mode == Mode::Live;
            if ui.selectable_value(&mut live, true, "Live").changed() && live {
                app.snap_to_live();
            }
            let mut arch = app.state.mode == Mode::Archive;
            if ui.selectable_value(&mut arch, true, "Archive").changed() && arch {
                app.state.mode = Mode::Archive;
            }
        });
        ui.add_space(6.0);

        // Day (the same shared archive day as the alerts Archive tab).
        ui.label("Day (local)");
        ui.horizontal(|ui| {
            if ui.button("◀").clicked() {
                app.state.archive_date = app
                    .state
                    .archive_date
                    .pred_opt()
                    .unwrap_or(app.state.archive_date);
            }
            // Clickable date: calendar picking, like the alerts tab.
            let today = chrono::Utc::now()
                .with_timezone(crate::timefmt::central())
                .date_naive();
            let mut picked = jiff_from_naive(app.state.archive_date);
            ui.add(egui_extras::DatePickerButton::new(&mut picked))
                .on_hover_text("Pick a day from the calendar");
            if let Some(picked) = naive_from_jiff(picked) {
                if picked != app.state.archive_date {
                    app.state.archive_date = picked.min(today);
                }
            }
            if ui.button("▶").clicked() {
                if app.state.archive_date < today {
                    app.state.archive_date = app
                        .state
                        .archive_date
                        .succ_opt()
                        .unwrap_or(app.state.archive_date);
                }
            }
        });

        // Time of day.
        ui.add_space(4.0);
        ui.label("Time of day (local)");
        ui.add(
            egui::Slider::new(&mut app.state.archive_minute, 0..=1435)
                .step_by(5.0)
                .custom_formatter(|v, _| format!("{:02}:{:02}", (v as u32) / 60, (v as u32) % 60)),
        );
        ui.horizontal(|ui| {
            if ui
                .button("Load at time")
                .on_hover_text("Load the scans around this time")
                .clicked()
            {
                app.state.mode = Mode::Archive;
                let _ = app.tx.send(crate::app::DataCmd::LoadArchiveDate(
                    app.state.site_id.clone(),
                    app.state.archive_date,
                    Some(app.state.archive_minute),
                ));
            }
            if ui
                .button("Newest first")
                .on_hover_text("Load the newest scans of that day")
                .clicked()
            {
                app.state.mode = Mode::Archive;
                let _ = app.tx.send(crate::app::DataCmd::LoadArchiveDate(
                    app.state.site_id.clone(),
                    app.state.archive_date,
                    None,
                ));
            }
        });
        if ui
            .button("⟳ Loop recent scans")
            .on_hover_text("Load the newest scans into the loop (memory-capped)")
            .clicked()
        {
            app.state.mode = Mode::Archive;
            let _ = app
                .tx
                .send(crate::app::DataCmd::LoadLastHour(app.state.site_id.clone()));
        }

        // Feedback.
        ui.add_space(6.0);
        ui.separator();
        ui.label(egui::RichText::new(&app.state.status_text).weak().small());
        if let (Some(first), Some(last)) = (app.state.ring.front(), app.state.ring.back()) {
            let tz = crate::timefmt::central();
            ui.label(format!(
                "loaded {} scans · {} → {} (local time)",
                app.state.ring.len(),
                first.volume_start.with_timezone(tz).format("%H:%M"),
                last.volume_start.with_timezone(tz).format("%H:%M"),
            ));
        }
        if app.state.archive_total > 0 {
            let window_len = app.state.archive_len.max(1);
            let windows = app.state.archive_total.div_ceil(window_len);
            let window_no = app.state.archive_start / window_len + 1;
            let first = app.state.archive_start + 1;
            let last = app.state.archive_start + app.state.archive_len;
            ui.horizontal(|ui| {
                // `archive_start == 0` is the newest window of the day; higher
                // indices move earlier in time.
                let has_earlier = last < app.state.archive_total;
                let has_later = app.state.archive_start > 0;
                if ui
                    .add_enabled(has_earlier, egui::Button::new("◀ earlier"))
                    .clicked()
                {
                    let _ = app.tx.send(crate::app::DataCmd::ArchiveWindowShift(-1));
                }
                if ui
                    .add_enabled(has_later, egui::Button::new("later ▶"))
                    .clicked()
                {
                    let _ = app.tx.send(crate::app::DataCmd::ArchiveWindowShift(1));
                }
            });
            ui.label(
                egui::RichText::new(format!(
                    "window {window_no} of {windows} · scans {first}–{last} of {} (newest first)",
                    app.state.archive_total
                ))
                .weak()
                .small(),
            );
        }
    });
    if close_requested {
        open = false;
    }
    app.state.archive_popup_open = open;
}

/// Confirm the explicit "Last 2hr" download before it starts.
fn last_two_hours_confirm(ctx: &egui::Context, app: &mut StormApp) {
    if !app.state.confirm_last_two_hours {
        return;
    }
    let mut accepted = false;
    let mut dismissed = false;
    let res = egui::containers::Modal::new(egui::Id::new("stormscope.confirm-last-2hr"))
        .backdrop_color(egui::Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            ui.set_max_width(440.0);
            ui.heading("Download the recent loop?");
            ui.add_space(6.0);
            ui.label(
                "This downloads the newest radar scans for every pane and loops \
                 them. The loop keeps only a few scans resident so RAM stays \
                 bounded, and downloading uses mobile data.",
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    dismissed = true;
                }
                if ui.add(egui::Button::new("Download")).clicked() {
                    accepted = true;
                }
            });
        });
    if res.should_close() {
        dismissed = true;
    }
    if accepted {
        // Anchor every pane's window to the same newest scan, not each
        // pane's own newest (sites finish scans at different minutes), so the
        // scrubbed timestamps line up as closely as the archive allows.
        let anchor = app.state.newest_start();
        let _ = app.tx.send(crate::app::DataCmd::LoadLastTwoHours(
            app.state.site_id.clone(),
            anchor,
        ));
        for pane in app.pane_apps.iter_mut().flatten() {
            let _ = pane.tx.send(crate::app::DataCmd::LoadLastTwoHours(
                pane.state.site_id.clone(),
                anchor,
            ));
        }
        dismissed = true;
    }
    if dismissed {
        app.state.confirm_last_two_hours = false;
    }
}

/// Android: centred modal offering a newer release and running the whole
/// update (download + system installer) from one button.
#[cfg(any(target_os = "android", windows, target_os = "linux"))]
pub fn update_dialog(ctx: &egui::Context, app: &mut StormApp) {
    if !app.state.update_dialog_open {
        return;
    }
    let Some(info) = app.state.update_available.clone() else {
        app.state.update_dialog_open = false;
        return;
    };
    let current = crate::display_version();
    let response = egui::Modal::new(egui::Id::new("stormscope.update"))
        .backdrop_color(egui::Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.heading("Update available");
            ui.label(format!(
                "Stormscope {} is available (you have {}).",
                info.version, current
            ));
            if !info.notes.is_empty() {
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .show(ui, |ui| {
                        ui.label(info.notes.clone());
                    });
            }
            if let Some(status) = &app.state.update_status {
                ui.add_space(6.0);
                ui.label(egui::RichText::new(status).small().weak());
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if app.state.update_download_pending {
                    ui.spinner();
                    ui.label("Downloading update…");
                } else if let Some(path) = app.state.update_downloaded.clone() {
                    let install =
                        ui.add(egui::Button::new("Install").min_size(egui::vec2(120.0, 44.0)));
                    if install.clicked() {
                        app.try_install_update(path);
                    }
                    let later =
                        ui.add(egui::Button::new("Later").min_size(egui::vec2(120.0, 44.0)));
                    if later.clicked() {
                        app.state.update_dialog_open = false;
                    }
                } else {
                    let update =
                        ui.add(egui::Button::new("Update").min_size(egui::vec2(120.0, 44.0)));
                    if update.clicked() {
                        app.state.update_download_pending = true;
                        app.state.update_status =
                            Some(format!("Downloading Stormscope {}…", info.version));
                        let asset_suffix = if cfg!(windows) {
                            "-windows-x86_64-setup.exe"
                        } else if cfg!(target_os = "linux") {
                            "-linux-x86_64.AppImage"
                        } else {
                            "-android.apk"
                        };
                        let _ = app.tx.send(crate::app::DataCmd::DownloadUpdate {
                            url: info.asset_url.clone(),
                            version: info.version.clone(),
                            asset_suffix: asset_suffix.into(),
                        });
                    }
                    let later =
                        ui.add(egui::Button::new("Later").min_size(egui::vec2(120.0, 44.0)));
                    if later.clicked() {
                        app.state.update_dialog_open = false;
                    }
                }
            });
        });
    // The backdrop swallows input; if the user clicks outside we keep the
    // modal open so the choice is explicit.
    let _ = response;
}

/// The 2D warning-polygon fill slider, in the map's Controls window (the 3D
/// pane has its own in 3D controls). 0% leaves the outlines and hides the wash
/// entirely.
pub(super) fn warning_fill_slider(ui: &mut egui::Ui, app: &mut StormApp) -> egui::Rect {
    let mut rect = egui::Rect::NOTHING;
    ui.horizontal(|ui| {
        ui.label("Warning polygon fill");
        let response = ui.add_sized(
            [120.0, 18.0],
            egui::Slider::new(&mut app.state.alerts_fill, 0.0..=1.0)
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
        );
        rect = response.rect;
        response.on_hover_text(
            "Warning polygons (storm-based warnings only) are filled at rest \
             and clear to the outline while the pointer is on them, so the \
             radar is visible where you inspect it. This scales the resting \
             fill (0% = outlines only, 100% = 95%). Watches and advisories \
             use the Watch/advisory fill slider above. Scroll over the slider \
             to adjust it.",
        );
    });
    rect
}

/// One cache section: label, live size, and its "Clear …" button.
fn cache_row(
    ui: &mut egui::Ui,
    label: &str,
    hint: &str,
    bytes: Option<u64>,
    target: crate::app::ClearTarget,
    app: &mut StormApp,
) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.label(egui::RichText::new(hint).weak().small());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(bytes.map(human_bytes).unwrap_or_else(|| "…".into()))
                    .monospace(),
            );
        });
    });
    let (verb, hover) = match target {
        crate::app::ClearTarget::Radar => (
            "Clear radar data",
            "Delete every downloaded radar volume from disk",
        ),
        crate::app::ClearTarget::Tiles => (
            "Clear map data",
            "Delete every cached basemap tile from disk and memory",
        ),
    };
    if ui.button(verb).on_hover_text(hover).clicked() {
        app.confirm_clear = Some(target);
        ui.close(); // dismiss the menu so the dialog stands alone
    }
}

/// Modal "are you sure?" for the Settings clear buttons. Shows only while
/// `app.confirm_clear` is set; the accepted branch sends the matching
/// command (deletion runs off-thread in the coordinator) and, for map data,
/// also drops the UI's in-memory tile textures.
fn confirm_clear_dialog(ctx: &egui::Context, app: &mut StormApp) {
    let Some(target) = app.confirm_clear else {
        return;
    };
    let (title, body, verb, cmd) = match target {
        crate::app::ClearTarget::Radar => (
            "Clear radar data?",
            "Delete every downloaded radar volume from disk.\n\n\
             Scans already on screen stay until you reload or switch \
             station; future scans re-download on demand.",
            "Clear radar data",
            crate::app::DataCmd::ClearRadar,
        ),
        crate::app::ClearTarget::Tiles => (
            "Clear map data?",
            "Delete every cached basemap tile from disk and from memory.\n\n\
             The map re-downloads tiles as you pan and zoom.",
            "Clear map data",
            crate::app::DataCmd::ClearTiles,
        ),
    };

    let mut accepted = false;
    let mut dismissed = false;
    let res =
        egui::containers::Modal::new(egui::Id::new("stormscope.confirm-clear")).show(ctx, |ui| {
            ui.set_min_width(360.0);
            ui.heading(title);
            ui.add_space(8.0);
            ui.label(body);
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    dismissed = true;
                }
                if ui
                    .add(egui::Button::new(verb).fill(egui::Color32::from_rgb(150, 52, 52)))
                    .clicked()
                {
                    accepted = true;
                }
            });
        });
    if res.should_close() {
        // Backdrop click or Esc.
        dismissed = true;
    }

    if accepted {
        let _ = app.tx.send(cmd);
        if matches!(target, crate::app::ClearTarget::Tiles) {
            app.tiles.clear_in_memory();
        }
        dismissed = true;
    }
    if dismissed {
        app.confirm_clear = None;
    }
}

/// Scaled popup size, clamped so a popup always fits on screen with room to
/// spare: without the clamp a content-driven window can grow taller than the
/// display, which is how the outlook popup ended up hanging off the bottom.
/// Where a popup of `size` should be placed when it first opens: centered on
/// the screen, positioned by its top-left corner.
pub(super) fn centered_popup_pos(ctx: &egui::Context, size: egui::Vec2) -> egui::Pos2 {
    ctx.content_rect().center() - size * 0.5
}

pub(super) fn popup_max_height(ctx: &egui::Context, scale: f32) -> f32 {
    (ctx.content_rect().height() - 90.0 * scale).max(240.0)
}

pub(super) fn popup_size(ctx: &egui::Context, scale: f32, w: f32, h: f32) -> egui::Vec2 {
    let screen = ctx.content_rect().size();
    egui::vec2(
        (w * scale).min(screen.x - 40.0 * scale),
        (h * scale).min(screen.y - 90.0 * scale),
    )
}

/// Fill whatever vertical space a popup's content did not use, so the window
/// stays exactly as tall as what it draws.
///
/// This is what keeps border-dragging sane. egui lays a resizable window's
/// content out inside the size it was offered, but the resize drag takes its
/// base rect from the *window* rectangle while treating it as a content size:
/// if the content ends short of the window — a scroll area capped below the
/// space it was handed, a footer that does not use the rest — the two
/// disagree, and the first frame of a border drag yanks the border up by
/// exactly that gap, leaving the pointer grabbing thin air. Measured with a
/// probe driving synthetic input: a 50 px shortfall produced a 50 px jump, and
/// padding the leftover removes it (the border then tracks the pointer 1:1).
pub(super) fn fill_popup_height(ui: &mut egui::Ui) {
    let rest = ui.available_height();
    if rest > 0.0 {
        ui.add_space(rest);
    }
}

/// SPC forecaster discussion popup, opened by clicking an outlook outline on
/// the map (or its category in the legend): the clicked risk level's meaning
/// plus the full text of that day's outlook.
fn outlook_detail_window(ctx: &egui::Context, app: &mut StormApp, area: egui::Rect) {
    if !app.state.outlook_detail_open {
        return;
    }
    let day = app.state.outlook_day;
    // The popup follows the selected day: fetch its text if we do not have it.
    if app.state.outlook_discussion.as_ref().map(|(d, _)| *d) != Some(day)
        && app.state.outlook_discussion_requested != Some(day)
    {
        app.state.outlook_discussion_requested = Some(day);
        let _ = app.tx.send(crate::app::DataCmd::LoadOutlookDiscussion(day));
    }

    let fill = cfg!(target_os = "android");
    let scale = big_text_scale(app);
    let screen = ctx.content_rect().size();
    let size = popup_size(ctx, scale, 640.0, 560.0);
    let max_h = popup_max_height(ctx, scale);
    let min_size = egui::vec2(
        (460.0 * scale).min((screen.x - 24.0).max(220.0)),
        (220.0 * scale).min((screen.y - 90.0).max(160.0)),
    );
    let mut open = true;
    let mut window = egui::Window::new(format!("SPC Day {day} outlook"))
        .id(app.window_id("stormscope.outlook.detail"))
        // Centered *by its top-left corner*, not by a pivot: egui's pivot
        // is for anchored areas, and with a center pivot every size change
        // also shifts the stored position — which fights the resize drag.
        .default_pos(centered_popup_pos(ctx, size))
        .max_width((screen.x - 16.0).max(200.0))
        .min_size(min_size);
    #[cfg(target_os = "android")]
    if fill {
        window = window.title_bar(false);
    }
    window = if fill {
        // Same phone treatment as AI, forecast and totals: fill the map
        // pane, painted header, no drag/resize — with the small inset so the
        // header isn't flush with (and cut by) the pane's top edge.
        let inset = area.shrink2(egui::vec2(4.0, 8.0));
        window
            .fixed_rect(inset)
            .movable(false)
            .resizable(false)
            .constrain_to(inset)
    } else {
        window.default_size(size).max_height(max_h).resizable(true)
    };
    let window = window.open(&mut open);
    #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
    let mut close_requested = false;
    window.show(ctx, |ui| {
        #[cfg(target_os = "android")]
        if fill {
            close_requested |= phone_header(ui, &format!("SPC Day {day} outlook"));
        }
        apply_text_scale(ui, scale);
        // The risk level that was clicked, as a summary card.
        if let (Some(dn), Some(o)) = (app.state.outlook_detail_dn, app.state.outlook.as_ref()) {
            ui.label(
                egui::RichText::new("What this level means")
                    .strong()
                    .small(),
            );
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    if let Some(f) = o.features.iter().find(|f| f.dn == dn) {
                        let (heading, desc) = if o.ty.is_probability() {
                            if f.label.trim().parse::<f64>().is_ok() {
                                let pct = f.probability_text();
                                (
                                    format!("{pct} {} Probability", o.ty.label()),
                                    format!(
                                        "{pct} chance of {} within 25 miles of a point.",
                                        o.ty.noun()
                                    ),
                                )
                            } else {
                                let title = if f.name.is_empty() {
                                    f.label.clone()
                                } else {
                                    f.name.clone()
                                };
                                (
                                    format!("{} — {title}", o.ty.label()),
                                    format!(
                                        "Significant {} threat area within 25 miles of a point.",
                                        o.ty.noun()
                                    ),
                                )
                            }
                        } else {
                            (f.headline(), f.description().to_string())
                        };
                        ui.horizontal_wrapped(|ui| {
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(12.0 * scale, 12.0 * scale),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                rect,
                                2.0,
                                egui::Color32::from_rgb(f.stroke[0], f.stroke[1], f.stroke[2]),
                            );
                            ui.heading(heading);
                        });
                        ui.label(egui::RichText::new(desc));
                    }
                    let mut meta = vec![if o.ty.is_probability() {
                        format!("SPC Day {day} {} Outlook", o.ty.label())
                    } else {
                        format!("SPC Day {day} Convective Outlook")
                    }];
                    if !o.forecaster.is_empty() {
                        meta.push(o.forecaster.clone());
                    }
                    if let Some(issue) = o.issue {
                        meta.push(format!("issued {}", crate::timefmt::fmt_central(&issue)));
                    }
                    if let Some(expire) = o.expire {
                        meta.push(format!(
                            "valid until {}",
                            crate::timefmt::fmt_central(&expire)
                        ));
                    }
                    ui.label(egui::RichText::new(meta.join(" · ")).weak().small());
                });
        }

        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("Forecaster discussion")
                .strong()
                .small(),
        );
        // Height budget: the window keeps the size it opened with instead
        // of growing to fit the whole text.
        // Grows with the window: dragging the popup taller reveals more
        // of the discussion instead of leaving dead space.
        let text_height = (ui.available_height() - 60.0 * scale).max(140.0);

        match app.state.outlook_discussion.as_ref() {
            Some((d, text)) if *d == day => {
                egui::Frame::NONE
                    .fill(ui.visuals().extreme_bg_color)
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        // The SPC product is pre-formatted for a fixed
                        // column width, so it is *not* re-wrapped: a
                        // wrapped galley of the whole discussion would be
                        // re-laid-out on every resize frame (visible
                        // jitter while dragging the window edge) and the
                        // widest lines would shift as the window changes.
                        // Both scrollbars are always reserved so growing
                        // or shrinking the window cannot make a bar
                        // appear and disappear, which oscillates the
                        // layout.
                        egui::ScrollArea::both()
                            .max_height(text_height)
                            .auto_shrink([false, false])
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                            )
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(text).monospace().size(12.0 * scale),
                                    )
                                    .wrap_mode(egui::TextWrapMode::Extend),
                                );
                            });
                    });
            }
            _ => {
                ui.allocate_ui(egui::vec2(ui.available_width(), text_height), |ui| {
                    ui.label(egui::RichText::new("Loading the forecaster discussion…").weak());
                });
            }
        }
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            if ui
                .button("Reload text")
                .on_hover_text("Refetch the discussion from spc.noaa.gov")
                .clicked()
            {
                app.state.outlook_discussion = None;
                app.state.outlook_discussion_requested = Some(day);
                let _ = app.tx.send(crate::app::DataCmd::LoadOutlookDiscussion(day));
            }
            ui.label(
                egui::RichText::new("source: spc.noaa.gov (public domain)")
                    .weak()
                    .small(),
            );
        });
        if !fill {
            fill_popup_height(ui);
        }
    });

    app.state.outlook_detail_open = open && !close_requested;
}

/// WPC WSSI impact detail popup, using the same card/phone layout as the SPC
/// outlook popup. Clicking a winter impact outline opens it.
fn wpc_detail_window(ctx: &egui::Context, app: &mut StormApp, area: egui::Rect) {
    let Some((layer_index, feature_index)) = app.state.wpc_detail else {
        return;
    };
    let Some((component, period, issue, valid, impact)) =
        app.state.wpc_layers.get(layer_index).and_then(|layer| {
            layer.features.get(feature_index).map(|feature| {
                (
                    layer.component,
                    layer.period,
                    layer.issue.clone(),
                    layer.valid.clone(),
                    feature.impact,
                )
            })
        })
    else {
        app.state.wpc_detail = None;
        return;
    };

    let fill = cfg!(target_os = "android");
    let scale = big_text_scale(app);
    let screen = ctx.content_rect().size();
    let size = popup_size(ctx, scale, 560.0, 430.0);
    let max_h = popup_max_height(ctx, scale);
    let min_size = egui::vec2(
        (420.0 * scale).min((screen.x - 24.0).max(220.0)),
        (220.0 * scale).min((screen.y - 90.0).max(160.0)),
    );
    let mut open = true;
    let mut window = egui::Window::new("WPC winter outlook")
        .id(app.window_id("stormscope.wpc.detail"))
        .default_pos(centered_popup_pos(ctx, size))
        .max_width((screen.x - 16.0).max(200.0))
        .min_size(min_size);
    #[cfg(target_os = "android")]
    if fill {
        window = window.title_bar(false);
    }
    window = if fill {
        let inset = area.shrink2(egui::vec2(4.0, 8.0));
        window
            .fixed_rect(inset)
            .movable(false)
            .resizable(false)
            .constrain_to(inset)
    } else {
        window.default_size(size).max_height(max_h).resizable(true)
    };
    let window = window.open(&mut open);
    #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
    let mut close_requested = false;
    window.show(ctx, |ui| {
        #[cfg(target_os = "android")]
        if fill {
            close_requested |= phone_header(ui, "WPC winter outlook");
        }
        apply_text_scale(ui, scale);

        ui.label(egui::RichText::new("What this area means").strong().small());
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                let [red, green, blue] = impact.color();
                ui.horizontal_wrapped(|ui| {
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(12.0 * scale, 12.0 * scale),
                        egui::Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(rect, 2.0, egui::Color32::from_rgb(red, green, blue));
                    ui.heading(format!("{} — {}", component.label(), impact.label()));
                });
                ui.label(egui::RichText::new(impact.description()));
                ui.add_space(2.0);
                ui.label(egui::RichText::new(component.description()).weak().small());
                let mut meta = vec![format!("WPC WSSI · {}", period.label())];
                if !issue.is_empty() {
                    meta.push(format!("issued {issue}"));
                }
                if !valid.is_empty() {
                    meta.push(format!("valid {valid}"));
                }
                ui.label(egui::RichText::new(meta.join(" · ")).weak().small());
            });

        ui.add_space(4.0);
        ui.label(egui::RichText::new("About this scale").strong().small());
        ui.label(
            "WSSI is an impact index, not a snowfall or ice accumulation forecast. \
             It combines forecast snow and ice with wind, climatology, population, \
             roads and tree cover, so it does not show inches. WPC publishes \
             separate probabilistic winter precipitation products for amounts.",
        );
        ui.label(
            egui::RichText::new("Guidance only — not an official watch or warning.")
                .weak()
                .small(),
        );
        ui.label(
            egui::RichText::new("source: wpc.ncep.noaa.gov (public domain)")
                .weak()
                .small(),
        );
        if !fill {
            fill_popup_height(ui);
        }
    });

    app.state.wpc_detail = (open && !close_requested).then_some((layer_index, feature_index));
}

fn pwpf_kind(product: radar_core::pwpf::PwpfProduct) -> &'static str {
    if matches!(
        product,
        radar_core::pwpf::PwpfProduct::SnowAmount50
            | radar_core::pwpf::PwpfProduct::SnowProb4
            | radar_core::pwpf::PwpfProduct::SnowProb8
            | radar_core::pwpf::PwpfProduct::SnowProb12
    ) {
        "snow"
    } else {
        "ice"
    }
}

fn pwpf_threshold(product: radar_core::pwpf::PwpfProduct) -> &'static str {
    match product {
        radar_core::pwpf::PwpfProduct::SnowProb4 => "4 inches of snow",
        radar_core::pwpf::PwpfProduct::SnowProb8 => "8 inches of snow",
        radar_core::pwpf::PwpfProduct::SnowProb12 => "12 inches of snow",
        radar_core::pwpf::PwpfProduct::IceProb025 => "0.25 inch of ice",
        radar_core::pwpf::PwpfProduct::SnowAmount50 => "snow",
        radar_core::pwpf::PwpfProduct::IceAmount50 => "ice",
    }
}

fn pwpf_threshold_short(product: radar_core::pwpf::PwpfProduct) -> &'static str {
    match product {
        radar_core::pwpf::PwpfProduct::SnowProb4 => "4\" snow",
        radar_core::pwpf::PwpfProduct::SnowProb8 => "8\" snow",
        radar_core::pwpf::PwpfProduct::SnowProb12 => "12\" snow",
        radar_core::pwpf::PwpfProduct::IceProb025 => "0.25\" ice",
        radar_core::pwpf::PwpfProduct::SnowAmount50 => "snow",
        radar_core::pwpf::PwpfProduct::IceAmount50 => "ice",
    }
}

/// Plain-language explanation of a PWPF band, used by both the map tooltip and
/// the in-app detail popup. No browser: this is the NWS/WPC wording rendered
/// directly in the Egui window.
pub(super) fn pwpf_band_explanation(product: radar_core::pwpf::PwpfProduct, label: &str) -> String {
    if product.is_probability() {
        if label.is_empty() {
            return format!(
                "This raster shows the chance of at least {} in this 24-hour period.",
                pwpf_threshold(product)
            );
        }
        return format!(
            "This area has a {label} chance of at least {} in this 24-hour period.",
            pwpf_threshold(product)
        );
    }
    match product {
        radar_core::pwpf::PwpfProduct::SnowAmount50 => format!(
            "Median (50th-percentile) 24-hour snow accumulation in this band: {label}. \
             Half of WPC's forecast scenarios are below this range and half above."
        ),
        radar_core::pwpf::PwpfProduct::IceAmount50 => "WPC's 24-hour median \
             (50th-percentile) ice accumulation. This product is a color raster; the \
             scale runs from 0.01 to 10 inches of ice."
            .to_string(),
        _ => format!(
            "WPC's 24-hour {} accumulation for this area: {label}.",
            pwpf_kind(product)
        ),
    }
}

fn pwpf_what_it_means(product: radar_core::pwpf::PwpfProduct) -> &'static str {
    if product.is_probability() {
        "The percentage is the chance of reaching or exceeding the threshold, not the expected \
         amount. A 40% band means roughly four of ten forecast scenarios reach that amount."
    } else {
        "The 50th percentile is the median of WPC's forecast scenarios, not a guarantee: half \
         of the scenarios fall below the band, half above. Use it for the expected range, not \
         as an exact point forecast."
    }
}

/// WPC PWPF snow/ice amount detail popup. Clicking a band or the ice raster
/// opens this; the text comes from WPC's own product explanation, rendered
/// in-app rather than opening a browser.
fn pwpf_detail_window(ctx: &egui::Context, app: &mut StormApp, area: egui::Rect) {
    let Some(hit) = app.state.pwpf_detail else {
        return;
    };
    let Some(layer) = app.state.pwpf_layer.as_ref() else {
        app.state.pwpf_detail = None;
        return;
    };
    let product = layer.product;
    let day = layer.day;
    let issue = layer.issue.clone();
    let valid = layer.valid.clone();
    let (title, color, explanation, raster) = match (&layer.geometry, hit) {
        (radar_core::pwpf::PwpfGeometry::Vector(features), PwpfHit::Feature(index)) => {
            let Some(feature) = features.get(index) else {
                app.state.pwpf_detail = None;
                return;
            };
            (
                feature.label.clone(),
                feature.color,
                pwpf_band_explanation(product, &feature.label),
                false,
            )
        }
        (radar_core::pwpf::PwpfGeometry::Raster(_), PwpfHit::Raster) => (
            product.label().to_string(),
            [0, 153, 255],
            pwpf_band_explanation(product, ""),
            true,
        ),
        _ => {
            app.state.pwpf_detail = None;
            return;
        }
    };

    let fill = cfg!(target_os = "android");
    let scale = big_text_scale(app);
    let screen = ctx.content_rect().size();
    let size = popup_size(ctx, scale, 560.0, 430.0);
    let max_h = popup_max_height(ctx, scale);
    let min_size = egui::vec2(
        (420.0 * scale).min((screen.x - 24.0).max(220.0)),
        (220.0 * scale).min((screen.y - 90.0).max(160.0)),
    );
    let mut open = true;
    let mut window = egui::Window::new("WPC winter amounts")
        .id(app.window_id("stormscope.pwpf.detail"))
        .default_pos(centered_popup_pos(ctx, size))
        .max_width((screen.x - 16.0).max(200.0))
        .min_size(min_size);
    #[cfg(target_os = "android")]
    if fill {
        window = window.title_bar(false);
    }
    window = if fill {
        let inset = area.shrink2(egui::vec2(4.0, 8.0));
        window
            .fixed_rect(inset)
            .movable(false)
            .resizable(false)
            .constrain_to(inset)
    } else {
        window.default_size(size).max_height(max_h).resizable(true)
    };
    let window = window.open(&mut open);
    #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
    let mut close_requested = false;
    window.show(ctx, |ui| {
        #[cfg(target_os = "android")]
        if fill {
            close_requested |= phone_header(ui, "WPC winter amounts");
        }
        apply_text_scale(ui, scale);

        ui.label(egui::RichText::new("What this area means").strong().small());
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                let [red, green, blue] = color;
                ui.horizontal_wrapped(|ui| {
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(12.0 * scale, 12.0 * scale),
                        egui::Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(rect, 2.0, egui::Color32::from_rgb(red, green, blue));
                    let heading = if raster {
                        product.label().to_string()
                    } else {
                        format!("{} — {}", product.label(), title)
                    };
                    ui.heading(heading);
                });
                ui.label(explanation);
                let mut meta = vec![format!("WPC PWPF · {}", day.label())];
                if !issue.is_empty() {
                    meta.push(format!("issued {issue}"));
                }
                if !valid.is_empty() {
                    meta.push(format!("valid {valid}"));
                }
                ui.label(egui::RichText::new(meta.join(" · ")).weak().small());
            });

        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("What the number means")
                .strong()
                .small(),
        );
        ui.label(pwpf_what_it_means(product));
        if raster && product == radar_core::pwpf::PwpfProduct::IceAmount50 {
            ui.label(
                egui::RichText::new(
                    "WPC ice scale (inches): 0.01 · 0.10 · 0.25 · 0.50 · 0.75 · 1.0 · \
                     1.50 · 2.0 · 2.50 · 3.0 · 4.0 · 5.0 · 6.0 · 7.0 · 8.0 · 9.0 · 10.0",
                )
                .weak()
                .small(),
            );
        }
        ui.label(
            egui::RichText::new(
                "Source: NWS Weather Prediction Center, Probabilistic Winter Precipitation \
                 Forecasts (WPC PWPF). Guidance only — not an official watch or warning.",
            )
            .weak()
            .small(),
        );
        if !fill {
            fill_popup_height(ui);
        }
    });

    app.state.pwpf_detail = (open && !close_requested).then_some(hit);
}

/// Human-readable byte size (B/KiB/MiB/GiB) for the Settings menu.
fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn middle() -> egui::Rect {
        // Screen-like coords: status bar occupies y 0..30, timeline the
        // bottom 60 px of an 800 px window.
        egui::Rect::from_min_size(egui::pos2(0.0, 30.0), egui::vec2(1280.0, 710.0))
    }

    fn at(x: f32, y: f32) -> Option<egui::Pos2> {
        Some(egui::pos2(x, y))
    }

    fn open(
        pinned: bool,
        was_open: bool,
        pressing: bool,
        pointer: Option<egui::Pos2>,
        middle: egui::Rect,
    ) -> bool {
        sidebar_want_open(pinned, was_open, pressing, pointer, middle, SIDEBAR_WIDTH)
    }

    #[test]
    fn sidebar_opens_on_left_edge_hover() {
        assert!(open(false, false, false, at(5.0, 400.0), middle()));
    }

    #[test]
    fn sidebar_stays_shut_away_from_edge() {
        assert!(!open(false, false, false, at(500.0, 400.0), middle()));
    }

    #[test]
    fn sidebar_suppressed_mid_gesture() {
        // A map pan ending at the left edge must not pop the sidebar.
        assert!(!open(false, false, true, at(5.0, 400.0), middle()));
    }

    #[test]
    fn sidebar_stays_open_inside_wide_zone() {
        // Pointer over the open sidebar (or its popups/sliders) keeps it up.
        assert!(open(false, true, false, at(200.0, 400.0), middle()));
        // Held buttons (e.g. dragging a slider) don't close it either.
        assert!(open(false, true, true, at(200.0, 400.0), middle()));
    }

    #[test]
    fn sidebar_wide_zone_follows_scaled_panel() {
        // A 2x-scaled panel keeps the pointer at x=400 inside its zone.
        assert!(sidebar_want_open(
            false,
            true,
            false,
            at(400.0, 400.0),
            middle(),
            SIDEBAR_WIDTH * 2.0,
        ));
        assert!(!open(false, true, false, at(400.0, 400.0), middle()));
    }

    #[test]
    fn sidebar_closes_when_pointer_leaves_for_map() {
        assert!(!open(false, true, false, at(600.0, 400.0), middle()));
    }

    #[test]
    fn sidebar_ignores_pointer_over_bars_or_off_window() {
        // Over the status bar / timeline: not the sidebar's business.
        assert!(!open(false, false, false, at(5.0, 5.0), middle()));
        assert!(!open(false, true, false, at(5.0, 780.0), middle()));
        // Pointer gone (touch / left window): shut unless pinned.
        assert!(!open(false, true, false, None, middle()));
        assert!(open(true, false, false, None, middle()));
    }

    #[test]
    fn sidebar_pinned_stays_open() {
        assert!(open(true, false, false, at(900.0, 400.0), middle()));
    }

    #[test]
    fn hidpi_scale_tops_up_os_scaling_to_1080p_equivalent() {
        // Plain 1080p: no change.
        assert_eq!(hidpi_text_scale(Some(1080.0), Some(1.0), 1.0, 800.0), 1.0);
        // 4K, no OS scaling: doubled boost, capped at 2.5x.
        assert_eq!(hidpi_text_scale(Some(2160.0), Some(1.0), 1.0, 800.0), 2.5);
        // 4K monitor at 150% scale (1440pt logical) → ~1.67x extra.
        let s = hidpi_text_scale(Some(1440.0), Some(1.5), 1.5, 700.0);
        assert!(
            (s - (1.0 + (2.0 / 1.5 - 1.0) * 2.0)).abs() < 1e-6,
            "got {s}"
        );
        // 4K at 200% OS scale: the OS already doubled everything.
        assert_eq!(hidpi_text_scale(Some(1080.0), Some(2.0), 2.0, 700.0), 1.0);
        // 1440p monitor, no OS scaling: ~1.67x.
        let s = hidpi_text_scale(Some(1440.0), Some(1.0), 1.0, 800.0);
        assert!(
            (s - (1.0 + (1440.0 / 1080.0 - 1.0) * 2.0)).abs() < 1e-6,
            "got {s}"
        );
        // Beyond the cap: clamps at 2.5x.
        assert_eq!(hidpi_text_scale(Some(4320.0), Some(1.0), 1.0, 800.0), 2.5);
        // Unknown monitor: falls back to window physical height.
        assert_eq!(hidpi_text_scale(None, None, 1.0, 500.0), 1.0);
        let s = hidpi_text_scale(None, None, 1.0, 1500.0);
        assert!(
            (s - (1.0 + (1500.0 / 1080.0 - 1.0) * 2.0)).abs() < 1e-6,
            "got {s}"
        );
    }

    /// The default echo floor keeps clear-air speckle and drizzle out of the
    /// picture while light rain (~20-25 dBZ) still draws. The map Controls
    /// slider reaches down to 5 dBZ for winter snow.
    #[test]
    fn default_min_dbz_keeps_clear_air_out() {
        let floor = crate::state::AppState::default().min_dbz;
        assert_eq!(floor, 20.0);
        assert!(floor > 0.0, "a zero floor is clear-air noise");
        assert!(
            floor <= 25.0,
            "light rain sits at 20-25 dBZ, floor is {floor}"
        );
    }

    #[test]
    fn sidebar_panel_height_fills_middle_rect() {
        // Content = full middle rect minus the frame's 4 pt padding; the
        // frame adds it back, so the visible panel spans the rect exactly.
        let h = sidebar_content_height(middle(), 4.0);
        assert!(
            (h - (710.0 - 4.0)).abs() < 1e-6,
            "should span the middle rect, got {h}"
        );
    }

    #[test]
    fn sidebar_panel_reaches_the_timeline_bar() {
        // side_top_panel's frame padding is 4 pt (Margin::symmetric(8, 2));
        // content + padding must land exactly on the middle rect's bottom,
        // where the timeline bar begins — no gap above the Play row.
        let m = middle();
        let frame_v = 4.0;
        let visible = sidebar_content_height(m, frame_v) + frame_v;
        assert!(
            (visible - m.height()).abs() < 1e-6,
            "gap of {} pt above the timeline",
            m.height() - visible
        );
    }

    #[test]
    fn sidebar_panel_height_floored_on_short_windows() {
        let tiny = egui::Rect::from_min_size(egui::pos2(0.0, 30.0), egui::vec2(1280.0, 50.0));
        assert_eq!(sidebar_content_height(tiny, 4.0), 120.0);
    }

    /// Dragging a popup's bottom border must not move it: egui derives the
    /// drag base from the window rectangle, so content that ends short of the
    /// window makes the first drag frame yank the border up by the shortfall
    /// (the "border jumps up and the mouse is left behind" bug). Drive a real
    /// popup — built like the shipped ones, scroll area and all — with
    /// synthetic pointer input and check the border follows the pointer.
    #[test]
    fn popup_border_drag_stays_glued_to_the_pointer() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
        let long: String = (0..40)
            .map(|i| format!("line {i}: the quick brown fox jumps over the lazy dog\n"))
            .collect();

        let mut time = 0.0f64;
        let mut frame = |events: Vec<egui::Event>| -> egui::Rect {
            time += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut rect = egui::Rect::ZERO;
            let out = ctx.run_ui(input, |ui| {
                let win = egui::Window::new("Popup drag probe")
                    .id(egui::Id::new("stormscope.test.popup_drag"))
                    .default_size(popup_size(ui.ctx(), 1.0, 620.0, 500.0))
                    .max_height(popup_max_height(ui.ctx(), 1.0))
                    .min_size(egui::vec2(420.0, 220.0))
                    .default_pos(egui::pos2(200.0, 100.0))
                    .resizable(true)
                    .show(ui.ctx(), |ui| {
                        ui.heading("NOAA alert details");
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .max_height((ui.available_height() - 50.0).max(120.0))
                            .show(ui, |ui| {
                                ui.label(&long);
                            });
                        ui.horizontal(|ui| {
                            let _ = ui.button("Reload text");
                            ui.label("source: spc.noaa.gov");
                        });
                        fill_popup_height(ui);
                    });
                rect = win.expect("window shown").response.rect;
            });
            out.drop_without_applying_deltas();
            rect
        };

        let mut rect = egui::Rect::ZERO;
        for _ in 0..5 {
            rect = frame(vec![]);
        }
        let steady = rect;
        let bottom = egui::pos2(steady.center().x, steady.max.y - 1.0);
        frame(vec![egui::Event::PointerMoved(bottom)]);
        frame(vec![egui::Event::PointerButton {
            pos: bottom,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        }]);
        // The grab frame itself: egui may re-run the pass while a drag starts.
        let mut grab = steady;
        for _ in 0..2 {
            frame(vec![egui::Event::PointerMoved(bottom)]);
            grab = frame(vec![]);
        }
        assert!(
            (grab.height() - steady.height()).abs() <= 2.0,
            "grabbing the bottom border moved it: {} -> {}",
            steady.height(),
            grab.height()
        );
        // And now the drag proper: 100 px of pointer must be 100 px of border.
        let target = bottom + egui::vec2(0.0, 100.0);
        let mut grown = grab;
        for _ in 0..2 {
            frame(vec![egui::Event::PointerMoved(target)]);
            grown = frame(vec![]);
        }
        assert!(
            (grown.height() - grab.height() - 100.0).abs() <= 2.0,
            "border did not follow the pointer: {} -> {} for a 100 px drag",
            grab.height(),
            grown.height()
        );
    }
}
