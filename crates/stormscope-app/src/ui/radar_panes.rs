//! Multi-pane 2D radar layout. Each pane is a complete independent radar app:
//! its own site, data thread, ring, alerts, map layers and controls. The main
//! pane keeps the timeline and app-wide windows; secondary panes expose their
//! own site/product/tilt and map Controls. Desktop allows up to four panes,
//! Android two.

use crate::app::StormApp;
use crate::state::max_radar_panes;
use egui::{Color32, Rect};

/// Draw the active multi-pane layout. Returns true when it handled the central
/// area, so the caller skips the normal single-map/3D layout.
pub fn show(ui: &mut egui::Ui, app: &mut StormApp) -> bool {
    let count = app.state.radar_panes.clamp(1, max_radar_panes());
    if count < 2 {
        app.state.maximized_pane = None;
        return false;
    }
    app.state.ensure_radar_panes();
    if app.state.maximized_pane.is_some_and(|pane| pane >= count) {
        app.state.maximized_pane = None;
    }

    let full = ui.available_rect_before_wrap();
    let scale = app.sidebar_scale.max(0.5);
    let gap = (3.0 * scale).max(2.0);
    let maximized = app.state.maximized_pane;
    // A maximized pane takes the whole central area; otherwise the grid.
    let rects = if maximized.is_some() {
        vec![full]
    } else {
        pane_rects(full, count, gap)
    };
    ui.painter().rect_filled(full, 0.0, Color32::from_gray(30));

    // Pane 1 keeps the complete app map (warnings, tracks, markers, controls).
    // It is drawn in the grid and when it is the maximized pane.
    if maximized.is_none() || maximized == Some(0) {
        ui.scope_builder(egui::UiBuilder::new().max_rect(rects[0]), |ui| {
            ui.set_clip_rect(rects[0]);
            crate::ui::map::map(ui, app);
        });
        app.map_rect_at = Some(rects[0]);
        {
            // Site + Max/Restore as one centered pair, so pane 1's station is
            // as visible as the others'.
            let label = if maximized.is_none() {
                "Max"
            } else {
                "Restore"
            };
            let max = pane_bottom_center_chips(ui, rects[0], &app.state.site_id, label, scale);
            if maximized.is_none() {
                if max {
                    app.state.maximized_pane = Some(0);
                    for pane in app.pane_apps.iter_mut().flatten() {
                        pane.state.map_controls_open = false;
                    }
                }
            } else if max {
                app.state.maximized_pane = None;
            }
        }
    }

    match maximized {
        Some(pane) if pane > 0 => {
            // `slot` is the secondary-pane index; the pane number is slot + 1.
            show_secondary(ui, app, pane - 1, full, full, scale);
            app.map_rect_at = Some(full);
        }
        None => {
            for slot in 0..count.saturating_sub(1) {
                if let Some(rect) = rects.get(slot + 1) {
                    show_secondary(ui, app, slot, *rect, full, scale);
                }
            }
        }
        _ => {}
    }

    // The scan/mode/age/alerts/Forecast/FutureCast rail belongs to the app,
    // not to any one pane. Draw it once across the whole central area.
    let rail_painter = ui.painter_at(full);
    crate::ui::map::draw_top_badges(ui, &rail_painter, full, app);

    // Per-pane Controls button, then the app-level buttons (Settings, GPS,
    // AI) once in fixed screen corners. A secondary pane draws its own
    // Controls chip; pane 1's belongs here.
    if maximized.is_none() || maximized == Some(0) {
        draw_pane_controls(ui, app, rects[0], scale);
    }
    draw_global_chrome(ui, app, full, scale);

    // Analysis windows opened from a secondary pane's Controls must paint
    // above the app rail and global buttons. Only the visible pane(s) may
    // contribute windows while a pane is maximized.
    let visible_slots: Vec<usize> = match maximized {
        Some(0) => Vec::new(), // pane 1's windows are app-level
        Some(pane) => vec![pane - 1],
        None => (0..count.saturating_sub(1)).collect(),
    };
    for slot in visible_slots {
        if let Some(mut pane_app) = app.pane_apps.get_mut(slot).and_then(Option::take) {
            crate::ui::secondary_analysis_windows(ui.ctx(), pane_app.as_mut(), full);
            if let Some(slot_app) = app.pane_apps.get_mut(slot) {
                *slot_app = Some(pane_app);
            }
        }
    }

    if maximized.is_none() {
        let painter = ui.painter();
        for rect in &rects {
            painter.rect_stroke(
                rect.shrink(0.5),
                0.0,
                egui::Stroke::new(1.0, Color32::from_white_alpha(38)),
                egui::StrokeKind::Inside,
            );
        }
    }
    true
}

/// Split the central rect into panes. Android portrait stacks two panes;
/// desktop uses columns for two/three and a 2x2 grid for four.
fn pane_rects(full: Rect, count: usize, gap: f32) -> Vec<Rect> {
    let mut out = Vec::with_capacity(count);
    match count {
        0 | 1 => out.push(full),
        2 if cfg!(target_os = "android") && full.height() > full.width() => {
            let h = ((full.height() - gap) / 2.0).max(1.0);
            out.push(Rect::from_min_size(full.min, egui::vec2(full.width(), h)));
            out.push(Rect::from_min_size(
                egui::pos2(full.min.x, full.min.y + h + gap),
                egui::vec2(full.width(), h),
            ));
        }
        2 => {
            let w = ((full.width() - gap) / 2.0).max(1.0);
            out.push(Rect::from_min_size(full.min, egui::vec2(w, full.height())));
            out.push(Rect::from_min_size(
                egui::pos2(full.min.x + w + gap, full.min.y),
                egui::vec2(w, full.height()),
            ));
        }
        3 => {
            let w = ((full.width() - 2.0 * gap) / 3.0).max(1.0);
            for i in 0..3 {
                out.push(Rect::from_min_size(
                    egui::pos2(full.min.x + i as f32 * (w + gap), full.min.y),
                    egui::vec2(w, full.height()),
                ));
            }
        }
        _ => {
            let w = ((full.width() - gap) / 2.0).max(1.0);
            let h = ((full.height() - gap) / 2.0).max(1.0);
            for i in 0..4 {
                let col = i % 2;
                let row = i / 2;
                out.push(Rect::from_min_size(
                    egui::pos2(
                        full.min.x + col as f32 * (w + gap),
                        full.min.y + row as f32 * (h + gap),
                    ),
                    egui::vec2(w, h),
                ));
            }
        }
    }
    out
}

fn draw_pane_controls(ui: &mut egui::Ui, app: &mut StormApp, rect: Rect, scale: f32) {
    let controls = super::controls_chip(
        ui,
        super::bottom_right(rect, scale),
        scale,
        "Map display controls (Min dBZ, opacity)",
    );
    if controls.clicked() {
        let opening = !app.state.map_controls_open;
        app.state.map_controls_open = opening;
        #[cfg(target_os = "android")]
        if opening {
            for pane in app.pane_apps.iter_mut().flatten() {
                pane.state.map_controls_open = false;
            }
        }
    }
}

fn draw_global_chrome(ui: &mut egui::Ui, app: &mut StormApp, full: Rect, scale: f32) {
    #[cfg(target_os = "android")]
    {
        let side = super::map_chip_side(scale);
        let _settings = super::settings_chip(
            ui,
            egui::pos2(
                full.min.x + 8.0 * scale + side,
                super::bottom_right(full, scale).y,
            ),
            app,
            scale,
        );
        // GPS sits above the bottom-right Controls slot in both single and
        // multipane layouts.
        super::gps_chip(
            ui,
            egui::pos2(
                full.max.x - 8.0 * scale,
                full.max.y - 8.0 * scale - side - 10.0 * scale,
            ),
            app,
            scale,
        );
    }
    super::ai_chip(ui, full, app, scale);
}

/// Bottom-center chips for a pane: its radar site next to the Max/Restore
/// button, drawn as one centered pair. With several independent radar sites
/// it is otherwise impossible to tell which station a pane is showing, and
/// the pair keeps clear of the global bottom-left/right chrome. Returns true
/// when the Max/Restore chip was clicked.
fn pane_bottom_center_chips(
    ui: &mut egui::Ui,
    rect: Rect,
    site: &str,
    max_label: &str,
    scale: f32,
) -> bool {
    let font = super::chip_font_size(ui);
    let site_galley = super::chip_galley(ui, site, font);
    let max_galley = super::chip_galley(ui, max_label, font);
    let pad = super::chip_padding() * scale;
    let site_size = site_galley.size() + pad;
    let max_size = max_galley.size() + pad;
    let gap = 6.0 * scale;
    let bottom = rect.max.y - 8.0 * scale;
    let x0 = rect.center().x - (site_size.x + gap + max_size.x) / 2.0;
    super::chip_button(
        ui,
        Rect::from_min_size(egui::pos2(x0, bottom - site_size.y), site_size),
        site,
        font,
    )
    .on_hover_text("Radar station this pane is showing");
    super::chip_button(
        ui,
        Rect::from_min_size(
            egui::pos2(x0 + site_size.x + gap, bottom - max_size.y),
            max_size,
        ),
        max_label,
        font,
    )
    .on_hover_text(if max_label == "Restore" {
        "Return to the multi-pane layout"
    } else {
        "Fill the map area with this pane"
    })
    .clicked()
}

fn show_secondary(
    ui: &mut egui::Ui,
    app: &mut StormApp,
    slot: usize,
    rect: Rect,
    full: Rect,
    scale: f32,
) {
    draw_secondary_pane(ui, app, slot, rect, full, scale, true);
}

/// Fullscreen multi-pane mode: both maps remain, with no app rail, timeline,
/// toolbars or control chips.
pub fn show_fullscreen(ui: &mut egui::Ui, app: &mut StormApp) {
    let count = app.state.radar_panes.clamp(1, max_radar_panes());
    let full = ui.available_rect_before_wrap();
    let gap = (2.0 * app.sidebar_scale.max(0.5)).max(1.0);
    let rects = pane_rects(full, count, gap);
    ui.painter().rect_filled(full, 0.0, Color32::BLACK);
    ui.scope_builder(egui::UiBuilder::new().max_rect(rects[0]), |ui| {
        ui.set_clip_rect(rects[0]);
        crate::ui::map::map(ui, app);
    });
    app.map_rect_at = Some(rects[0]);
    for slot in 0..count.saturating_sub(1) {
        if let Some(rect) = rects.get(slot + 1) {
            draw_secondary_pane(
                ui,
                app,
                slot,
                *rect,
                full,
                app.sidebar_scale.max(0.5),
                false,
            );
        }
    }
    let painter = ui.painter();
    for rect in &rects {
        painter.rect_stroke(
            rect.shrink(0.5),
            0.0,
            egui::Stroke::new(1.0, Color32::from_white_alpha(30)),
            egui::StrokeKind::Inside,
        );
    }
    // Fullscreen has no badge rail, but a long-resume catch-up still gets
    // its strip: the frame under it is stale and nothing else says so.
    crate::ui::map::draw_resume_catchup_in_fullscreen(ui, full, app);
}

fn draw_secondary_pane(
    ui: &mut egui::Ui,
    app: &mut StormApp,
    slot: usize,
    rect: Rect,
    _full: Rect,
    scale: f32,
    chrome: bool,
) {
    let mut desired = app
        .state
        .secondary_radar_panes
        .get(slot)
        .map(|pane| pane.site_id.clone())
        .unwrap_or_default();
    // Site clicks happen inside the pane app itself. Adopt that new site
    // before the mismatch check below, otherwise the outer metadata would
    // rebuild the pane with the old site and snap it back.
    if let Some(existing) = app.pane_apps.get(slot).and_then(Option::as_ref)
        && !existing.state.site_id.is_empty()
        && existing.state.site_id != desired
    {
        desired = existing.state.site_id.clone();
        if let Some(pane) = app.state.secondary_radar_panes.get_mut(slot) {
            pane.site_id = desired.clone();
        }
        // Keep site.json in step with a map-click site change so the Settings
        // combo and the next start show the same station as the pane map.
        app.state.persist_pane_defaults();
    }
    if desired.is_empty() {
        return;
    }
    if app.pane_apps.len() <= slot {
        app.pane_apps.resize_with(slot + 1, || None);
    }
    let default_product = app
        .state
        .secondary_radar_panes
        .get(slot)
        .and_then(|pane| pane.product);
    let stale = app.pane_apps[slot]
        .as_ref()
        .is_none_or(|pane_app| pane_app.state.site_id != desired);
    if stale {
        let mut new_pane = StormApp::new_secondary(ui.ctx(), app.render_state.clone(), &desired);
        new_pane.pane_slot = Some(slot);
        // Seed synced snapshots to match pane 1 so the first frame mirrors
        // app-wide toggles instead of treating defaults as secondary edits.
        new_pane.state.show_watches = app.state.show_watches;
        new_pane.state.synced_show_watches = app.state.show_watches;
        new_pane.state.show_wpc = app.state.show_wpc;
        new_pane.state.synced_show_wpc = app.state.show_wpc;
        new_pane.state.wpc_all_components = app.state.wpc_all_components;
        new_pane.state.synced_wpc_all_components = app.state.wpc_all_components;
        new_pane.state.wpc_component = app.state.wpc_component;
        new_pane.state.synced_wpc_component = app.state.wpc_component;
        new_pane.state.wpc_period = app.state.wpc_period;
        new_pane.state.synced_wpc_period = app.state.wpc_period;
        new_pane.state.wpc_opacity = app.state.wpc_opacity;
        new_pane.state.synced_wpc_opacity = app.state.wpc_opacity;
        new_pane.state.show_pwpf = app.state.show_pwpf;
        new_pane.state.synced_show_pwpf = app.state.show_pwpf;
        new_pane.state.pwpf_product = app.state.pwpf_product;
        new_pane.state.synced_pwpf_product = app.state.pwpf_product;
        new_pane.state.pwpf_day = app.state.pwpf_day;
        new_pane.state.synced_pwpf_day = app.state.pwpf_day;
        new_pane.state.pwpf_opacity = app.state.pwpf_opacity;
        new_pane.state.synced_pwpf_opacity = app.state.pwpf_opacity;
        new_pane.state.markers = app.state.markers.clone();
        new_pane.state.synced_markers = app.state.markers.clone();
        app.pane_apps[slot] = Some(Box::new(new_pane));
        if let (Some(product), Some(pane_app)) = (default_product, app.pane_apps[slot].as_mut()) {
            pane_app.state.moment = product;
        }
        // A new pane joins a timeline that may already hold two hours of
        // scans. Load the same window for its site, so the bottom scrub bar
        // can move it with the others from the start instead of being stuck
        // on the one newest scan.
        if app.state.ring.len() >= 8
            && let Some(pane_app) = app.pane_apps[slot].as_mut()
        {
            let _ = pane_app.tx.send(crate::app::DataCmd::LoadLastTwoHours(
                pane_app.state.site_id.clone(),
                app.state.newest_start(),
            ));
        }
    }

    // Take the app out while it is driven: the map needs `&mut StormApp`
    // while the main app still owns the slot.
    let Some(mut pane_app) = app.pane_apps[slot].take() else {
        return;
    };
    let pane = pane_app.as_mut();
    pane.pump();
    // The bottom scrub bar and Play button belong to the app, so they drive
    // every pane. Follow the primary's selected scan by *time* — frame indices
    // differ between sites and cadences — so scrubbing to 4:26 AM shows 4:26
    // AM everywhere instead of leaving the secondary panes on their old frame.
    let followed_scan = app.state.current().map(|frame| frame.volume_start);
    if let Some(at) = followed_scan
        && let Some(index) = pane.state.frame_nearest(at)
    {
        pane.state.playhead = index;
    }
    // The scrub flag drives the raster cadence (30 fps while dragging the
    // timeline). Without it the secondary maps repaint at the idle 10 fps and
    // visibly lag behind pane 1 during a scrub. Play state rides along so a
    // running loop repaints at the same rhythm.
    pane.state.timeline_scrubbing = app.state.timeline_scrubbing;
    pane.state.loop_state = app.state.loop_state;
    // Pane 1 may already hold a two-hour window (the user asked for it, or
    // the live feed has been running). A pane with only the newest scan
    // cannot follow the scrub bar into that history, so seed it with the
    // same window. Only when the primary's ring is genuinely long, and at
    // most every five minutes per pane.
    let primary_span = match (app.state.ring.front(), app.state.ring.back()) {
        (Some(first), Some(last)) => last.volume_start - first.volume_start,
        _ => chrono::Duration::zero(),
    };
    let pane_oldest = pane.state.ring.front().map(|frame| frame.volume_start);
    let needs_history = primary_span > chrono::Duration::minutes(90)
        && match (app.state.ring.front(), pane_oldest) {
            (Some(primary_oldest), Some(pane_oldest)) => {
                primary_oldest.volume_start < pane_oldest - chrono::Duration::minutes(20)
            }
            (Some(_), None) => true,
            _ => false,
        };
    let seed_due = pane
        .state
        .window_requested_at
        .is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(300));
    if needs_history && seed_due {
        pane.state.window_requested_at = Some(std::time::Instant::now());
        let anchor = app.state.newest_start();
        let _ = pane.tx.send(crate::app::DataCmd::LoadLastTwoHours(
            pane.state.site_id.clone(),
            anchor,
        ));
    }
    // User pins and the device GPS fix are app-level landmarks: adopt edits
    // made in this secondary pane back to pane 1, otherwise mirror pane 1.
    if !markers_equal(&pane.state.markers, &pane.state.synced_markers) {
        app.state.markers = pane.state.markers.clone();
        pane.state.synced_markers = pane.state.markers.clone();
        app.state.persist_markers();
    } else if !markers_equal(&pane.state.markers, &app.state.markers) {
        pane.state.markers = app.state.markers.clone();
        pane.state.synced_markers = app.state.markers.clone();
    }
    pane.state.gps_fix = app.state.gps_fix;
    pane.sidebar_scale = app.sidebar_scale;
    // Station totals live in the app-wide Settings drawer, so the switch must
    // apply to every pane. Without this, turning it off hid pane 1's layer
    // only and the other panes kept drawing their diamonds.
    pane.state.show_totals = app.state.show_totals;
    // Alert layers are app-wide too. `Show watches` is in every pane's Map
    // Controls, so adopt a change made in this pane and otherwise mirror the
    // app value; the Settings-only switches simply follow pane 1.
    if pane.state.show_watches != pane.state.synced_show_watches {
        app.state.show_watches = pane.state.show_watches;
        pane.state.synced_show_watches = pane.state.show_watches;
    } else {
        pane.state.show_watches = app.state.show_watches;
        pane.state.synced_show_watches = app.state.show_watches;
    }
    pane.state.show_alerts = app.state.show_alerts;
    pane.state.show_lsrs = app.state.show_lsrs;
    pane.state.show_mcds = app.state.show_mcds;
    // The nationwide alert set is app-wide: pane 1 fetches it once and every
    // pane mirrors it. Rebuild this pane's map list when it changes, so large
    // watches the site-radius fetch missed still draw and can be clicked.
    if pane.state.all_alerts.len() != app.state.all_alerts.len()
        || pane.state.all_alerts.first().map(|w| w.id.as_str())
            != app.state.all_alerts.first().map(|w| w.id.as_str())
    {
        pane.state.all_alerts = app.state.all_alerts.clone();
        pane.state.alerts = crate::state::merge_watch_layer(
            crate::state::merge_alerts(&pane.state.alerts_slow, &pane.state.alerts_fast),
            &pane.state.all_alerts,
        );
    }
    // SPC outlooks are also app-wide. If the primary has a newer issue for
    // this pane's day, use it instead of letting a throttled per-pane SPC
    // fetch leave the pane blank.
    if app.state.outlook_day == pane.state.outlook_day {
        // Compare every product, not just "is this type present": a pane can
        // hold an empty or older Tornado/Wind/Hail feature set while still
        // having an entry for it, which is how pane 2 ended up drawing a
        // different outlook than pane 1. Feature count and issue must match.
        let needs_copy = app.state.outlooks.iter().any(|primary| {
            pane.state
                .outlooks
                .iter()
                .find(|pane| pane.ty == primary.ty)
                .is_none_or(|pane| {
                    pane.issue != primary.issue || pane.features.len() != primary.features.len()
                })
        });
        if needs_copy {
            pane.state.outlooks = app.state.outlooks.clone();
            pane.state.outlook = app
                .state
                .outlooks
                .iter()
                .find(|o| o.ty == pane.state.outlook_type)
                .cloned()
                .or_else(|| pane.state.outlook.clone());
        }
    }
    // WPC winter outlook is app-wide. Adopt changes made in this pane's WPC
    // page (compared against what this pane last mirrored) into pane 1, then
    // mirror pane 1 back so pane 1's own edits are never overwritten.
    let wpc_fetch_changed = pane.state.show_wpc != pane.state.synced_show_wpc
        || pane.state.wpc_all_components != pane.state.synced_wpc_all_components
        || pane.state.wpc_component != pane.state.synced_wpc_component
        || pane.state.wpc_period != pane.state.synced_wpc_period;
    let wpc_opacity_changed =
        (pane.state.wpc_opacity - pane.state.synced_wpc_opacity).abs() > f32::EPSILON;
    if wpc_fetch_changed {
        app.state.show_wpc = pane.state.show_wpc;
        app.state.wpc_all_components = pane.state.wpc_all_components;
        app.state.wpc_component = pane.state.wpc_component;
        app.state.wpc_period = pane.state.wpc_period;
        app.state.wpc_layers.clear();
        if app.state.show_wpc {
            app.load_wpc();
        }
    }
    if wpc_opacity_changed {
        app.state.wpc_opacity = pane.state.wpc_opacity;
    }
    pane.state.show_wpc = app.state.show_wpc;
    pane.state.synced_show_wpc = app.state.show_wpc;
    pane.state.wpc_all_components = app.state.wpc_all_components;
    pane.state.synced_wpc_all_components = app.state.wpc_all_components;
    pane.state.wpc_component = app.state.wpc_component;
    pane.state.synced_wpc_component = app.state.wpc_component;
    pane.state.wpc_period = app.state.wpc_period;
    pane.state.synced_wpc_period = app.state.wpc_period;
    pane.state.wpc_opacity = app.state.wpc_opacity;
    pane.state.synced_wpc_opacity = app.state.wpc_opacity;
    pane.state.wpc_pending = app.state.wpc_pending;
    let wpc_layers_changed = pane.state.wpc_layers.len() != app.state.wpc_layers.len()
        || pane
            .state
            .wpc_layers
            .iter()
            .zip(app.state.wpc_layers.iter())
            .any(|(a, b)| {
                a.component != b.component
                    || a.period != b.period
                    || a.issue != b.issue
                    || a.features.len() != b.features.len()
            });
    if wpc_layers_changed {
        pane.state.wpc_layers = app.state.wpc_layers.clone();
    }
    // WPC PWPF amounts/probabilities are nationwide and app-wide: adopt edits
    // from this pane into pane 1 (which owns the fetch), then mirror back.
    let pwpf_fetch_changed = pane.state.show_pwpf != pane.state.synced_show_pwpf
        || pane.state.pwpf_product != pane.state.synced_pwpf_product
        || pane.state.pwpf_day != pane.state.synced_pwpf_day;
    let pwpf_opacity_changed =
        (pane.state.pwpf_opacity - pane.state.synced_pwpf_opacity).abs() > f32::EPSILON;
    if pwpf_fetch_changed {
        app.state.show_pwpf = pane.state.show_pwpf;
        app.state.pwpf_product = pane.state.pwpf_product;
        app.state.pwpf_day = pane.state.pwpf_day;
        app.state.pwpf_layer = None;
        app.state.pwpf_image = None;
        app.state.pwpf_tex = None;
        if app.state.show_pwpf {
            app.load_pwpf();
        }
    }
    if pwpf_opacity_changed {
        app.state.pwpf_opacity = pane.state.pwpf_opacity;
    }
    pane.state.show_pwpf = app.state.show_pwpf;
    pane.state.synced_show_pwpf = app.state.show_pwpf;
    pane.state.pwpf_product = app.state.pwpf_product;
    pane.state.synced_pwpf_product = app.state.pwpf_product;
    pane.state.pwpf_day = app.state.pwpf_day;
    pane.state.synced_pwpf_day = app.state.pwpf_day;
    pane.state.pwpf_opacity = app.state.pwpf_opacity;
    pane.state.synced_pwpf_opacity = app.state.pwpf_opacity;
    pane.state.pwpf_pending = app.state.pwpf_pending;
    let pwpf_changed = pane
        .state
        .pwpf_layer
        .as_ref()
        .map(|l| (l.product, l.day, l.issue.as_str()))
        != app
            .state
            .pwpf_layer
            .as_ref()
            .map(|l| (l.product, l.day, l.issue.as_str()));
    if pwpf_changed {
        pane.state.pwpf_layer = app.state.pwpf_layer.clone();
        pane.state.pwpf_image = app.state.pwpf_image.clone();
        // Textures are owned by the shared egui context; recreate in the pane
        // on its next draw rather than cloning a handle.
        pane.state.pwpf_tex = None;
    }
    // The bottom dBZ button is app-wide: turn the inspection crosshair on for
    // every visible radar pane, each with its own map position.
    pane.state.dbz_crosshair = app.state.dbz_crosshair;
    pane.state.view.width_px = rect.width().max(1.0);
    pane.state.view.height_px = rect.height().max(1.0);
    if pane.state.dbz_crosshair && pane.state.dbz_crosshair_pos.is_none() {
        pane.state.dbz_crosshair_pos =
            Some((pane.state.view.center_lat, pane.state.view.center_lon));
    }

    let map_resp = ui
        .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.set_clip_rect(rect);
            crate::ui::map::map(ui, pane)
        })
        .inner;
    pane.map_rect_at = Some(rect);

    // Long-press on any radar pane toggles the main app's fullscreen. Pass
    // the map widget's response so holding controls in an overlapping popup
    // cannot accidentally toggle fullscreen.
    crate::ui::long_press_toggle_fullscreen(ui.ctx(), app, &map_resp);

    if chrome {
        let controls = super::controls_chip(
            ui,
            super::bottom_right(rect, scale),
            scale,
            "Pane display controls",
        );
        if controls.clicked() {
            let opening = !pane.state.map_controls_open;
            pane.state.map_controls_open = opening;
            #[cfg(target_os = "android")]
            if opening {
                // One full-screen Controls card at a time on the phone/tablet.
                app.state.map_controls_open = false;
                for (other_slot, other) in app.pane_apps.iter_mut().enumerate() {
                    if other_slot != slot
                        && let Some(other) = other
                    {
                        other.state.map_controls_open = false;
                    }
                }
            }
        }

        // Maximize/restore this pane, with the radar station beside it. Only
        // exists in the multi-pane layout; fullscreen owns the whole screen,
        // so `chrome` is false there.
        let pane_no = slot + 1;
        let is_maximized = app.state.maximized_pane == Some(pane_no);
        let max = pane_bottom_center_chips(
            ui,
            rect,
            &pane.state.site_id,
            if is_maximized { "Restore" } else { "Max" },
            scale,
        );
        if max {
            app.state.maximized_pane = if is_maximized { None } else { Some(pane_no) };
            if !is_maximized {
                // Only the maximized pane may keep its Controls card open.
                app.state.map_controls_open = false;
                for (other_slot, other) in app.pane_apps.iter_mut().enumerate() {
                    if other_slot != slot
                        && let Some(other) = other
                    {
                        other.state.map_controls_open = false;
                    }
                }
            }
        }
    }

    let product = pane.state.moment;
    let product_changed = app
        .state
        .secondary_radar_panes
        .get(slot)
        .is_some_and(|pane| pane.product != Some(product));
    if product_changed && let Some(meta) = app.state.secondary_radar_panes.get_mut(slot) {
        meta.product = Some(product);
    }
    app.pane_apps[slot] = Some(pane_app);
    if product_changed {
        app.state.persist_pane_defaults();
    }
}

fn markers_equal(a: &[crate::state::MapMarker], b: &[crate::state::MapMarker]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.lat.to_bits() == y.lat.to_bits()
                && x.lon.to_bits() == y.lon.to_bits()
                && x.label == y.label
        })
}

/// Settings section: pane count and per-pane site selection.
pub fn settings_controls(ui: &mut egui::Ui, app: &mut StormApp) {
    ui.add_space(6.0);
    ui.label("2D radar panes");
    let max = max_radar_panes();
    ui.horizontal(|ui| {
        for n in 1..=max {
            let selected = app.state.radar_panes == n;
            if ui
                .selectable_label(selected, n.to_string())
                .on_hover_text(if n == 1 {
                    "Single map".to_string()
                } else {
                    format!("{n} independent radar views, each with its own site and map controls")
                })
                .clicked()
            {
                app.state.radar_panes = n;
                // Shrinking the layout must also stop the hidden pane apps'
                // background threads, or they keep using S3 while invisible.
                app.pane_apps.truncate(n.saturating_sub(1));
                app.state.ensure_radar_panes();
                if n > 1 {
                    app.state.view3d_open = false;
                }
                app.state.persist_pane_defaults();
            }
        }
    });
    if app.state.radar_panes <= 1 {
        ui.label(
            egui::RichText::new(if cfg!(target_os = "android") {
                "Up to 2 panes on Android."
            } else {
                "Up to 4 independent radar panes."
            })
            .weak()
            .small(),
        );
        return;
    }

    let sites: Vec<String> = app
        .data
        .lock()
        .unwrap()
        .sites
        .iter()
        .map(|site| site.id.to_string())
        .collect();
    for slot in 0..app.state.radar_panes.saturating_sub(1) {
        let Some(pane) = app.state.secondary_radar_panes.get(slot) else {
            continue;
        };
        let mut selected = pane.site_id.clone();
        ui.horizontal(|ui| {
            ui.label(format!("Pane {}", slot + 2));
            egui::ComboBox::from_id_salt(("radar-pane-site", slot))
                .selected_text(if selected.is_empty() {
                    "Select site".to_string()
                } else {
                    selected.clone()
                })
                .show_ui(ui, |ui| {
                    for site in &sites {
                        ui.selectable_value(&mut selected, site.clone(), site);
                    }
                });
        });
        if selected != app.state.secondary_radar_panes[slot].site_id {
            app.state.set_secondary_site(slot, &selected);
            if let Some(pane_app) = app.pane_apps.get_mut(slot) {
                *pane_app = None;
            }
            app.state.persist_pane_defaults();
        }
    }
    ui.label(
        egui::RichText::new(
            "Pane 1 owns the app-wide timeline. Every pane has its own radar site, layers, product and tilt.",
        )
        .weak()
        .small(),
    );
}
