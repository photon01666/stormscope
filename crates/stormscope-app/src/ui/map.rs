//! Central map canvas: basemap tiles + radar overlay + site markers +
//! warning polygons, all sharing MapView's viewport-origin convention.
//!
//! Layer order (bottom -> top):
//!   1. basemap tiles          (radar_render::TileLayer)
//!   2. range rings + SPC outlook fills
//!   3. radar sweep raster
//!   4. SPC outlook outlines + warning polygons + storm tracks
//!   5. radar site dots (names shown on hover/tap)
//!   6. user markers (above radar + warnings)
//!   7. measure tool line + pins + blue bubble (topmost, grabbable)
//!
//! The tile layer derives its rect from the current cursor (it does not
//! allocate), so every other layer must use the same origin: the viewport
//! rect returned by `TileLayer::paint`. Screen position of view pixel
//! (x, y) is `resp.rect.min + (x, y)`.

use crate::app::StormApp;
use crate::state::BadgeKind;
use crate::state::PwpfHit;
use crate::state::{MeasureDrag, MeasureEnd};
use radar_render::MapView;

/// Minimum zoom that still shows useful geography; keep the user out of
/// blank-ocean levels and out of the "texture stretched to mush" range.
const MIN_ZOOM: f64 = 3.0;
const MAX_ZOOM: f64 = 12.0;

pub fn map(ui: &mut egui::Ui, app: &mut StormApp) -> egui::Response {
    // --- Interaction -----------------------------------------------------
    // The tile layer derives the viewport rect from the current cursor and
    // registers a hover widget over it; that same rect is reused for pan/zoom
    // and for every overlay layer so nothing drifts.
    // Interactive widget over the whole viewport. Drag sense is required for
    // panning (`drag_delta()` is always zero on a hover-only widget).
    let (rect, response) =
        ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
    // Long-press the map to toggle the chrome-free fullscreen mode. A
    // secondary pane must not toggle the primary app's fullscreen chrome.
    if !app.is_secondary {
        crate::ui::long_press_toggle_fullscreen(ui.ctx(), app, &response);
    }
    app.state.view.width_px = rect.width();
    app.state.view.height_px = rect.height();
    let view = app.state.view;
    // FutureCast is a forecast-only view: keep the basemap, forecast layer,
    // custom markers and GPS dot; suppress every other map overlay.
    let futurecast_only = app.state.show_futurecast;

    // Pan: drag moves the map content with the pointer. Disabled in
    // measure mode, where drags draw the distance line instead.
    // While the name popup is open, measure clicks are ignored with the rest.
    let measuring =
        app.state.measure_mode && app.state.pending_marker.is_none() && !futurecast_only;
    let crosshair_mode = app.state.dbz_crosshair && !app.state.show_futurecast;
    if crosshair_mode {
        // Android dBZ inspect mode: the map becomes a drag surface for the
        // crosshair instead of panning or opening site/warning actions.
        if (response.dragged() || response.clicked())
            && let Some(p) = response.interact_pointer_pos()
        {
            let (cx, cy) = viewport_pos(rect, p);
            let cy = (cy - f64::from(DBZ_FINGER_OFFSET_PX)).max(0.0);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            app.state.dbz_crosshair_pos = Some((lat, lon));
        }
    }
    // Android: a two-finger pinch also looks like a drag to egui. Suppress
    // panning while the pinch delta is non-neutral so the map only zooms.
    #[cfg(target_os = "android")]
    let pinch_now = ui.input(|i| i.zoom_delta());
    #[cfg(target_os = "android")]
    let pinching = (pinch_now - 1.0).abs() > 0.0005;
    #[cfg(not(target_os = "android"))]
    let pinching = false;

    if response.dragged() && !measuring && !crosshair_mode && !pinching {
        // Capture the view/pointer where the drag began, once, so the pan is
        // computed from the original frame instead of accumulating one frame's
        // Mercator round trip after another. That accumulation is what made
        // the point under the pointer drift during a drag.
        if response.drag_started()
            && let Some(pointer) = ui
                .input(|input| input.pointer.press_origin())
                .or_else(|| response.interact_pointer_pos())
        {
            app.map_drag_start = Some((app.state.view, pointer));
            // Android: rasterizing under a moving finger produced judder even
            // at low resolution. Pause the loop for the duration of the pan
            // (the Play/Pause button follows), then resume on release.
            #[cfg(target_os = "android")]
            if app.state.loop_state == crate::state::LoopState::Playing {
                app.state.loop_state = crate::state::LoopState::Paused;
                app.state.resume_loop_after_drag = true;
            }
        }
        if let Some((start_view, start_pointer)) = app.map_drag_start {
            if let Some(pointer) = response.interact_pointer_pos() {
                let dx = f64::from(pointer.x - start_pointer.x);
                let dy = f64::from(pointer.y - start_pointer.y);
                pan_view(&mut app.state.view, start_view, dx, dy);
            }
        } else {
            let drag = response.drag_delta();
            if drag != egui::Vec2::ZERO {
                pan_view(&mut app.state.view, view, drag.x as f64, drag.y as f64);
            }
        }
    }
    if response.drag_stopped() {
        app.map_drag_start = None;
        #[cfg(target_os = "android")]
        if app.state.resume_loop_after_drag {
            app.state.loop_state = crate::state::LoopState::Playing;
            app.state.resume_loop_after_drag = false;
        }
    }
    if measuring {
        measure_interaction(rect, &response, view, app);
    }

    // Map click priorities: edit an existing marker -> place a new marker
    // (Shift or "＋ Place" mode) -> select the nearest radar site. Use
    // `interact_pointer_pos()` (the press position), not `hover_pos()`, so a
    // small drag does not also count as a click.
    // While the name popup is open, ignore map clicks: clicking its Save /
    // Delete / Cancel buttons (or typing then clicking away to commit) must
    // not also drop a second pin or switch radar sites underneath it.
    // (Measure mode handles its own clicks in `measure_interaction` above.)
    // Forecast point picking owns the click while armed: the user explicitly
    // asked for "that spot", so nothing else should react to it.
    if app.state.forecast_pick_mode && response.clicked() && !crosshair_mode {
        if let Some(click) = response.interact_pointer_pos() {
            let (cx, cy) = viewport_pos(rect, click);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            app.state.forecast_point = Some((lat, lon));
            app.state.forecast_point_gps = false;
            app.state.forecast_pick_mode = false;
            app.state.forecast = None;
            app.state.forecast_requested = None;
            // The window was minimised to expose the map; bring it back now
            // that the point is chosen.
            if app.state.forecast_reopen_after_pick {
                app.state.forecast_reopen_after_pick = false;
                app.state.forecast_open = true;
            }
            let _ = app.forecast_tx.send((lat, lon));
        }
    } else if app.state.sounding_pick_mode && response.clicked() && !crosshair_mode {
        if let Some(click) = response.interact_pointer_pos() {
            let (cx, cy) = viewport_pos(rect, click);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            app.state.sounding_point = Some((lat, lon));
            app.state.sounding_point_gps = false;
            app.state.sounding_pick_mode = false;
            app.state.sounding = None;
            app.state.sounding_requested = None;
            app.state.sounding_error = None;
            app.state.sounding_fetched_at = None;
            app.state.rap_sounding = None;
            app.state.rap_sounding_requested = None;
            app.state.rap_sounding_error = None;
            app.state.observed_sounding = None;
            app.state.observed_sounding_requested = None;
            app.state.observed_sounding_station = None;
            app.state.observed_sounding_error = None;
            if app.state.sounding_reopen_after_pick {
                app.state.sounding_reopen_after_pick = false;
                app.state.sounding_open = true;
            }
            let _ = app.tx.send(crate::app::DataCmd::LoadSounding(lat, lon));
        }
    } else if response.clicked()
        && !measuring
        && !crosshair_mode
        && app.state.pending_marker.is_none()
    {
        if let Some(click) = response.interact_pointer_pos() {
            // Viewport-relative click position -> same frame of reference as
            // `draw_sites` marker positions.
            let (cx, cy) = ((click.x - rect.min.x) as f64, (click.y - rect.min.y) as f64);

            // 0a) My Ambient Weather station: open its popup (highest
            // priority — it is the station the user cares about most).
            const AMBIENT_HIT_PX: f64 = 18.0;
            let mut ambient_hit: Option<String> = None;
            let mut ambient_best = AMBIENT_HIT_PX;
            if !futurecast_only && app.state.show_ambient {
                for st in &app.state.ambient_stations {
                    let Some(c) = &st.coords else { continue };
                    let (vx, vy) = view.lonlat_to_view_px(c.lon, c.lat);
                    let d = ((vx - cx).powi(2) + (vy - cy).powi(2)).sqrt();
                    if d <= ambient_best {
                        ambient_best = d;
                        ambient_hit = Some(st.mac_address.clone());
                    }
                }
            }
            if let Some(mac) = ambient_hit {
                app.state.ambient_selected = Some(mac.clone());
                app.state.ambient_open = true;
                if let Some(c) = app
                    .state
                    .ambient_stations
                    .iter()
                    .find(|s| s.mac_address == mac)
                    .and_then(|s| s.coords.as_ref())
                {
                    select_nearest_radar(app, c.lat, c.lon);
                }
            } else {
                // 0b) Synoptic station marker: open its observation popup.
                const SYNOPTIC_HIT_PX: f64 = 16.0;
                let mut synoptic_hit: Option<String> = None;
                let mut synoptic_best = SYNOPTIC_HIT_PX;
                if !futurecast_only && app.state.show_synoptic {
                    for st in &app.state.synoptic_stations {
                        if st.source == radar_data::synoptic::StationSource::Metar
                            && !app.state.show_metar
                        {
                            continue;
                        }
                        let Some(c) = &st.coords else { continue };
                        let (vx, vy) = view.lonlat_to_view_px(c.lon, c.lat);
                        let d = ((vx - cx).powi(2) + (vy - cy).powi(2)).sqrt();
                        if d <= synoptic_best {
                            synoptic_best = d;
                            synoptic_hit = Some(st.stid.clone());
                        }
                    }
                }
                if let Some(stid) = synoptic_hit {
                    app.state.synoptic_selected = Some(stid.clone());
                    app.state.synoptic_open = true;
                    if let Some(st) = app
                        .state
                        .synoptic_stations
                        .iter()
                        .find(|s| s.stid == stid)
                        .and_then(|s| s.coords.as_ref())
                    {
                        select_nearest_radar(app, st.lat, st.lon);
                    }
                } else {
                    // 1) Clicking an existing pin opens its label editor.
                    const MARKER_HIT_PX: f64 = 18.0;
                    let mut marker_hit: Option<usize> = None;
                    for (i, m) in app.state.markers.iter().enumerate() {
                        let (vx, vy) = view.lonlat_to_view_px(m.lon, m.lat);
                        if (vx - cx).hypot(vy - cy) <= MARKER_HIT_PX {
                            marker_hit = Some(i);
                            break;
                        }
                    }
                    if let Some(i) = marker_hit {
                        // Seed the persistent draft the popup edits (egui's TextEdit
                        // is immediate-mode — the draft must live in app state).
                        app.state.pending_marker_label = app.state.markers[i].label.clone();
                        app.state.pending_marker = Some(i);
                    } else {
                        let shift = ui.input(|i| i.modifiers.shift);
                        if shift || app.state.add_marker_mode {
                            // 2) Drop a new pin and ask for its label.
                            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
                            app.state.markers.push(crate::state::MapMarker {
                                lat,
                                lon,
                                label: String::new(),
                            });
                            app.state.pending_marker = Some(app.state.markers.len() - 1);
                            app.state.pending_marker_label.clear();
                            app.state.marker_focus_pending = true;
                            app.state.add_marker_mode = false;
                            app.state.persist_markers();
                        } else {
                            // 3) Select the nearest radar site under the pointer.
                            const SITE_HIT_PX: f64 = 14.0;
                            let mut best: Option<(&radar_core::sites::RadarSite, f64)> = None;
                            if !futurecast_only {
                                for site in radar_core::sites::SITES {
                                    let (vx, vy) =
                                        view.lonlat_to_view_px(site.longitude, site.latitude);
                                    let d = ((vx - cx).powi(2) + (vy - cy).powi(2)).sqrt();
                                    if d <= SITE_HIT_PX && best.map_or(true, |(_, bd)| d < bd) {
                                        best = Some((site, d));
                                    }
                                }
                            }
                            if let Some((site, _)) = best {
                                app.state.radar_site_label =
                                    Some((site.id.to_string(), ui.input(|i| i.time) + 3.0));
                                // A site click means "show me this radar":
                                // recenter on it as well as switching the
                                // stream. `select_site` alone left the view
                                // over the previous station, so the new
                                // station's echoes appeared at long range on
                                // what still looked like the old site.
                                app.open_site(site.id);
                            } else if !futurecast_only
                                && app.state.show_lsrs
                                && let Some(r) =
                                    super::reports::lsr_at(&app.state.lsrs, &view, cx, cy)
                            {
                                // 4) A storm-report dot (drawn on top, small precise
                                // target): open its full report.
                                app.state.lsr_detail = Some(r.id.clone());
                            } else if !futurecast_only
                                && app.state.show_totals
                                && super::totals::totals_at(&app.state.totals, &view, cx, cy)
                                    .is_some()
                            {
                                // 5) A station-total dot: the marker is the shortcut,
                                // the window the table. Opening an observation
                                // station's totals must not change which radar is
                                // being watched — the list is already loaded for the
                                // current site, and switching radars made the whole
                                // map jump east when clicking a station near another
                                // site's coverage.
                                app.state.totals_open = true;
                            } else if !futurecast_only {
                                // 6) A warning polygon under the click — inside it, or
                                // on its outline (8 px of reach, so a polygon drawn
                                // under another one stays clickable where they
                                // overlap). Opens its NOAA text and lights it up (site
                                // dots win above: they are small, deliberate targets).
                                // Clicking the same spot again steps to the next
                                // warning in the stack.
                                let (lon, lat) = view.view_px_to_lonlat(cx, cy);
                                let at = egui::pos2(cx as f32, cy as f32);
                                let stack = if super::alerts::showing_live_radar(&app.state) {
                                    super::alerts::warning_stack_at(
                                        app.state.alerts.iter().filter(|w| {
                                            super::alerts::visible_on_map(&app.state, w)
                                        }),
                                        lon,
                                        lat,
                                        |lo, la| view.lonlat_to_view_px(lo, la),
                                        cx,
                                        cy,
                                        WARNING_EDGE_PX,
                                    )
                                } else {
                                    Vec::new()
                                };
                                if !stack.is_empty() {
                                    let ids: Vec<String> =
                                        stack.iter().map(|w| w.id.clone()).collect();
                                    let idx = cycle_pick(app.map_alert_cycle.as_ref(), at, &ids);
                                    let w = stack[idx];
                                    app.state.alert_detail = Some(w.id.clone());
                                    app.state.alerts_focus = Some(w.id.clone());
                                    app.state.alerts_focus_at = ui.input(|i| i.time);
                                    app.map_alert_cycle = Some((at, ids, idx));
                                } else if let Some(idx) =
                                    archive_click_target(app, &view, lon, lat, cx, cy)
                                {
                                    // Historical-warning overlay: clicking one opens
                                    // its archived NWS text (fetched once, on demand);
                                    // the popup carries the radar-at-this-time button.
                                    if let Some(w) = app.state.archive_warnings.get(idx) {
                                        app.state.archive_detail = Some(w.id.clone());
                                    }
                                    app.map_alert_cycle = None;
                                } else {
                                    // Clicked off the warnings: the next click on a
                                    // stack starts from the top of it again.
                                    app.map_alert_cycle = None;
                                    if app.state.show_mcds
                                        && let Some(m) =
                                            super::reports::mcd_at(&app.state.mcds, lon, lat)
                                    {
                                        // Discussion area: open the full SPC text.
                                        app.state.mcd_detail = Some(m.number);
                                    } else if app.state.show_wpc
                                        && let Some((layer, feature)) =
                                            wpc_border_at(app, &view, lon, lat, WPC_EDGE_PX)
                                    {
                                        app.state.wpc_detail = Some((layer, feature));
                                        app.state.wpc_hover = None;
                                        app.state.pwpf_detail = None;
                                    } else if app.state.show_pwpf
                                        && let Some(hit) = pwpf_at(app, lon, lat)
                                    {
                                        // WPC snow/ice band or the ice raster:
                                        // open the in-app explanation popup.
                                        app.state.pwpf_detail = Some(hit);
                                        app.state.pwpf_hover = None;
                                        app.state.wpc_detail = None;
                                    } else if app.state.show_outlook {
                                        // Clicking an SPC outline opens that day's
                                        // forecaster discussion. ALL mode accepts a
                                        // click on any product's outline, and the
                                        // tapped product becomes the legend/detail.
                                        // The outline labels are targets too: a tap
                                        // straight on the text works even where the
                                        // thin line is hard to hit.
                                        let label_hit = app
                                            .state
                                            .outlook_label_hits
                                            .iter()
                                            .find(|h| h.rect.contains(click))
                                            .copied();
                                        if let Some(hit) = label_hit {
                                            if let Some(o) = app
                                                .state
                                                .outlooks
                                                .iter()
                                                .find(|o| {
                                                    o.ty == hit.ty && o.day == app.state.outlook_day
                                                })
                                                .cloned()
                                            {
                                                open_outlook_detail(app, &o, hit.dn);
                                            }
                                        } else if let Some((o, f)) =
                                            outlook_hit(app, &view, lon, lat)
                                        {
                                            let o = o.clone();
                                            let dn = f.dn;
                                            open_outlook_detail(app, &o, dn);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } // closes synoptic else
        } // closes ambient else
    }

    // --- Station hover tooltip ------------------------------------------
    // Hovering a Synoptic station for one second shows a compact observation
    // summary; clicking still opens the full window. The 1 s delay keeps the
    // tooltip from flashing while the pointer sweeps across the map.
    let now = ui.input(|i| i.time);
    // No hover card while a station window is open: the card would sit on
    // top of the window (tooltips are above windows) and overlap it.
    let station_window_open = app.state.synoptic_open || app.state.ambient_open;
    let hover_pos =
        if !futurecast_only && response.hovered() && !response.dragged() && !station_window_open {
            response.hover_pos()
        } else {
            None
        };
    let mut hovered_ambient: Option<String> = None;
    let mut hovered_synoptic: Option<String> = None;
    let mut hovered_radar_site: Option<String> = None;
    if let Some(p) = hover_pos {
        let (hx, hy) = ((p.x - rect.min.x) as f64, (p.y - rect.min.y) as f64);
        if app.state.show_ambient {
            let mut best = 18.0f64;
            for st in &app.state.ambient_stations {
                let Some(c) = &st.coords else { continue };
                let (vx, vy) = view.lonlat_to_view_px(c.lon, c.lat);
                let d = ((vx - hx).powi(2) + (vy - hy).powi(2)).sqrt();
                if d <= best {
                    best = d;
                    hovered_ambient = Some(st.mac_address.clone());
                }
            }
        }
        if hovered_ambient.is_none() && app.state.show_synoptic {
            let mut best = 14.0f64;
            for st in &app.state.synoptic_stations {
                if st.source == radar_data::synoptic::StationSource::Metar && !app.state.show_metar
                {
                    continue;
                }
                let Some(c) = &st.coords else { continue };
                let (vx, vy) = view.lonlat_to_view_px(c.lon, c.lat);
                let d = ((vx - hx).powi(2) + (vy - hy).powi(2)).sqrt();
                if d <= best {
                    best = d;
                    hovered_synoptic = Some(st.stid.clone());
                }
            }
        }
        let mut best_site = 14.0f64;
        for site in radar_core::sites::SITES {
            let (vx, vy) = view.lonlat_to_view_px(site.longitude, site.latitude);
            let d = ((vx - hx).powi(2) + (vy - hy).powi(2)).sqrt();
            if d <= best_site {
                best_site = d;
                hovered_radar_site = Some(site.id.to_string());
            }
        }
    }
    if app.state.radar_site_hover != hovered_radar_site {
        app.state.radar_site_hover = hovered_radar_site;
    }
    if app.state.ambient_hover != hovered_ambient {
        app.state.ambient_hover = hovered_ambient.clone();
        app.state.ambient_hover_at = now;
    }
    if app.state.synoptic_hover != hovered_synoptic {
        app.state.synoptic_hover = hovered_synoptic.clone();
        app.state.synoptic_hover_at = now;
    }
    if let Some(mac) = app.state.ambient_hover.clone() {
        let elapsed = now - app.state.ambient_hover_at;
        if elapsed >= 1.0 {
            if let (Some(st), Some(pointer)) = (
                app.state
                    .ambient_stations
                    .iter()
                    .find(|s| s.mac_address == mac),
                hover_pos,
            ) {
                station_tooltip_area(ui.ctx(), pointer, |ui| ambient_tooltip(ui, st));
            }
        } else {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f32(
                    (1.0 - elapsed).max(0.0) as f32,
                ));
        }
    } else if let Some(stid) = app.state.synoptic_hover.clone() {
        let elapsed = now - app.state.synoptic_hover_at;
        if elapsed >= 1.0 {
            if let (Some(st), Some(pointer)) = (
                app.state.synoptic_stations.iter().find(|s| s.stid == stid),
                hover_pos,
            ) {
                station_tooltip_area(ui.ctx(), pointer, |ui| synoptic_tooltip(ui, st));
            }
        } else {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f32(
                    (1.0 - elapsed).max(0.0) as f32,
                ));
        }
    }

    // Zoom: pinch / ctrl+scroll via zoom_delta(), plain scroll wheel too.
    //
    // IMPORTANT: read the pointer position *before* taking the input lock.
    // Calling `response.hover_pos()` from inside a `ctx.input(..)` closure
    // re-enters egui's Context lock (both go through `Context::write`) and
    // self-deadlocks the frame, starving the next frame's pointer events.
    if response.hovered() {
        // Anchor = pointer position in viewport-relative pixels.
        let pointer = response.hover_pos();
        // The Min-dBZ slider lives in the map's Controls window now; the
        // wheel belongs to the zoom wherever the pointer is over the map.
        let over_min_dbz_bar = false;
        if !over_min_dbz_bar {
            let anchor = pointer
                .map(|p| ((p.x - rect.min.x) as f64, (p.y - rect.min.y) as f64))
                .unwrap_or((rect.width() as f64 / 2.0, rect.height() as f64 / 2.0));
            let (wheel, pinch) = ui
                .ctx()
                .input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let mut z = app.state.view.zoom;
            // Android has no wheel: two-finger gestures can also surface a
            // scroll delta, which must not sneak extra zoom in alongside the
            // pinch. Dampen the raw pinch (touch deltas are much larger than
            // a trackpad's) and cap the per-frame step. 0.45 is about triple
            // the old 0.16 gain, which felt sluggish on phones.
            #[cfg(target_os = "android")]
            let wheel = 0.0;
            #[cfg(target_os = "android")]
            let pinch = (1.0 + (pinch - 1.0) * 0.45).clamp(0.85, 1.15);
            let zd = pinch as f64;
            if zd > 0.0 && (zd - 1.0).abs() > 1e-6 {
                z += zd.log2();
            }
            if wheel != 0.0 {
                z += wheel as f64 * 0.0025;
            }
            if (z - app.state.view.zoom).abs() > f64::EPSILON {
                // Keep the point under the pointer stationary using the post-pan
                // view, and drop any active drag anchor so a simultaneous drag
                // does not snap back to the pre-zoom view.
                let cur_view = app.state.view;
                zoom_view(&mut app.state.view, cur_view, z, anchor);
                app.map_drag_start = None;
            }
        }
    }

    // --- Warning polygons under the pointer -------------------------------
    // Hovering a warning on the map gives the same glow + label as hovering
    // its row in the alerts browser, so a polygon can be identified by
    // pointing at it. Warnings stack — a tornado warning inside the
    // severe-thunderstorm polygon carrying it — so what comes back is an
    // ordered *stack*: the outline nearest the pointer first, then the
    // containing polygons smallest first. Every member glows and is named;
    // the first one is the click target, and clicking the same spot again
    // steps to the next. Only when the map itself is hovered (panel overlays
    // are higher layers, so this goes quiet while the pointer is on them).
    let map_pointer = if crosshair_mode || futurecast_only {
        None
    } else {
        response.hover_pos()
    };
    let mut map_stack: Vec<String> = if (app.state.show_alerts || app.state.show_watches)
        && super::alerts::showing_live_radar(&app.state)
        && !response.dragged()
    {
        map_pointer
            .map(|p| {
                let (cx, cy) = viewport_pos(rect, p);
                let (lon, lat) = view.view_px_to_lonlat(cx, cy);
                super::alerts::warning_stack_at(
                    app.state
                        .alerts
                        .iter()
                        .filter(|w| super::alerts::visible_on_map(&app.state, w)),
                    lon,
                    lat,
                    |lo, la| view.lonlat_to_view_px(lo, la),
                    cx,
                    cy,
                    WARNING_EDGE_PX,
                )
                .into_iter()
                .map(|w| w.id.clone())
                .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    // The click's choice leads while the pointer rests there: after stepping
    // to the next warning in a stack, the highlight and the tooltip should
    // agree with the details that opened.
    if let (Some(p), Some((at, ids, idx))) = (map_pointer, app.map_alert_cycle.as_ref()) {
        let vp = egui::pos2(p.x - rect.min.x, p.y - rect.min.y);
        if ids.as_slice() == map_stack.as_slice()
            && at.distance(vp) <= STACK_CLICK_PX
            && *idx < map_stack.len()
        {
            map_stack.rotate_left(*idx);
        }
    }
    if map_stack.first() != app.state.alerts_map_stack.first() {
        // New warning (or none): restart the tooltip dwell clock.
        app.state.alerts_map_hover_at = ui.input(|i| i.time);
    }
    app.state.alerts_map_stack = map_stack;
    if !app.state.alerts_map_stack.is_empty() && !response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    // Historical-warning overlay hover (the live feed always wins the
    // pointer): dwell, then the tooltip drawn with the layer below.
    let archive_set = super::alerts::archive_display_set(&app.state, archive_overlay_active(app));
    let archive_hover: Option<String> = if !archive_set.is_empty()
        && app.state.alerts_map_stack.is_empty()
        && !response.dragged()
    {
        map_pointer.and_then(|p| {
            let (cx, cy) = viewport_pos(rect, p);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            super::alerts::warning_stack_at(
                archive_set.iter().copied(),
                lon,
                lat,
                |lo, la| view.lonlat_to_view_px(lo, la),
                cx,
                cy,
                WARNING_EDGE_PX,
            )
            .first()
            .map(|w| w.id.clone())
        })
    } else {
        None
    };
    if archive_hover != app.state.archive_hover {
        app.state.archive_hover = archive_hover;
        app.state.archive_hover_at = ui.input(|i| i.time);
    }
    if app.state.archive_hover.is_some() && !response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    // --- Storm reports / discussion areas under the pointer ---------------

    // --- Storm reports / discussion areas under the pointer ---------------
    // Reports are small dots (nearest within reach wins), discussion areas
    // are regions (containment wins); reports take precedence as the smaller
    // target. Both restart their tooltip dwell on change, like warnings.
    let report_hover = if app.state.show_lsrs && !response.dragged() {
        map_pointer.and_then(|p| {
            let (cx, cy) = viewport_pos(rect, p);
            super::reports::lsr_at(&app.state.lsrs, &view, cx, cy).map(|r| r.id.clone())
        })
    } else {
        None
    };
    if report_hover != app.state.lsr_hover {
        app.state.lsr_hover_at = ui.input(|i| i.time);
    }
    app.state.lsr_hover = report_hover;

    let totals_hover =
        if app.state.show_totals && app.state.lsr_hover.is_none() && !response.dragged() {
            map_pointer.and_then(|p| {
                let (cx, cy) = viewport_pos(rect, p);
                super::totals::totals_at(&app.state.totals, &view, cx, cy)
                    .map(|t| t.station_id.clone())
            })
        } else {
            None
        };
    if totals_hover != app.state.totals_hover {
        app.state.totals_hover_at = ui.input(|i| i.time);
    }
    app.state.totals_hover = totals_hover;

    let mcd_hover = if app.state.show_mcds
        && app.state.lsr_hover.is_none()
        && app.state.totals_hover.is_none()
        && !response.dragged()
    {
        map_pointer.and_then(|p| {
            let (cx, cy) = viewport_pos(rect, p);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            super::reports::mcd_at(&app.state.mcds, lon, lat).map(|m| m.number)
        })
    } else {
        None
    };
    if mcd_hover != app.state.mcd_hover {
        app.state.mcd_hover_at = ui.input(|i| i.time);
    }
    app.state.mcd_hover = mcd_hover;
    if (app.state.lsr_hover.is_some()
        || app.state.totals_hover.is_some()
        || app.state.mcd_hover.is_some())
        && !response.dragged()
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    // WPC winter impact *outline* under the pointer. Like the SPC outlines,
    // the fill is background and the border is the target: it gets the
    // pointer icon, a hover card, and a click opens the WSSI detail popup.
    let map_moving = app.radar_view_change_at.elapsed() < std::time::Duration::from_millis(180);
    let wpc_hover_hit = if app.state.show_wpc
        && !app.state.wpc_layers.is_empty()
        && !map_moving
        && !response.dragged()
        && app.state.alerts_map_stack.is_empty()
        && app.state.lsr_hover.is_none()
        && app.state.totals_hover.is_none()
        && app.state.mcd_hover.is_none()
    {
        map_pointer.and_then(|p| {
            let (cx, cy) = viewport_pos(rect, p);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            wpc_border_at(app, &view, lon, lat, WPC_EDGE_PX)
        })
    } else {
        None
    };
    if wpc_hover_hit != app.state.wpc_hover {
        app.state.wpc_hover = wpc_hover_hit;
        app.state.wpc_hover_at = ui.input(|i| i.time);
    }
    if app.state.wpc_hover.is_some() && !response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    // SPC risk area *outline* under the pointer — only when no warning is (a
    // warning is the more specific reading of the same spot). The risk areas
    // cover most of the map, so the emphasis, the tooltip and the click all
    // key off the border.
    let outlook_hover_hit = if wpc_hover_hit.is_none()
        && !map_moving
        && !response.dragged()
        && app.state.alerts_map_stack.is_empty()
        && app.state.lsr_hover.is_none()
        && app.state.totals_hover.is_none()
        && app.state.mcd_hover.is_none()
        && app.state.show_outlook
    {
        map_pointer.and_then(|p| {
            // A label names its own boundary, so hovering the text lights
            // that outline even where the thin line is a few pixels away.
            if let Some(hit) = app
                .state
                .outlook_label_hits
                .iter()
                .find(|h| h.rect.contains(p))
            {
                return app
                    .state
                    .outlooks
                    .iter()
                    .find(|o| o.ty == hit.ty && o.day == app.state.outlook_day)
                    .and_then(|o| o.features.iter().find(|f| f.dn == hit.dn).map(|f| (o, f)));
            }
            let (cx, cy) = viewport_pos(rect, p);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            // Same lookup the click uses. Checking only `state.outlook` here
            // meant a border of any *other* loaded product (ALL mode, or a
            // probability product behind the categorical one) never lit up
            // until a click promoted it into `state.outlook`.
            outlook_hit(app, &view, lon, lat)
        })
    } else {
        None
    };
    let outlook_hover = outlook_hover_hit.map(|(o, f)| (o.ty, f.dn));
    if outlook_hover != app.state.outlook_hover_ty.zip(app.state.outlook_hover) {
        app.state.outlook_hover = outlook_hover.map(|(_, dn)| dn);
        app.state.outlook_hover_ty = outlook_hover.map(|(ty, _)| ty);
        app.state.outlook_hover_at = ui.input(|i| i.time);
    }
    if app.state.outlook_hover.is_some() && !response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    // WPC PWPF band or ice raster under the pointer. The bands are filled
    // areas, so the whole area is the target; the WSSI/SPC outlines above
    // still win when the pointer is on their border.
    let pwpf_hover_hit = if app.state.show_pwpf
        && app.state.wpc_hover.is_none()
        && app.state.outlook_hover.is_none()
        && !map_moving
        && !response.dragged()
        && app.state.alerts_map_stack.is_empty()
        && app.state.lsr_hover.is_none()
        && app.state.totals_hover.is_none()
        && app.state.mcd_hover.is_none()
    {
        map_pointer.and_then(|p| {
            let (cx, cy) = viewport_pos(rect, p);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            pwpf_at(app, lon, lat)
        })
    } else {
        None
    };
    if pwpf_hover_hit != app.state.pwpf_hover {
        app.state.pwpf_hover = pwpf_hover_hit;
        app.state.pwpf_hover_at = ui.input(|i| i.time);
    }
    if app.state.pwpf_hover.is_some() && !response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    // --- Layer 1: basemap tiles ------------------------------------------
    // `TileLayer::paint` uses `ui.cursor().min` as the viewport origin, so
    // give it a child Ui pinned to the map rect. The rect it returns is the
    // viewport rect every later layer must share.
    let tile_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    let tile_resp = app.tiles.paint(&tile_ui, &app.state.view);
    let origin = tile_resp.rect.min;

    let painter = ui.painter_at(tile_resp.rect);
    let view = app.state.view;

    if !futurecast_only {
        // --- Layer 2: range rings (under radar) ----------------------------
        // NOTE: radar site dots + city labels are painted late (after radar,
        // warnings and tracks) so they stay visible on top of radar data.
        draw_range_rings(&painter, origin, &view, app);

        // --- Layer 2.1: GOES satellite ------------------------------------------
        // Under everything radar: the satellite is cloud context, the radar is
        // the measurement.
        draw_goes(&painter, origin, &view, app);

        // --- Layer 2.2: MRMS multi-radar mosaic --------------------------------
        // Under the single-site radar so the local gate detail stays on top; the
        // mosaic is the surroundings' composite and the context layer.
        draw_mrms(&painter, origin, &view, app);
        draw_level3(&painter, origin, &view, app);
        draw_midlevel(&painter, origin, &view, app);
        draw_qpe(&painter, origin, &view, app);
        draw_model_field(&painter, origin, &view, app);

        // --- Layer 2.5: SPC outlook *fills* --------------------------------
        // Under the radar so echoes stay crisp; the outline pass (Layer 3.5)
        // re-draws the risk boundaries over the echoes.
        let _ = draw_outlooks(&painter, origin, &view, app, true);

        // --- Layer 2.55: WPC winter outlook fills ---------------------------
        // Same contract as the SPC fills: translucent areas under the radar,
        // with the impact outlines repainted above the echoes.
        draw_wpc(&painter, origin, &view, app, true);
        // WPC PWPF amount/probability bands (and the ice raster overlay).
        draw_pwpf(&painter, origin, &view, app, true);

        // --- Layer 2.6: county outlines ------------------------------------
        // Painted under the radar return (the user's requested order): county
        // and state lines give the basemap geographic context without chopping
        // up the echoes. Watch areas still outline their own counties on top.
        draw_county_borders(&painter, origin, &view, app);
    }

    // --- Layer 3: radar sweep overlay --------------------------------------
    // Rasterize the current frame's sweep for the selected moment+tilt and
    // paint it as a texture covering the viewport. The texture is cached and
    // only re-rasterized when something that affects pixels changes (frame,
    // moment, tilt, view, opacity) — never per frame.
    if !app.state.show_futurecast
        && let Some(frame) = app.state.current()
    {
        // Derived products are read through the display volume: the column
        // products ride in the frame, SRM comes from the motion-keyed cache.
        // Never render a frame from another station. The ring is cleared on a
        // site switch (see `select_site`), but this guard is what makes the
        // rule hold even if a stale frame survives the switch: its sweeps are
        // georeferenced to the old site, so drawing them here would place the
        // old station's echoes at the new station's coordinates.
        let volume = app
            .state
            .display_volume()
            .filter(|v| v.meta.site_id == app.state.site_id || v.meta.site_id == "UNKNOWN");
        if let (Some(volume), Some(site)) = (volume, radar_core::sites::site(&app.state.site_id)) {
            if let Some(si) =
                volume.sweep_index_for_tilt_moment(app.state.tilt_deg, app.state.moment)
            {
                let sweep = &volume.sweeps[si];
                let startup_site_match =
                    volume.meta.site_id == app.state.site_id || volume.meta.site_id == "UNKNOWN";
                if sweep.moment(app.state.moment).is_some() {
                    // Motion = another re-raster is expected imminently (drag,
                    // playback, or a burst of wheel-zoom steps). Motion frames
                    // rasterize at half resolution (~4x fewer pixels); once
                    // motion stops, the next raster is full resolution. Both
                    // are LINEAR-filtered, so the half-res frame just looks
                    // slightly soft for a moment.
                    //
                    // The burst clock is keyed to *view* changes only: the
                    // raster scale rides in the raster signature below, so
                    // timestamping every signature change would make the
                    // scale flip itself back and forth.
                    {
                        use std::hash::{Hash, Hasher};
                        let mut vh = std::collections::hash_map::DefaultHasher::new();
                        app.state.view.zoom.to_bits().hash(&mut vh);
                        app.state.view.center_lat.to_bits().hash(&mut vh);
                        app.state.view.center_lon.to_bits().hash(&mut vh);
                        app.state.view.width().hash(&mut vh);
                        app.state.view.height().hash(&mut vh);
                        let vsig = vh.finish();
                        if vsig != app.radar_last_view_sig {
                            app.radar_last_view_sig = vsig;
                            app.radar_view_change_at = std::time::Instant::now();
                        }
                    }
                    let burst =
                        app.radar_view_change_at.elapsed() < std::time::Duration::from_millis(150);
                    // Motion includes the 3D pane's camera: while the user
                    // is flying the 3D view, an active playback loop would
                    // otherwise re-raster this pane every 125 ms tick and
                    // spike the UI thread under their fingers.
                    let motion = response.dragged()
                        || burst
                        || app.state.loop_state == crate::state::LoopState::Playing
                            && app.view3d_interact_at.elapsed()
                                < std::time::Duration::from_millis(150);
                    use std::hash::{Hash, Hasher};
                    // Frame content without the view: during a drag the view
                    // changes every pointer frame, but this only changes when
                    // the loop advances or a display setting changes.
                    let mut fh = std::collections::hash_map::DefaultHasher::new();
                    frame.volume_start.timestamp_millis().hash(&mut fh);
                    std::sync::Arc::as_ptr(&volume).hash(&mut fh);
                    app.state.moment.hash(&mut fh);
                    app.state.tilt_deg.to_bits().hash(&mut fh);
                    ((app.state.opacity * 100.0) as u32).hash(&mut fh);
                    app.state.min_dbz.to_bits().hash(&mut fh);
                    app.state.qc_clutter.hash(&mut fh);
                    app.state.qc_attenuation.hash(&mut fh);
                    app.state.qc_bias_db.to_bits().hash(&mut fh);
                    app.state.qc_blockage.hash(&mut fh);
                    let frame_sig = fh.finish();

                    let frame_changed = app
                        .radar_tex
                        .as_ref()
                        .map_or(true, |t| t.frame_sig != frame_sig);
                    // A view gesture still needs radar coverage under the
                    // pointer — without a raster, panning exposes blank areas
                    // until the gesture stops and the layer visibly pops in.
                    // Raster a very coarse frame (~8x fewer pixels) at ~25 fps
                    // during the gesture, then a full-res frame on settle.
                    let gesture_raster = (response.dragged() || burst)
                        && app.radar_last_raster.elapsed() >= std::time::Duration::from_millis(40);
                    // Scrubbing should still animate the radar, but full-res
                    // rasters for every pointer event made the thumb lag.
                    // Raster at ~30 fps on a coarse grid, then sharpen when
                    // the finger lifts.
                    let scrub_raster = app.state.timeline_scrubbing
                        && frame_changed
                        && app.radar_last_raster.elapsed() >= std::time::Duration::from_millis(33);
                    let raster_scale: f32 = if gesture_raster || scrub_raster {
                        0.28
                    } else {
                        1.0
                    };
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    frame_sig.hash(&mut h);
                    app.state.view.zoom.to_bits().hash(&mut h);
                    app.state.view.center_lat.to_bits().hash(&mut h);
                    app.state.view.center_lon.to_bits().hash(&mut h);
                    app.state.view.width().hash(&mut h);
                    app.state.view.height().hash(&mut h);
                    raster_scale.to_bits().hash(&mut h); // scale changes re-raster
                    let sig = h.finish();

                    if app.radar_tex.as_ref().map_or(true, |t| t.sig != sig) {
                        // Gesture throttle: a full-viewport raster is the
                        // app's most expensive op, so during *any* view
                        // gesture — pan, wheel-zoom, timeline — keep the last
                        // raster and redo it once things settle. The stale
                        // raster stays georeferenced by *translating* it with
                        // the drag offset when painting (below), instead of
                        // letting it rubber-band against the moving tiles.
                        //
                        // Normally a drag never rasterizes: the full raster
                        // took 17–30 ms and a half-res raster still took
                        // 6–16 ms, both enough to drop frames while the
                        // pointer is moving. The exception is an active loop:
                        // once per playback frame we allow one half-res raster
                        // so the radar keeps animating under the finger.
                        // Between those frames the stale texture is translated
                        // with the pan, keeping the basemap, radar and pointer
                        // in lockstep.
                        // Coarse rasters keep the layer present throughout a
                        // pan/zoom; the sharp full-res raster lands ~100 ms
                        // after the gesture stops. Timeline scrubbing uses
                        // the same coarse path so the loop previews live.
                        let settling = gesture_raster
                            || scrub_raster
                            || (!response.dragged()
                                && !app.state.timeline_scrubbing
                                && !burst
                                && app.radar_last_raster.elapsed()
                                    >= std::time::Duration::from_millis(100));
                        if settling {
                            let min_dbz = match app.state.moment {
                                radar_core::Moment::Reflectivity
                                | radar_core::Moment::CompositeReflectivity => app.state.min_dbz,
                                _ => f32::NEG_INFINITY, // filter is dBZ-only
                            };
                            // Buffer grid for this raster (full-res, or the
                            // half-res motion grid). The estimator is always
                            // the full display view; the scale says how coarse
                            // the buffer is.
                            let bview = radar_render::scaled_view(&view, raster_scale);
                            let (rw, rh) = (bview.width(), bview.height());

                            // Geometry table: built once per sweep shape and
                            // site, reused across pans, zooms, moment
                            // switches and playback frames (rotated scan
                            // layouts remap rows instead of rebuilding).
                            let mut rows = app.radar_geom.as_ref().and_then(|g| {
                                g.reuse_for(sweep, app.state.moment, site.latitude, site.longitude)
                            });
                            if rows.is_none() {
                                let t0 = std::time::Instant::now();
                                app.radar_geom = Some(radar_render::GateGeometry::build(
                                    sweep,
                                    app.state.moment,
                                    site.latitude,
                                    site.longitude,
                                ));
                                rows = Some(radar_render::RowMap::Identity);
                                log::debug!("radar geometry rebuilt in {:?}", t0.elapsed());
                            }
                            let rows = rows.expect("rows set above");

                            let need = rw * rh * 4;
                            if app.radar_buf.len() != need {
                                app.radar_buf.resize(need, 0);
                            }
                            app.radar_buf.fill(0);
                            let qc_cfg = radar_core::qc::QcConfig {
                                clutter_filter: app.state.qc_clutter,
                                attenuation_correction: app.state.qc_attenuation,
                                bias_db: app.state.qc_bias_db,
                            };
                            let terrain = if app.state.qc_blockage {
                                app.state.qc_terrain.as_deref().map(|grid| {
                                    radar_core::qc::QcTerrain {
                                        grid,
                                        site_lat: site.latitude,
                                        site_lon: site.longitude,
                                        site_elev_m: site.elevation_m,
                                    }
                                })
                            } else {
                                None
                            };
                            let qc_active = app.state.moment == radar_core::Moment::Reflectivity
                                && (qc_cfg.active() || app.state.qc_blockage);
                            let qc_owned: Option<std::sync::Arc<radar_core::Sweep>> = if qc_active {
                                use std::hash::{Hash, Hasher};
                                let mut qh = std::collections::hash_map::DefaultHasher::new();
                                std::sync::Arc::as_ptr(&volume).hash(&mut qh);
                                (sweep as *const radar_core::Sweep as usize).hash(&mut qh);
                                qc_cfg.clutter_filter.hash(&mut qh);
                                qc_cfg.attenuation_correction.hash(&mut qh);
                                qc_cfg.bias_db.to_bits().hash(&mut qh);
                                app.state.qc_blockage.hash(&mut qh);
                                match app.state.qc_terrain.as_ref() {
                                    Some(grid) => std::sync::Arc::as_ptr(grid).hash(&mut qh),
                                    None => 0usize.hash(&mut qh),
                                }
                                let qc_key = qh.finish();
                                if app.qc_cache.as_ref().is_some_and(|(k, _)| *k == qc_key) {
                                    app.qc_cache.as_ref().map(|(_, s)| std::sync::Arc::clone(s))
                                } else {
                                    let (filtered, _) = radar_core::qc::qc_reflectivity_sweep(
                                        &volume, sweep, qc_cfg, terrain,
                                    );
                                    let arc = std::sync::Arc::new(filtered);
                                    app.qc_cache = Some((qc_key, std::sync::Arc::clone(&arc)));
                                    Some(arc)
                                }
                            } else {
                                app.qc_cache = None;
                                None
                            };
                            let draw_sweep = qc_owned.as_deref().unwrap_or(sweep);
                            let t0 = std::time::Instant::now();
                            radar_render::rasterize_sweep_from_geometry_pm(
                                draw_sweep,
                                app.state.moment,
                                app.radar_geom.as_ref().expect("geometry built above"),
                                &rows,
                                &view,
                                app.state.opacity,
                                min_dbz,
                                raster_scale,
                                &mut app.radar_buf,
                            );
                            let color =
                                egui::ColorImage::from_rgba_premultiplied([rw, rh], &app.radar_buf);
                            let (ox0, oy0) = view.origin_px();
                            match &mut app.radar_tex {
                                Some(rt) => {
                                    // Same GPU texture, new pixels: no
                                    // per-frame texture allocation churn.
                                    rt.handle.set(color, egui::TextureOptions::LINEAR);
                                    rt.sig = sig;
                                    rt.frame_sig = frame_sig;
                                    rt.ox = ox0;
                                    rt.oy = oy0;
                                    rt.zoom = view.zoom;
                                    rt.width_px = view.width_px;
                                    rt.height_px = view.height_px;
                                }
                                None => {
                                    let tex = ui.ctx().load_texture(
                                        "stormscope-radar",
                                        color,
                                        egui::TextureOptions::LINEAR,
                                    );
                                    app.radar_tex = Some(crate::app::RadarTex {
                                        handle: tex,
                                        sig,
                                        frame_sig,
                                        ox: ox0,
                                        oy: oy0,
                                        zoom: view.zoom,
                                        width_px: view.width_px,
                                        height_px: view.height_px,
                                    });
                                }
                            }
                            if log::log_enabled!(log::Level::Debug) {
                                log::debug!(
                                    "radar raster {rw}x{rh} (scale {raster_scale}) in {:?}",
                                    t0.elapsed()
                                );
                            }
                            app.radar_last_raster = std::time::Instant::now();
                            app.radar_pending = None;
                            app.radar_raster_count += 1;
                            // Churn guard: every raster is also a full
                            // texture upload, so a signature that oscillates
                            // (something flipping across a threshold — which
                            // is what a display reconfigure can leave behind)
                            // turns the most expensive op into a per-frame
                            // one. Warn rate-limited, so the log names it the
                            // next time the machine feels half-rate.
                            let now = std::time::Instant::now();
                            let rate = prune_raster_times(
                                &mut app.radar_raster_times,
                                now,
                                std::time::Duration::from_secs(1),
                            );
                            // Playback rasters once per data frame by design,
                            // so only *idle* churn is a symptom of something.
                            let playing = app.state.loop_state == crate::state::LoopState::Playing;
                            // Above the throttle's own ceiling (~11/s), so a
                            // trip means the gate was bypassed — not normal
                            // gesture traffic.
                            if !playing
                                && rate > 12
                                && now.saturating_duration_since(app.radar_churn_warn_at)
                                    >= std::time::Duration::from_secs(2)
                            {
                                app.radar_churn_warn_at = now;
                                log::warn!(
                                    "radar raster churn: {rate}/s (dragged={}, burst={burst}, motion={motion}) — a value is oscillating",
                                    response.dragged(),
                                );
                            }
                        } else {
                            app.radar_pending = Some(sig);
                            ui.ctx()
                                .request_repaint_after(std::time::Duration::from_millis(50));
                        }
                    }
                    if let Some(rt) = &app.radar_tex {
                        let uv =
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                        if rt.sig == sig {
                            // Current view: draw in place (a motion raster is
                            // stretched to the viewport rect for free).
                            painter.image(rt.handle.id(), tile_resp.rect, uv, egui::Color32::WHITE);
                            if startup_site_match {
                                app.state.startup_radar_visible = true;
                            }
                        } else {
                            // Stale under the gesture throttle: show it
                            // georeferenced instead of blanking. A pan is a
                            // pure translation and a zoom is a pure scale
                            // (mercator doubles per level: 256·2^zoom), so
                            // the same raster maps to screen as
                            //     p1 = s·(p0 + o0) − o1,   s = 2^(z_now − z_raster)
                            // where o is `origin_px()` in each zoom's units.
                            // At s = 1 that is exactly the old pan-shift.
                            //
                            // This is what keeps wheel-zoom from flickering:
                            // the old code skipped any raster whose zoom was
                            // stale ("translation would be scale-wrong"), so
                            // between throttle ticks the radar was simply not
                            // drawn — and zooming blanked the layer 10–46
                            // times a second. The image is LINEAR, so an
                            // intermediate frame is a touch soft — the same
                            // trade the half-res motion frame makes — and the
                            // fresh raster lands within 100 ms.
                            let s = 2f64.powf(view.zoom - rt.zoom);
                            let (ox_now, oy_now) = view.origin_px();
                            let min = egui::pos2(
                                (tile_resp.rect.min.x as f64 + s * rt.ox - ox_now) as f32,
                                (tile_resp.rect.min.y as f64 + s * rt.oy - oy_now) as f32,
                            );
                            let size = egui::vec2(
                                (rt.width_px as f64 * s) as f32,
                                (rt.height_px as f64 * s) as f32,
                            );
                            painter.image(
                                rt.handle.id(),
                                egui::Rect::from_min_size(min, size),
                                uv,
                                egui::Color32::WHITE,
                            );
                            if startup_site_match {
                                app.state.startup_radar_visible = true;
                            }
                        }
                    }
                }
            }
        }
    }

    // --- Layer 3.3: HRRR FutureCast ---------------------------------------
    // When FutureCast is on it replaces the live radar sweep (that is a
    // forecast loop, not a live layer). In forecast-only mode every other
    // map overlay is suppressed.
    draw_futurecast(&painter, origin, &view, app);

    if !futurecast_only {
        // --- Layer 3.4: the 0 °C level -------------------------------------
        draw_melting_layer(&painter, origin, &view, app);

        // --- Layer 3.5: SPC outlook *outlines* over the radar -------------
        // Only the risk boundaries, so they stay legible across rain echoes.
        app.state.outlook_label_hits = draw_outlooks(&painter, origin, &view, app, false);
        // WPC WSSI impact outlines: same layer position as the SPC outlines.
        draw_wpc(&painter, origin, &view, app, false);
        draw_pwpf(&painter, origin, &view, app, false);

        // A derived product that is still being computed (SRM follows the
        // motion sliders) says so, instead of leaving a bare basemap.
        if app.state.moment == radar_core::Moment::StormRelativeVelocity
            && app.state.display_volume().is_none()
        {
            painter.text(
                tile_resp.rect.center(),
                egui::Align2::CENTER_CENTER,
                "deriving SRM…",
                egui::FontId::proportional(13.0),
                egui::Color32::from_gray(160),
            );
        }

        // --- Mesoscale discussion areas (broad layer, under warnings) -----
        super::reports::draw_mcds(&painter, origin, &view, app);

        // --- Layer 4: warning polygons ------------------------------------
        draw_warnings(&painter, origin, &view, app);
        draw_archive_warnings(&painter, origin, &view, app);
    }

    // --- Derived storm tracks (cell arrows + 30-min nowcast) ---------------
    // Recomputing track and rotation fields for every scrub tick was the
    // expensive part of dragging the timeline (especially as more frames
    // arrived). Keep the last result while the thumb moves, then refresh the
    // current pair when the finger lifts. The radar raster itself still
    // animates during the scrub.
    if !futurecast_only {
        if !app.state.timeline_scrubbing {
            update_tracks(app);
            update_marker_etas(app);
            update_severe_layers(app);
        }
        if app.state.show_tracks {
            draw_tracks(&painter, origin, &view, app);
        }
        if app.state.show_rotation {
            draw_rotation_signatures(&painter, origin, &view, app);
        }
        if app.state.show_hail_cores {
            draw_hail_cores(&painter, origin, &view, app);
        }

        // --- GOES GLM lightning (above radar/warnings/tracks) -------------
        if app.state.show_lightning {
            draw_lightning(&painter, origin, &view, app);
        }

        // --- Radar sites (above radar/warnings/tracks) ---------------------
        // The basemap keeps its own city and county names; no duplicate
        // label layer is drawn on top.
        draw_sites(&painter, origin, &view, app, ui.ctx());

        // --- Synoptic (Mesowest) stations ---------------------------------
        if app.state.show_synoptic {
            draw_synoptic_stations(&painter, origin, &view, app);
        }
    }

    if !futurecast_only {
        // --- Ambient Weather: my personal station -------------------------
        if app.state.show_ambient {
            draw_ambient_stations(&painter, origin, &view, app);
        }

        // --- AI marks: suspected tornado, hail core, updraft --------------
        draw_ai_annotations(&painter, origin, &view, app);

        // --- Storm report dots (small precise targets, on top) ------------
        super::reports::draw_lsrs(&painter, origin, &view, app);

        // --- Station totals: diamonds with their strongest number ---------
        super::totals::draw_totals(&painter, origin, &view, app);

        // --- Android dBZ touch crosshair ----------------------------------
        let dbz_finger = if app.state.dbz_crosshair
            && (response.is_pointer_button_down_on() || response.dragged())
        {
            response.interact_pointer_pos()
        } else {
            None
        };
        draw_dbz_crosshair(&painter, tile_resp.rect, &view, app, dbz_finger);
    }

    // --- FutureCast's big valid-time card ----------------------------------
    // The bottom strip is a compact transport control; the exact valid
    // time/day belongs on the map where it cannot be missed. This is exactly
    // the forecast-only view, so keep it visible (the function no-ops when
    // FutureCast is off).
    draw_futurecast_valid_time(&painter, tile_resp.rect, app);

    // --- Measure tool line + draggable blue bubble (topmost) ---------------
    if app.state.measure_mode && !futurecast_only {
        draw_measure(&painter, origin, &view, app);
    } else {
        app.state.measure_bubble_rect = None;
    }

    // --- Top-center badge row: scan mode, scan age, alerts ---------------
    // Secondary panes and the multi-pane layout draw this once from the app
    // rail instead, so it never belongs to a particular pane. Fullscreen
    // hides the whole row, but a long-resume catch-up still gets its strip:
    // that is the one thing that explains a stale frame.
    if !app.is_secondary && app.state.radar_panes <= 1 {
        if app.state.fullscreen {
            draw_resume_catchup_in_fullscreen(ui, tile_resp.rect, app);
        } else {
            draw_top_badges(ui, &painter, tile_resp.rect, app);
        }
    }

    // Brief "what is this" tooltips after resting for a second: warnings
    // anywhere inside, SPC risk areas only when the pointer is on the outline
    // (clicking it opens the full discussion).
    // --- Hover probe: the value under the pointer --------------------------
    // Compute it before the tooltips: over an actual echo the data readout
    // wins, or a warning tooltip covers the dBZ the user is trying to read.
    let probe = if !futurecast_only
        && !cfg!(target_os = "android")
        && app.state.map_probe
        && !crosshair_mode
        && !response.dragged()
        && !app.state.measure_mode
    {
        response.hover_pos().and_then(|p| {
            let site = radar_core::sites::site(&app.state.site_id)?;
            let volume = app.state.display_volume()?;
            let melting_volume = app
                .state
                .display_volume_for(radar_core::Moment::MeltingLayer);
            let (cx, cy) = viewport_pos(rect, p);
            let (lon, lat) = view.view_px_to_lonlat(cx, cy);
            let min_value = match app.state.moment {
                radar_core::Moment::Reflectivity | radar_core::Moment::CompositeReflectivity => {
                    app.state.min_dbz
                }
                _ => f32::NEG_INFINITY,
            };
            map_probe_at(
                &volume,
                melting_volume.as_deref(),
                app.state.moment,
                app.state.tilt_deg,
                site.latitude,
                site.longitude,
                lat,
                lon,
                min_value,
                app.state.show_melting_layer,
            )
            .map(|read| (p, read))
        })
    } else {
        None
    };
    let over_echo = probe.as_ref().is_some_and(|(_, read)| read.value.is_some());

    // Polygon/report tooltips only when the pointer is not on an echo: the
    // probe is what the user is reading there. Moving off the echo (or
    // turning the probe off) restores the warning box.
    if !futurecast_only && !over_echo {
        warning_hover_tooltip(ui, &response, app);
        wpc_hover_tooltip(ui, &response, app);
        pwpf_hover_tooltip(ui, &response, app);
        super::reports::lsr_hover_tooltip(ui, &response, app);
        super::reports::mcd_hover_tooltip(ui, &response, app);
        super::totals::totals_hover_tooltip(ui, &response, app);
        outlook_hover_tooltip(ui, &response, app);
    }
    if let Some((p, read)) = probe {
        let lines = read.lines(app.state.moment);
        draw_probe_plate(
            &painter,
            p,
            &lines,
            tile_resp.rect,
            app.sidebar_scale.max(0.5),
        );
    }

    // --- The device's own position ---------------------------------------
    // Drawn after every layer, probe plate and label so the blue "You" dot
    // is never buried by echoes, warnings, sites, annotations or reports.
    draw_gps_position(&painter, origin, &view, app);

    // --- User-placed pins: the topmost map marks --------------------------
    // Painted last, after stations, totals, reports, AI annotations and the
    // GPS dot, so a custom marker and its pill are never buried by another
    // layer's label (for example a station-total tag sitting on the same
    // airport/radar site). Only the measure tool draws above them.
    draw_markers(&painter, origin, &view, app);

    // Label editor popup for the selected/new marker (drawn in its own
    // egui layer; lives here so it has the map context).
    marker_popup(ui, app);

    // Keep animating while a loop is playing (tiles may also arrive async).
    if app.state.loop_state == crate::state::LoopState::Playing {
        ui.ctx().request_repaint();
    }
    response
}

/// Format a radar moment's numeric value with precision appropriate to its
/// scale (e.g. two decimals for CC, one for ZDR/KDP/snowfall/melting layer).
pub(super) fn format_moment_value(moment: radar_core::Moment, value: f32) -> String {
    if let Some(label) = moment.value_label(value) {
        return format!("{} {label}", moment.label());
    }
    let num = match moment {
        radar_core::Moment::CorrelationCoefficient => format!("{value:.2}"),
        radar_core::Moment::DifferentialReflectivity
        | radar_core::Moment::SpecificDifferentialPhase
        | radar_core::Moment::SnowRate
        | radar_core::Moment::MeltingLayer => format!("{value:.1}"),
        _ => format!("{value:.0}"),
    };
    let unit = moment.unit();
    if unit.is_empty() {
        format!("{} {num}", moment.label())
    } else {
        format!("{} {num} {unit}", moment.label())
    }
}

/// What the map's hover probe reads at one point: the displayed product's
/// value in the gate the pixel falls in (raw, like the pixel — no
/// interpolation), the beam that sampled it, the ground geometry, and — for
/// reflectivity-like products, where a column maximum means a hail core or a
/// storm top rather than a mixed-unit number — the strongest cut in the
/// column.
struct MapProbe {
    /// The displayed product's value under the pointer, when there is an
    /// echo drawn there (the probe's original subject).
    value: Option<f32>,
    /// For snowfall rate: the reflectivity (dBZ) at the same gate, so the
    /// winter probe shows both in/h and the dBZ it came from.
    dbz: Option<f32>,
    /// Cut the value came from (degrees).
    elev_deg: f32,
    /// Beam height of that cut at the point (km).
    height_km: f32,
    /// Ground distance from the radar (km) and bearing (degrees).
    range_km: f64,
    bearing_deg: f64,
    /// `(value, height km)` of the strongest cut in the column.
    column_max: Option<(f32, f32)>,
    /// The 0 °C level (melting-layer height, kft) at this column, when the
    /// overlay is on and the product has a value there. Read independently
    /// of the selected product: the overlay is on screen, so it answers.
    melting_kft: Option<f32>,
}

impl MapProbe {
    /// The lines the hover plate shows, in the pane's units: the value and
    /// its tilt, then beam height in k ft and distance in miles with a
    /// compass bearing, then the column maximum when there is one.
    fn lines(&self, moment: radar_core::Moment) -> Vec<String> {
        let unit = moment.unit();
        let mut out = Vec::with_capacity(4);
        if let Some(value) = self.value {
            let value_text = format_moment_value(moment, value);
            out.push(format!("{value_text} · {:.1}°", self.elev_deg));
            if moment == radar_core::Moment::SnowRate
                && let Some(dbz) = self.dbz
            {
                out.push(format!("REF {dbz:.0} dBZ"));
            }
            out.push(format!(
                "{:.1}k ft · {} {}",
                self.height_km * radar_render::FT_PER_KM / 1000.0,
                format_miles(self.range_km * 0.621_371),
                compass16(self.bearing_deg)
            ));
            if let Some((v, h)) = self.column_max {
                out.push(format!(
                    "column max {v:.0} {unit} @ {:.1}k ft",
                    h * radar_render::FT_PER_KM / 1000.0
                ));
            }
        } else if self.melting_kft.is_some() {
            // No echo at the gate, but the overlay is on and it has a value:
            // the level is the readout, and where it is completes the line.
            out.push(format!(
                "{} {}",
                format_miles(self.range_km * 0.621_371),
                compass16(self.bearing_deg)
            ));
        }
        if let Some(kft) = self.melting_kft {
            out.push(format!("0 °C level {kft:.1}k ft"));
        }
        out
    }
}

/// Read one moment at a ground point, for the map's hover probe.
///
/// `None` — no readout — unless the point is **over an echo**, by exactly the
/// rule the rasterizer draws with: a gate with data whose value clears both
/// the color table's floor and the map's Min dBZ filter and that the table
/// does not render transparent. A probe over blank ground is noise; the
/// readout only appears where a pixel actually is.
///
/// The gate is the one the pixel falls in (nearest ray, containing range
/// bin), so the readout is what the map is actually showing rather than a
/// smoothed value; the beam height comes from the 4/3-earth model at the
/// point's ground range, and the slant range used to pick the gate is that
/// height plus the ground range.
#[allow(clippy::too_many_arguments)]
fn map_probe_at(
    volume: &radar_core::Volume,
    melting_volume: Option<&radar_core::Volume>,
    moment: radar_core::Moment,
    tilt_deg: f32,
    site_lat: f64,
    site_lon: f64,
    lat: f64,
    lon: f64,
    min_value: f32,
    want_melting: bool,
) -> Option<MapProbe> {
    let range_km = radar_render::surface_distance_m(site_lon, site_lat, lon, lat) / 1000.0;
    let bearing_deg = radar_render::initial_bearing_deg(site_lon, site_lat, lon, lat);
    let elevation = |s: &radar_core::Sweep| {
        if s.elevation_measured_deg.is_finite() && s.elevation_measured_deg != 0.0 {
            s.elevation_measured_deg
        } else {
            s.elevation_deg
        }
    };
    let table = radar_render::ColorTable::for_moment(moment);
    let mut elev_deg = tilt_deg;
    let mut height_km = radar_core::sampling::beam_height_km(range_km as f32, elev_deg);
    let value = volume
        .sweep_index_for_tilt_moment(tilt_deg, moment)
        .and_then(|si| {
            let sweep = &volume.sweeps[si];
            let md = sweep.moment(moment)?;
            elev_deg = elevation(sweep);
            height_km = radar_core::sampling::beam_height_km(range_km as f32, elev_deg);
            let slant_km = (range_km as f32).hypot(height_km);
            let ray =
                radar_core::sampling::nearest_ray_index(&sweep.azimuths_deg, bearing_deg as f32)?;
            let gate = radar_core::sampling::gate_index_at_slant(md, slant_km)?;
            // The rasterizer's rule for "this pixel is drawn": the color table's
            // own floor, the Min dBZ filter, and the table's alpha at that value.
            // Below any of them the map shows basemap, so there is no echo value.
            md.value(ray, gate).filter(|v| {
                let thresh = table.range().0.max(min_value);
                v.is_finite() && *v >= thresh && table.map(*v)[3] != 0
            })
        });

    // Snowfall rate is derived from the lowest reflectivity cut. Show that
    // native dBZ too, so the probe answers both "how hard is it snowing?"
    // and "what is the echo doing?" without switching products.
    let dbz = if moment == radar_core::Moment::SnowRate {
        volume
            .sweeps
            .iter()
            .filter(|sweep| sweep.moment(radar_core::Moment::Reflectivity).is_some())
            .min_by(|a, b| {
                elevation(a)
                    .partial_cmp(&elevation(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .and_then(|sweep| {
                let md = sweep.moment(radar_core::Moment::Reflectivity)?;
                let elev = elevation(sweep);
                let h = radar_core::sampling::beam_height_km(range_km as f32, elev);
                let slant = (range_km as f32).hypot(h);
                let ray = radar_core::sampling::nearest_ray_index(
                    &sweep.azimuths_deg,
                    bearing_deg as f32,
                )?;
                let gate = radar_core::sampling::gate_index_at_slant(md, slant)?;
                md.value(ray, gate).filter(|v| v.is_finite())
            })
    } else {
        None
    };

    // The 0 °C overlay answers on hover whatever product is selected: it is
    // on screen, so it should be readable without switching to MELT.
    let melting_kft = if want_melting {
        melting_volume
            .unwrap_or(volume)
            .sweeps
            .iter()
            .find(|s| s.moment(radar_core::Moment::MeltingLayer).is_some())
            .and_then(|s| {
                let md = s.moment(radar_core::Moment::MeltingLayer)?;
                let elev = elevation(s);
                let h = radar_core::sampling::beam_height_km(range_km as f32, elev);
                let slant = (range_km as f32).hypot(h);
                let ray =
                    radar_core::sampling::nearest_ray_index(&s.azimuths_deg, bearing_deg as f32)?;
                let gate = radar_core::sampling::gate_index_at_slant(md, slant)?;
                md.value(ray, gate)
            })
    } else {
        None
    };
    if value.is_none() && melting_kft.is_none() {
        return None;
    }

    // The strongest cut in the column, for the products where that reads as
    // "hail core / storm top" rather than a mixed-unit number.
    let column_max = if matches!(
        moment,
        radar_core::Moment::Reflectivity | radar_core::Moment::CompositeReflectivity
    ) {
        let mut best: Option<(f32, f32)> = None;
        for sweep in &volume.sweeps {
            let Some(md) = sweep.moment(moment) else {
                continue;
            };
            let elev = elevation(sweep);
            let h = radar_core::sampling::beam_height_km(range_km as f32, elev);
            let slant = (range_km as f32).hypot(h);
            let Some(ray) =
                radar_core::sampling::nearest_ray_index(&sweep.azimuths_deg, bearing_deg as f32)
            else {
                continue;
            };
            let Some(gate) = radar_core::sampling::gate_index_at_slant(md, slant) else {
                continue;
            };
            if let Some(v) = md.value(ray, gate) {
                if best.is_none_or(|(bv, _)| v > bv) {
                    best = Some((v, h));
                }
            }
        }
        best
    } else {
        None
    };

    Some(MapProbe {
        value,
        dbz,
        elev_deg,
        height_km,
        range_km,
        bearing_deg,
        column_max,
        melting_kft,
    })
}

/// Hover plate: the probe's lines on a translucent black plate so they stay
/// readable over bright echoes (the same treatment the 3D probe's readout
/// gets), clamped inside the map.
fn draw_probe_plate(
    painter: &egui::Painter,
    at: egui::Pos2,
    lines: &[String],
    map_rect: egui::Rect,
    scale: f32,
) {
    let text = lines.join("\n");
    let galley = painter.layout(
        text,
        egui::FontId::proportional(11.5 * scale),
        egui::Color32::from_rgb(235, 240, 245),
        map_rect.width() - 40.0,
    );
    let pad = egui::vec2(7.0, 5.0) * scale;
    let size = galley.size() + pad * 2.0;
    let at = egui::pos2(
        (at.x + 16.0)
            .min(map_rect.max.x - size.x - 6.0)
            .max(map_rect.min.x + 6.0),
        (at.y + 14.0)
            .min(map_rect.max.y - size.y - 6.0)
            .max(map_rect.min.y + 6.0),
    );
    let plate = egui::Rect::from_min_size(at, size);
    painter.rect_filled(plate, 4.0 * scale, egui::Color32::from_black_alpha(210));
    painter.rect_stroke(
        plate,
        4.0 * scale,
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(46)),
        egui::StrokeKind::Inside,
    );
    painter.galley(at + pad, galley, egui::Color32::WHITE);
}

/// Move the view center so the map content follows a drag of (dx, dy) px.
pub(super) fn pan_view(dst: &mut MapView, cur: MapView, dx: f64, dy: f64) {
    // Dragging right moves content right -> center moves left in world px.
    let (cx, cy) = radar_render::lonlat_to_merc_px(cur.center_lon, cur.center_lat, cur.zoom);
    let (lon, lat) = radar_render::merc_px_to_lonlat(cx - dx, cy - dy, cur.zoom);
    dst.center_lon = lon;
    dst.center_lat = lat.clamp(-85.0, 85.0);
}

/// Zoom to `new_zoom` keeping the geo point under `anchor` (viewport px)
/// stationary.
pub(super) fn zoom_view(dst: &mut MapView, cur: MapView, new_zoom: f64, anchor: (f64, f64)) {
    let new_zoom = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    // Geo point currently under the anchor...
    let (lon, lat) = cur.view_px_to_lonlat(anchor.0, anchor.1);
    // ...its world (Mercator) position at the new zoom...
    let (ax, ay) = radar_render::lonlat_to_merc_px(lon, lat, new_zoom);
    // ...which pins the new view center: after the zoom the anchor pixel must
    // still show that same geo point, so center = point - anchor + halfsize.
    // Deriving the anchor from a probe position instead double-counts the
    // offset and sends the view far off-target.
    let half_w = cur.width() as f64 / 2.0;
    let half_h = cur.height() as f64 / 2.0;
    let (cx, cy) =
        radar_render::merc_px_to_lonlat(ax - anchor.0 + half_w, ay - anchor.1 + half_h, new_zoom);
    dst.zoom = new_zoom;
    dst.center_lon = cx;
    dst.center_lat = cy.clamp(-85.0, 85.0);
}

/// Snap radius (viewport px) for measurement endpoints onto manual markers
/// (preferred) and radar sites.
const MEASURE_SNAP_PX: f64 = 16.0;
/// Grab radius (viewport px) for dragging a measurement endpoint pin.
const ENDPOINT_HIT_PX: f64 = 14.0;
/// Default bubble perch above the A–B midpoint, screen px.
const BUBBLE_HOME: (f32, f32) = (0.0, -36.0);

/// Viewport-relative position of a screen point (same frame of reference as
/// every overlay layer).
fn viewport_pos(rect: egui::Rect, p: egui::Pos2) -> (f64, f64) {
    ((p.x - rect.min.x) as f64, (p.y - rect.min.y) as f64)
}

/// Snap a viewport position onto the nearest manual marker (preferred) or
/// radar site within [`MEASURE_SNAP_PX`]; otherwise the raw geo position.
/// Points are (lon, lat) pairs so the helper stays pure and testable.
fn snap_measure_point(
    view: &MapView,
    markers: &[(f64, f64)],
    sites: &[(f64, f64)],
    cx: f64,
    cy: f64,
) -> (f64, f64) {
    let mut best: Option<((f64, f64), f64)> = None;
    let mut consider = |lon: f64, lat: f64| {
        let (vx, vy) = view.lonlat_to_view_px(lon, lat);
        let d = (vx - cx).hypot(vy - cy);
        if d <= MEASURE_SNAP_PX && best.map_or(true, |(_, bd)| d < bd) {
            best = Some(((lon, lat), d));
        }
    };
    // Markers first: strict `<` keeps them preferred on ties.
    for &(lon, lat) in markers {
        consider(lon, lat);
    }
    for &(lon, lat) in sites {
        consider(lon, lat);
    }
    best.map(|(p, _)| p)
        .unwrap_or_else(|| view.view_px_to_lonlat(cx, cy))
}

/// Which measurement endpoint (if any) sits under a viewport position.
/// A wins ties, so a fresh click (A == B) grows the line from there.
fn endpoint_hit(
    view: &MapView,
    a: Option<(f64, f64)>,
    b: Option<(f64, f64)>,
    cx: f64,
    cy: f64,
) -> Option<MeasureEnd> {
    let mut hit = None;
    let mut best = ENDPOINT_HIT_PX;
    for (end, pt) in [(MeasureEnd::A, a), (MeasureEnd::B, b)] {
        if let Some((lon, lat)) = pt {
            let (vx, vy) = view.lonlat_to_view_px(lon, lat);
            let d = (vx - cx).hypot(vy - cy);
            if d < best {
                best = d;
                hit = Some(end);
            }
        }
    }
    hit
}

/// Measure-mode pointer handling: bubble drag > endpoint drag > fresh line;
/// plain click toggles the bubble open or (re-)anchors A. Panning stays off
/// while this runs (gated at the call site).
fn measure_interaction(
    rect: egui::Rect,
    response: &egui::Response,
    view: MapView,
    app: &mut StormApp,
) {
    let markers: Vec<(f64, f64)> = app.state.markers.iter().map(|m| (m.lon, m.lat)).collect();
    let sites: Vec<(f64, f64)> = radar_core::sites::SITES
        .iter()
        .map(|s| (s.longitude, s.latitude))
        .collect();
    let snap = |cx: f64, cy: f64| snap_measure_point(&view, &markers, &sites, cx, cy);

    // 1) Drag start: bubble drag > endpoint drag > fresh line from press.
    if response.drag_started() {
        if let Some(press) = response.interact_pointer_pos() {
            let (cx, cy) = viewport_pos(rect, press);
            let in_bubble = app
                .state
                .measure_bubble_rect
                .map_or(false, |r| r.expand(4.0).contains(press));
            if in_bubble {
                app.state.measure_drag = Some(MeasureDrag::Label);
            } else if let Some(end) =
                endpoint_hit(&view, app.state.measure_a, app.state.measure_b, cx, cy)
            {
                app.state.measure_drag = Some(MeasureDrag::End(end));
            } else {
                let p = snap(cx, cy);
                app.state.measure_a = Some(p);
                app.state.measure_b = Some(p);
                app.state.measure_drag = Some(MeasureDrag::End(MeasureEnd::B));
                app.state.measure_label_offset = None; // fresh line, home the bubble
            }
        }
    }

    // 2) Drag in progress: move the grabbed endpoint (snapping) or slide the
    // bubble by the drag delta (delta, not absolute: no jump on grab).
    if response.dragged() {
        match app.state.measure_drag {
            Some(MeasureDrag::End(end)) => {
                if let Some(hp) = response
                    .interact_pointer_pos()
                    .or_else(|| response.hover_pos())
                {
                    let (cx, cy) = viewport_pos(rect, hp);
                    let p = snap(cx, cy);
                    match end {
                        MeasureEnd::A => app.state.measure_a = Some(p),
                        MeasureEnd::B => app.state.measure_b = Some(p),
                    }
                }
            }
            Some(MeasureDrag::Label) => {
                let d = response.drag_delta();
                if d != egui::Vec2::ZERO {
                    let (ox, oy) = app.state.measure_label_offset.unwrap_or(BUBBLE_HOME);
                    app.state.measure_label_offset = Some((ox + d.x, oy + d.y));
                }
            }
            None => {}
        }
    }

    if response.drag_stopped() {
        app.state.measure_drag = None;
    }

    // 3) Plain click: bubble tap toggles expand, else (re-)anchor A.
    if response.clicked() {
        if let Some(cp) = response.interact_pointer_pos() {
            let bubble_tap = app
                .state
                .measure_bubble_rect
                .map_or(false, |r| r.expand(4.0).contains(cp));
            if bubble_tap {
                app.state.measure_expanded = !app.state.measure_expanded;
            } else {
                let (cx, cy) = viewport_pos(rect, cp);
                let p = snap(cx, cy);
                app.state.measure_a = Some(p);
                if app.state.measure_b.is_none() {
                    app.state.measure_b = Some(p);
                }
            }
        }
    }
}

/// Miles readout for the bubble (RadarScope shows statute miles).
pub(super) fn format_miles(miles: f64) -> String {
    if miles < 100.0 {
        format!("{miles:.1} mi")
    } else {
        format!("{miles:.0} mi")
    }
}

/// HRRR 500 mb wind speed wash, height contours and wind barbs.
fn draw_midlevel(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &mut StormApp) {
    if !app.state.show_midlevel || app.state.show_futurecast {
        return;
    }
    let Some(run) = app.state.midlevel.clone() else {
        return;
    };
    if run.frames.is_empty() {
        return;
    }
    let idx = app.state.midlevel_frame.min(run.frames.len() - 1);
    let frame = &run.frames[idx];
    let texture = midlevel_texture(app, painter.ctx(), frame);
    let (x0, y0) = view.lonlat_to_view_px(frame.west, frame.north);
    let (x1, y1) = view.lonlat_to_view_px(frame.east, frame.south);
    let rect = egui::Rect::from_min_max(
        egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
        egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
    );
    let alpha = (app.state.midlevel_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    painter.image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::from_white_alpha(alpha),
    );

    // While the map is being dragged or zoomed, paint only the speed wash.
    // Contour extraction and thousands of contour/barbs draw calls are what
    // made the overlay feel heavy; both return as soon as the map settles.
    let moving = app.radar_view_change_at.elapsed() < std::time::Duration::from_millis(180);
    if !moving {
        // Height contours are expensive to extract from a 640×354 grid. Cache
        // the grid-space segments per frame: animation frames reuse them, and
        // the cache is invalidated by the frame pointer.
        let frame_key = frame as *const radar_data::MidLevelFrame as usize;
        if app.state.midlevel_contours.as_ref().map(|(k, _)| *k) != Some(frame_key) {
            let mut levels = Vec::new();
            for dam in (480..=600).step_by(6) {
                let segs = radar_render::contour::contour_segments(
                    frame.width,
                    frame.height,
                    &frame.height_m,
                    dam as f32 * 10.0,
                );
                levels.push((dam as i16, segs));
            }
            app.state.midlevel_contours = Some((frame_key, levels));
        }
        let mut label_cells = 0usize;
        if let Some((_, contours)) = app.state.midlevel_contours.as_ref() {
            for (dam, segs) in contours {
                for [a, b] in segs {
                    let (alon, alat) = radar_data::midlevel::grid_lonlat(frame, a.0, a.1);
                    let (blon, blat) = radar_data::midlevel::grid_lonlat(frame, b.0, b.1);
                    let (ax, ay) = view.lonlat_to_view_px(alon, alat);
                    let (bx, by) = view.lonlat_to_view_px(blon, blat);
                    painter.line_segment(
                        [
                            egui::pos2(origin.x + ax as f32, origin.y + ay as f32),
                            egui::pos2(origin.x + bx as f32, origin.y + by as f32),
                        ],
                        egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied(245, 248, 255, 190),
                        ),
                    );
                    label_cells += 1;
                    if label_cells % 97 == 0 {
                        let mx = (ax + bx) as f32 * 0.5;
                        let my = (ay + by) as f32 * 0.5;
                        painter.text(
                            egui::pos2(origin.x + mx, origin.y + my),
                            egui::Align2::CENTER_CENTER,
                            format!("{dam}"),
                            egui::FontId::monospace(9.0),
                            egui::Color32::from_rgba_unmultiplied(245, 248, 255, 220),
                        );
                    }
                }
            }
        }

        let step = 34usize;
        for gy in (step..frame.height.saturating_sub(step)).step_by(step) {
            for gx in (step..frame.width.saturating_sub(step)).step_by(step) {
                let i = gy * frame.width + gx;
                let (Some(u), Some(v), Some(kt)) = (
                    frame.u_ms.get(i).copied().filter(|v| v.is_finite()),
                    frame.v_ms.get(i).copied().filter(|v| v.is_finite()),
                    frame.speed_kt.get(i).copied().filter(|v| v.is_finite()),
                ) else {
                    continue;
                };
                if kt < 10.0 {
                    continue;
                }
                let (lon, lat) = radar_data::midlevel::grid_lonlat(frame, gx as f32, gy as f32);
                let (vx, vy) = view.lonlat_to_view_px(lon, lat);
                draw_wind_barb(
                    painter,
                    egui::pos2(origin.x + vx as f32, origin.y + vy as f32),
                    u,
                    v,
                    kt,
                );
            }
        }
    }
    prune_textures(
        painter.ctx(),
        &mut app.midlevel_tex,
        "stormscope-midlevel",
        [&run.frames[idx] as *const _ as usize]
            .into_iter()
            .collect(),
    );
}

fn midlevel_texture(
    app: &mut StormApp,
    ctx: &egui::Context,
    frame: &radar_data::MidLevelFrame,
) -> egui::TextureHandle {
    let key = frame as *const radar_data::MidLevelFrame as usize;
    if let Some((_, texture)) = app.midlevel_tex.iter().find(|(k, _)| *k == key) {
        return texture.clone();
    }
    let mut rgba = Vec::with_capacity(frame.speed_kt.len() * 4);
    for kt in &frame.speed_kt {
        rgba.extend_from_slice(&radar_data::midlevel::wind_rgba(*kt));
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([frame.width, frame.height], &rgba);
    let texture = ctx.load_texture(
        format!("stormscope-midlevel-{key}"),
        image,
        egui::TextureOptions::LINEAR,
    );
    app.midlevel_tex.push((key, texture.clone()));
    texture
}

fn draw_wind_barb(painter: &egui::Painter, at: egui::Pos2, u: f32, v: f32, kt: f32) {
    let speed = u.hypot(v).max(0.1);
    // Meteorological convention: the shaft points toward the direction the
    // wind is going, with the feathers on the upwind end.
    let ux = u / speed;
    let uy = -v / speed;
    let len = 13.0;
    let tail = egui::pos2(at.x - ux * len, at.y - uy * len);
    let head = egui::pos2(at.x + ux * len, at.y + uy * len);
    let color = egui::Color32::from_rgba_unmultiplied(220, 245, 255, 210);
    painter.line_segment([tail, head], egui::Stroke::new(1.0, color));
    let mut remaining = (kt / 5.0).round() as i32;
    let mut pos = 0.0f32;
    while remaining > 0 {
        let feathers = if remaining >= 10 { 10 } else { remaining };
        remaining -= feathers;
        let base = egui::pos2(tail.x + ux * pos, tail.y + uy * pos);
        let feather_len = if feathers >= 10 { 7.0 } else { 4.0 };
        let n = if feathers >= 10 { 1 } else { feathers };
        for k in 0..n {
            let off = k as f32 * 2.5;
            let p = egui::pos2(base.x + ux * off, base.y + uy * off);
            let tip = egui::pos2(p.x - uy * feather_len, p.y + ux * feather_len);
            painter.line_segment([p, tip], egui::Stroke::new(1.0, color));
        }
        pos += 3.0;
    }
    painter.circle_filled(at, 1.5, color);
}

/// Official NEXRAD Level III N0Q composite from IEM: already coloured and in
/// Web Mercator, so it is a georeferenced rect under Stormscope's own radar.
fn draw_level3(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &mut StormApp) {
    if !app.state.show_level3 {
        return;
    }
    let Some((image, _)) = app.state.level3.clone() else {
        return;
    };
    let texture = level3_texture(app, painter.ctx(), &image);
    let (x0, y0) = view.lonlat_to_view_px(image.west, image.north);
    let (x1, y1) = view.lonlat_to_view_px(image.east, image.south);
    let rect = egui::Rect::from_min_max(
        egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
        egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
    );
    let alpha = (app.state.level3_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    painter.image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::from_white_alpha(alpha),
    );
    prune_textures(
        painter.ctx(),
        &mut app.level3_tex,
        "stormscope-level3",
        [std::sync::Arc::as_ptr(&image) as usize]
            .into_iter()
            .collect(),
    );
}

fn level3_texture(
    app: &mut StormApp,
    ctx: &egui::Context,
    image: &std::sync::Arc<radar_data::level3::Level3Image>,
) -> egui::TextureHandle {
    let key = std::sync::Arc::as_ptr(image) as usize;
    if let Some((_, texture)) = app.level3_tex.iter().find(|(k, _)| *k == key) {
        return texture.clone();
    }
    let pixels = egui::ColorImage::from_rgba_unmultiplied([image.width, image.height], &image.rgba);
    let texture = ctx.load_texture(
        format!("stormscope-level3-{key}"),
        pixels,
        egui::TextureOptions::LINEAR,
    );
    app.level3_tex.push((key, texture.clone()));
    texture
}

/// The GOES satellite overlay: the GIBS WMS image is already in Web Mercator
/// and already coloured, so it is a plain georeferenced rect (the map's
/// projection is Mercator too). Two windows are drawn — the CONUS-wide image
/// first, the sharp radar-area window on top.
fn draw_goes(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &mut StormApp) {
    if !app.state.show_goes {
        return;
    }
    let Some(images) = app.state.goes.as_ref().map(|(images, _)| images.clone()) else {
        return;
    };
    let alpha = (app.state.goes_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    for image in &images {
        let texture = goes_texture(app, painter.ctx(), image);
        let (x0, y0) = view.lonlat_to_view_px(image.west, image.north);
        let (x1, y1) = view.lonlat_to_view_px(image.east, image.south);
        let rect = egui::Rect::from_min_max(
            egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
            egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
        );
        painter.image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::from_white_alpha(alpha),
        );
    }
    prune_textures(
        painter.ctx(),
        &mut app.goes_tex,
        "stormscope-goes",
        images
            .iter()
            .map(|i| std::sync::Arc::as_ptr(i) as usize)
            .collect(),
    );
}

/// The satellite frame's texture, rebuilt when the frame changes.
fn goes_texture(
    app: &mut StormApp,
    ctx: &egui::Context,
    image: &std::sync::Arc<radar_data::goes::GoesImage>,
) -> egui::TextureHandle {
    let key = std::sync::Arc::as_ptr(image) as usize;
    if let Some((_, texture)) = app.goes_tex.iter().find(|(k, _)| *k == key) {
        return texture.clone();
    }
    // Infrared renders the whole disk, warm ground included: as a map overlay
    // that is an opaque gray sheet (GIBS' background sits near luma 130, cloud
    // tops at 160-255). Keep the clouds instead — alpha ramps from the warm
    // background (transparent at ≤140) to the coldest tops (opaque at ≥210),
    // so the surface dissolves and the cloud field sits over the map.
    // GeoColor and Air Mass are proper colour composites and are used as-is.
    let pixels_rgba: Vec<u8> = match image.layer {
        radar_data::goes::GoesLayer::Infrared => {
            let mut out = Vec::with_capacity(image.rgba.len());
            for px in image.rgba.chunks_exact(4) {
                let luma = (u32::from(px[0]) * 3 + u32::from(px[1]) * 4 + u32::from(px[2])) / 8;
                let ramp = luma.saturating_sub(140) * 255 / 70;
                let a = ramp.min(255).min(u32::from(px[3])) as u8;
                out.extend_from_slice(&[px[0], px[1], px[2], a]);
            }
            out
        }
        radar_data::goes::GoesLayer::WaterVapor => {
            // IEM's water-vapour PNG is RGB with a black no-data background.
            // Keep the grey/white cloud field, drop the black.
            let mut out = Vec::with_capacity(image.rgba.len());
            for px in image.rgba.chunks_exact(4) {
                let a = if px[0] < 8 && px[1] < 8 && px[2] < 8 {
                    0
                } else {
                    px[3]
                };
                out.extend_from_slice(&[px[0], px[1], px[2], a]);
            }
            out
        }
        _ => image.rgba.clone(),
    };
    let pixels =
        egui::ColorImage::from_rgba_unmultiplied([image.width, image.height], &pixels_rgba);
    let texture = ctx.load_texture(
        format!("stormscope-goes-{key}"),
        pixels,
        egui::TextureOptions::LINEAR,
    );
    app.goes_tex.push((key, texture.clone()));
    texture
}

/// Keep only the textures whose Arc identities are still on screen, and ask
/// egui to drop the rest (they are registered under `name-{key}`).
fn prune_textures(
    ctx: &egui::Context,
    cache: &mut Vec<(usize, egui::TextureHandle)>,
    name: &str,
    keep: std::collections::HashSet<usize>,
) {
    cache.retain(|(key, _)| {
        if keep.contains(key) {
            true
        } else {
            ctx.forget_image(&format!("{name}-{key}"));
            false
        }
    });
}

/// Android-only dBZ crosshair: a touch-friendly inspect point that replaces
/// the hover probe (which is disabled on touch). Drag anywhere on the map
/// while the mode is active to move it; the readout is drawn in a fixed card
/// at the bottom, never under the finger.
fn draw_dbz_crosshair(
    painter: &egui::Painter,
    rect: egui::Rect,
    view: &MapView,
    app: &StormApp,
    finger: Option<egui::Pos2>,
) {
    if !cfg!(target_os = "android") || !app.state.dbz_crosshair || app.state.show_futurecast {
        return;
    }
    let (lat, lon) = app
        .state
        .dbz_crosshair_pos
        .unwrap_or((view.center_lat, view.center_lon));
    let (vx, vy) = view.lonlat_to_view_px(lon, lat);
    let center = egui::pos2(rect.min.x + vx as f32, rect.min.y + vy as f32);
    let scale = app.sidebar_scale.max(0.5);
    let radius = 21.0 * scale;
    let arm = 30.0 * scale;
    let color = egui::Color32::from_rgb(120, 215, 255);
    // Dark halo first so the crosshair reads over bright echoes.
    painter.circle_stroke(
        center,
        radius,
        egui::Stroke::new(4.5 * scale, egui::Color32::from_black_alpha(160)),
    );
    painter.circle_stroke(center, radius, egui::Stroke::new(1.8 * scale, color));
    for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
        painter.line_segment(
            [
                egui::pos2(
                    center.x + dx * (radius + 4.0 * scale),
                    center.y + dy * (radius + 4.0 * scale),
                ),
                egui::pos2(center.x + dx * arm, center.y + dy * arm),
            ],
            egui::Stroke::new(2.4 * scale, egui::Color32::from_black_alpha(170)),
        );
        painter.line_segment(
            [
                egui::pos2(
                    center.x + dx * (radius + 4.0 * scale),
                    center.y + dy * (radius + 4.0 * scale),
                ),
                egui::pos2(center.x + dx * arm, center.y + dy * arm),
            ],
            egui::Stroke::new(1.4 * scale, color),
        );
    }
    painter.circle_filled(center, 3.0 * scale, color);

    let mut lines = Vec::new();
    if let (Some(site), Some(volume)) = (
        radar_core::sites::site(&app.state.site_id),
        app.state
            .display_volume_for(radar_core::Moment::Reflectivity),
    ) {
        if let Some(read) = map_probe_at(
            &volume,
            Some(&volume),
            radar_core::Moment::Reflectivity,
            app.state.tilt_deg,
            site.latitude,
            site.longitude,
            lat,
            lon,
            app.state.min_dbz,
            app.state.show_melting_layer,
        ) {
            lines = read.lines(radar_core::Moment::Reflectivity);
        }
    }
    if lines.is_empty() {
        lines.push("no echo at this point".into());
    }
    if let Some(finger) = finger {
        // Touch point stays visible below the lifted crosshair; the dashed
        // stem makes the offset obvious while dragging.
        draw_dashed(
            painter,
            egui::pos2(center.x, center.y + radius + 2.0 * scale),
            egui::pos2(finger.x, finger.y - 8.0 * scale),
            egui::Color32::from_rgba_unmultiplied(120, 215, 255, 150),
            5.0 * scale,
            4.0 * scale,
        );
        painter.circle_filled(finger, 12.0 * scale, egui::Color32::from_black_alpha(150));
        painter.circle_stroke(finger, 9.0 * scale, egui::Stroke::new(2.0 * scale, color));
        painter.circle_filled(finger, 3.5 * scale, color);
    }
    draw_crosshair_readout(painter, rect, center, &lines, scale);
}

/// Readout card anchored above the dBZ crosshair, with a solid black
/// background so it reads over bright echoes and is never under the finger.
fn draw_crosshair_readout(
    painter: &egui::Painter,
    rect: egui::Rect,
    center: egui::Pos2,
    lines: &[String],
    scale: f32,
) {
    let galley = painter.layout(
        lines.join(
            "
",
        ),
        egui::FontId::proportional(13.0 * scale),
        egui::Color32::from_rgb(235, 240, 245),
        (rect.width() - 60.0 * scale).max(120.0),
    );
    let pad = egui::vec2(9.0, 7.0) * scale;
    let size = galley.size() + pad * 2.0;
    // Above the crosshair by default; if there is no room at the top, drop
    // it below instead of hiding it behind the badges.
    let above = center.y - 34.0 * scale - size.y;
    let top = if above >= rect.top() + 8.0 * scale {
        above
    } else {
        (center.y + 34.0 * scale).min(rect.max.y - size.y - 8.0 * scale)
    };
    let plate = egui::Rect::from_min_size(
        egui::pos2(
            (center.x - size.x / 2.0)
                .max(rect.min.x + 6.0 * scale)
                .min(rect.max.x - size.x - 6.0 * scale),
            top,
        ),
        size,
    );
    painter.rect_filled(
        plate,
        5.0 * scale,
        egui::Color32::BLACK.gamma_multiply(0.92),
    );
    painter.rect_stroke(
        plate,
        5.0 * scale,
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(120, 215, 255, 140),
        ),
        egui::StrokeKind::Inside,
    );
    painter.galley(plate.min + pad, galley, egui::Color32::WHITE);
}

/// A large "valid at" card just above the bottom timeline: FutureCast's
/// whole point is *when* the picture is for, so the time/day is not buried
/// in 12-point controls. The small line also says it is a model forecast and
/// shows the lead time from now.
fn draw_futurecast_valid_time(painter: &egui::Painter, rect: egui::Rect, app: &StormApp) {
    if !app.state.show_futurecast {
        return;
    }
    let Some(futurecast) = app.state.futurecast.as_ref() else {
        return;
    };
    let Some(info) = futurecast.selected_info() else {
        return;
    };
    let local = info.valid.with_timezone(crate::timefmt::central());
    let time = local.format("%-I:%M %p").to_string();
    let day = local.format("%A, %B %-d").to_string();
    let zone = local.format("%Z").to_string();
    let mins = (info.valid - chrono::Utc::now()).num_minutes();
    let lead = if mins >= 0 {
        let h = mins / 60;
        let m = mins % 60;
        if h > 0 {
            format!("+{h}h {m:02}m")
        } else {
            format!("+{m}m")
        }
    } else {
        let a = mins.abs();
        let h = a / 60;
        let m = a % 60;
        if h > 0 {
            format!("{h}h {m:02}m ago")
        } else {
            format!("{m}m ago")
        }
    };
    let peak = futurecast
        .selected_frame()
        .and_then(|frame| frame.max_dbz());
    let small = if cfg!(target_os = "android") {
        10.0
    } else {
        12.0
    };
    let big = if cfg!(target_os = "android") {
        34.0
    } else {
        46.0
    };
    let medium = if cfg!(target_os = "android") {
        15.0
    } else {
        21.0
    };
    let mode = if app.state.futurecast_precip_type {
        "TYPE"
    } else {
        "REFL"
    };
    let header = if let Some(peak) = peak {
        format!(
            "FUTURECAST · {}H · {mode} · {lead} · peak {peak:.0} dBZ",
            if futurecast.extended { 48 } else { 18 }
        )
    } else {
        format!(
            "FUTURECAST · {}H · {mode} · {lead}",
            if futurecast.extended { 48 } else { 18 }
        )
    };
    let c_small = egui::Color32::from_rgb(150, 220, 255);
    let c_time = egui::Color32::WHITE;
    let c_day = egui::Color32::from_gray(225);
    let (header_gal, time_gal, day_gal) = painter.ctx().fonts_mut(|fonts| {
        (
            fonts.layout_no_wrap(header, egui::FontId::proportional(small), c_small),
            fonts.layout_no_wrap(time, egui::FontId::proportional(big), c_time),
            fonts.layout_no_wrap(
                format!("{day} · {zone}"),
                egui::FontId::proportional(medium),
                c_day,
            ),
        )
    });
    let gap = if cfg!(target_os = "android") {
        1.0
    } else {
        2.0
    };
    let pad = if cfg!(target_os = "android") {
        egui::vec2(14.0, 8.0)
    } else {
        egui::vec2(22.0, 11.0)
    };
    let content_w = time_gal
        .size()
        .x
        .max(day_gal.size().x)
        .max(header_gal.size().x);
    let content_h = header_gal.size().y + gap + time_gal.size().y + gap + day_gal.size().y;
    let w = content_w + pad.x * 2.0;
    let h = content_h + pad.y * 2.0;
    // Phone stack above the timeline: Settings, Controls, GPS. Keep the
    // time/day card above all three so no chip covers it.
    let bottom = rect.max.y
        - if cfg!(target_os = "android") {
            20.0
        } else {
            14.0
        };
    let bg = egui::Rect::from_min_size(
        egui::pos2(rect.center().x - w / 2.0, bottom - h),
        egui::vec2(w, h),
    );
    painter.rect_filled(
        bg.expand(2.0),
        egui::CornerRadius::same(12),
        egui::Color32::from_black_alpha(90),
    );
    painter.rect_filled(
        bg,
        egui::CornerRadius::same(10),
        egui::Color32::from_black_alpha(215),
    );
    painter.rect_stroke(
        bg,
        egui::CornerRadius::same(10),
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(120, 215, 255, 130),
        ),
        egui::StrokeKind::Outside,
    );
    let mut y = bg.min.y + pad.y;
    painter.galley(
        egui::pos2(bg.center().x - header_gal.size().x / 2.0, y),
        header_gal.clone(),
        c_small,
    );
    y += header_gal.size().y + gap;
    painter.galley(
        egui::pos2(bg.center().x - time_gal.size().x / 2.0, y),
        time_gal.clone(),
        c_time,
    );
    y += time_gal.size().y + gap;
    painter.galley(
        egui::pos2(bg.center().x - day_gal.size().x / 2.0, y),
        day_gal.clone(),
        c_day,
    );
}

/// The HRRR FutureCast layer. Frames are already rasterized into a
/// Web-Mercator texture by `radar-data`; this is a plain georeferenced rect,
/// exactly like the GOES WMS overlay. It replaces the live radar sweep while
/// active (the timeline makes the forecast mode explicit).
fn draw_futurecast(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &mut StormApp,
) {
    if !app.state.show_futurecast {
        return;
    }
    let Some(futurecast) = app.state.futurecast.as_ref() else {
        painter.text(
            painter.clip_rect().center(),
            egui::Align2::CENTER_CENTER,
            "FutureCast · waiting for the HRRR run…",
            egui::FontId::proportional(13.0),
            egui::Color32::from_gray(175),
        );
        return;
    };
    let Some(frame) = futurecast.selected_frame().cloned() else {
        let info = futurecast.selected_info();
        let label = info.map_or_else(
            || "FutureCast · loading…".to_string(),
            |info| {
                format!(
                    "FutureCast · loading {}",
                    info.valid
                        .with_timezone(crate::timefmt::central())
                        .format("%-I:%M %p")
                )
            },
        );
        painter.text(
            painter.clip_rect().center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            egui::Color32::from_gray(175),
        );
        return;
    };
    let type_mode = app.state.futurecast_precip_type;
    let texture = futurecast_texture(app, painter.ctx(), &frame);
    let (x0, y0) = view.lonlat_to_view_px(frame.west, frame.north);
    let (x1, y1) = view.lonlat_to_view_px(frame.east, frame.south);
    let rect = egui::Rect::from_min_max(
        egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
        egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
    );
    let alpha = (app.state.futurecast_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    painter.image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::from_white_alpha(alpha),
    );
    prune_textures(
        painter.ctx(),
        &mut app.futurecast_tex,
        "stormscope-futurecast",
        [futurecast_texture_key(&frame, type_mode)]
            .into_iter()
            .collect(),
    );
}

/// Stable texture cache key: frame identity plus the colour mode.
fn futurecast_texture_key(
    frame: &std::sync::Arc<radar_data::futurecast::Frame>,
    type_mode: bool,
) -> usize {
    (std::sync::Arc::as_ptr(frame) as usize).wrapping_mul(2) ^ usize::from(type_mode)
}

/// Convert one quantized FutureCast frame to RGBA once. In normal mode this
/// is the same reflectivity ramp as live radar; in type mode the HRRR
/// categorical field recolours snow blue, ice purple and freezing rain pink.
fn futurecast_texture(
    app: &mut StormApp,
    ctx: &egui::Context,
    frame: &std::sync::Arc<radar_data::futurecast::Frame>,
) -> egui::TextureHandle {
    let type_mode = app.state.futurecast_precip_type;
    let key = futurecast_texture_key(frame, type_mode);
    if let Some((_, texture)) = app.futurecast_tex.iter().find(|(k, _)| *k == key) {
        return texture.clone();
    }
    let table = radar_render::ColorTable::for_moment(radar_core::Moment::Reflectivity);
    let snow = &[
        (5.0, [180, 215, 255]),
        (15.0, [100, 160, 255]),
        (25.0, [45, 95, 225]),
        (35.0, [230, 245, 255]),
    ];
    let ice = &[
        (5.0, [225, 195, 255]),
        (20.0, [170, 80, 230]),
        (35.0, [255, 255, 255]),
    ];
    let fzra = &[
        (5.0, [255, 195, 235]),
        (20.0, [230, 50, 170]),
        (35.0, [255, 255, 255]),
    ];
    let mut rgba = Vec::with_capacity(frame.dbz.len() * 4);
    for (i, q) in frame.dbz.iter().enumerate() {
        let value = if *q == 0 {
            f32::NEG_INFINITY
        } else {
            *q as f32 - 32.0
        };
        let color = if type_mode && value.is_finite() && value >= 5.0 {
            let ptype = frame.ptype.get(i).copied().unwrap_or(0);
            match ptype {
                2 => type_ramp(value, snow),
                3 => type_ramp(value, ice),
                4 => type_ramp(value, fzra),
                _ => table.map(value),
            }
        } else {
            table.map(value)
        };
        rgba.extend_from_slice(&color);
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([frame.width, frame.height], &rgba);
    let texture = ctx.load_texture(
        format!("stormscope-futurecast-{key}"),
        image,
        egui::TextureOptions::LINEAR,
    );
    app.futurecast_tex.push((key, texture.clone()));
    texture
}

/// Opaque precipitation-type ramp; below the first stop is transparent.
fn type_ramp(value: f32, stops: &[(f32, [u8; 3])]) -> [u8; 4] {
    if stops.is_empty() || value < stops[0].0 {
        return [0, 0, 0, 0];
    }
    if value >= stops[stops.len() - 1].0 {
        let c = stops[stops.len() - 1].1;
        return [c[0], c[1], c[2], 255];
    }
    let i = stops
        .windows(2)
        .position(|w| value >= w[0].0 && value < w[1].0)
        .unwrap_or(0);
    let (v0, c0) = stops[i];
    let (v1, c1) = stops[i + 1];
    let t = ((value - v0) / (v1 - v0)).clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    [mix(c0[0], c1[0]), mix(c0[1], c1[1]), mix(c0[2], c1[2]), 255]
}

/// The MRMS multi-radar composite: convert the decoded grid to an egui
/// texture once per window, then draw it georeferenced (it is a regular
/// lat/lon grid, so the screen rect is just its corners). The CONUS-wide
/// image goes down first, the native-resolution radar window on top.
fn draw_mrms(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &mut StormApp) {
    if !app.state.show_mrms || app.state.show_futurecast {
        return;
    }
    let Some(mosaics) = app.state.mrms.as_ref().map(|(m, _)| m.clone()) else {
        return;
    };
    let alpha = (app.state.mrms_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    for mosaic in &mosaics {
        let texture = mrms_texture(app, painter.ctx(), mosaic);
        let (x0, y0) = view.lonlat_to_view_px(mosaic.west, mosaic.north);
        let (x1, y1) = view.lonlat_to_view_px(mosaic.east, mosaic.south);
        let rect = egui::Rect::from_min_max(
            egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
            egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
        );
        painter.image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::from_white_alpha(alpha),
        );
    }
    prune_textures(
        painter.ctx(),
        &mut app.mrms_tex,
        "stormscope-mrms",
        mosaics
            .iter()
            .map(|m| std::sync::Arc::as_ptr(m) as usize)
            .collect(),
    );
}

/// The mosaic's RGBA texture, rebuilt only when the mosaic changes (the Arc
/// identity is the key — a refetch always yields a new one).
fn mrms_texture(
    app: &mut StormApp,
    ctx: &egui::Context,
    mosaic: &std::sync::Arc<radar_data::mrms::Mosaic>,
) -> egui::TextureHandle {
    let key = std::sync::Arc::as_ptr(mosaic) as usize;
    if let Some((_, texture)) = app.mrms_tex.iter().find(|(k, _)| *k == key) {
        return texture.clone();
    }
    let table = match mosaic.product {
        radar_data::mrms::MrmsProduct::Reflectivity => {
            radar_render::ColorTable::for_moment(radar_core::Moment::Reflectivity)
        }
        // Precipitation rate is a rain-intensity quantity: the VIL ramp is the
        // intensity ramp the app already uses.
        radar_data::mrms::MrmsProduct::PrecipRate => {
            radar_render::ColorTable::for_moment(radar_core::Moment::Vil)
        }
        // QPE has its own texture path; this arm only keeps the match total
        // if a QPE product is accidentally passed to the reflectivity layer.
        _ => radar_render::ColorTable::for_moment(radar_core::Moment::Vil),
    };
    let mut rgba = Vec::with_capacity(mosaic.values.len() * 4);
    for value in &mosaic.values {
        rgba.extend_from_slice(&table.map(*value));
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([mosaic.width, mosaic.height], &rgba);
    let texture = ctx.load_texture(
        format!("stormscope-mrms-{key}"),
        image,
        egui::TextureOptions::LINEAR,
    );
    app.mrms_tex.push((key, texture.clone()));
    texture
}

/// QPE accumulation overlay, draped under the radar sweep like MRMS.
fn draw_qpe(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &mut StormApp) {
    if !app.state.show_qpe || app.state.show_futurecast {
        return;
    }
    let Some(mosaics) = app.state.qpe.as_ref().map(|(m, _)| m.clone()) else {
        return;
    };
    let alpha = (app.state.qpe_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    for mosaic in &mosaics {
        let texture = qpe_texture(app, painter.ctx(), mosaic);
        let (x0, y0) = view.lonlat_to_view_px(mosaic.west, mosaic.north);
        let (x1, y1) = view.lonlat_to_view_px(mosaic.east, mosaic.south);
        let rect = egui::Rect::from_min_max(
            egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
            egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
        );
        painter.image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::from_white_alpha(alpha),
        );
    }
    prune_textures(
        painter.ctx(),
        &mut app.qpe_tex,
        "stormscope-qpe",
        mosaics
            .iter()
            .map(|m| std::sync::Arc::as_ptr(m) as usize)
            .collect(),
    );
}

fn qpe_texture(
    app: &mut StormApp,
    ctx: &egui::Context,
    mosaic: &std::sync::Arc<radar_data::mrms::Mosaic>,
) -> egui::TextureHandle {
    let key = std::sync::Arc::as_ptr(mosaic) as usize;
    if let Some((_, texture)) = app.qpe_tex.iter().find(|(k, _)| *k == key) {
        return texture.clone();
    }
    let ffg = mosaic.product.is_ffg();
    let mut rgba = Vec::with_capacity(mosaic.values.len() * 4);
    for value in &mosaic.values {
        rgba.extend_from_slice(&qpe_rgba(*value, ffg));
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([mosaic.width, mosaic.height], &rgba);
    let texture = ctx.load_texture(
        format!("stormscope-qpe-{key}"),
        image,
        egui::TextureOptions::LINEAR,
    );
    app.qpe_tex.push((key, texture.clone()));
    texture
}

/// QPE colour ramp in inches. MRMS QPE values are millimetres.
pub(crate) fn qpe_rgba(mm: f32, ffg: bool) -> [u8; 4] {
    if !mm.is_finite() || mm <= 0.0 {
        return [0, 0, 0, 0];
    }
    let value = mm / 25.4;
    // QPE: more rain = hotter. FFG is rain *needed*: less needed = greater
    // flood risk, so the ramp is reversed.
    const QPE_STOPS: &[(f32, [u8; 4])] = &[
        (0.01, [40, 80, 190, 110]),
        (0.05, [40, 100, 230, 160]),
        (0.10, [40, 180, 120, 190]),
        (0.25, [110, 210, 60, 210]),
        (0.50, [240, 220, 50, 225]),
        (1.00, [255, 150, 30, 240]),
        (2.00, [255, 60, 30, 250]),
        (4.00, [230, 20, 170, 255]),
        (8.00, [170, 0, 255, 255]),
    ];
    const FFG_STOPS: &[(f32, [u8; 4])] = &[
        (0.01, [255, 40, 30, 230]),
        (0.10, [255, 80, 30, 230]),
        (0.25, [255, 150, 30, 225]),
        (0.50, [240, 220, 50, 220]),
        (1.00, [70, 190, 80, 210]),
        (2.00, [40, 120, 220, 200]),
        (4.00, [40, 80, 190, 190]),
    ];
    let stops = if ffg { FFG_STOPS } else { QPE_STOPS };
    if value <= stops[0].0 {
        return stops[0].1;
    }
    for pair in stops.windows(2) {
        let (a, ca) = pair[0];
        let (b, cb) = pair[1];
        if value <= b {
            let t = ((value - a) / (b - a)).clamp(0.0, 1.0);
            let mut out = [0u8; 4];
            for i in 0..4 {
                out[i] = (ca[i] as f32 + (cb[i] as f32 - ca[i] as f32) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            return out;
        }
    }
    stops.last().unwrap().1
}

fn draw_model_field(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &mut StormApp,
) {
    if !app.state.show_model_field || app.state.show_futurecast {
        return;
    }
    let Some(field) = app
        .state
        .model_field
        .as_ref()
        .map(|(f, _)| std::sync::Arc::clone(f))
    else {
        return;
    };
    let texture = model_field_texture(app, painter.ctx(), &field);
    let alpha = (app.state.model_field_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (x0, y0) = view.lonlat_to_view_px(field.west, field.north);
    let (x1, y1) = view.lonlat_to_view_px(field.east, field.south);
    let rect = egui::Rect::from_min_max(
        egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
        egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
    );
    painter.image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::from_white_alpha(alpha),
    );
    prune_textures(
        painter.ctx(),
        &mut app.model_field_tex,
        "stormscope-model-field",
        std::collections::HashSet::from([std::sync::Arc::as_ptr(&field) as usize]),
    );
}

fn model_field_texture(
    app: &mut StormApp,
    ctx: &egui::Context,
    field: &std::sync::Arc<radar_data::HrrrField>,
) -> egui::TextureHandle {
    let key = std::sync::Arc::as_ptr(field) as usize;
    if let Some((_, texture)) = app.model_field_tex.iter().find(|(k, _)| *k == key) {
        return texture.clone();
    }
    let mut rgba = Vec::with_capacity(field.values.len() * 4);
    for value in &field.values {
        rgba.extend_from_slice(&model_field_rgba(field.kind, *value));
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([field.width, field.height], &rgba);
    let texture = ctx.load_texture(
        format!("stormscope-model-field-{key}"),
        image,
        egui::TextureOptions::LINEAR,
    );
    app.model_field_tex.push((key, texture.clone()));
    texture
}

pub(crate) fn model_field_rgba(kind: radar_data::HrrrFieldKind, value: f32) -> [u8; 4] {
    use radar_data::HrrrFieldKind;
    if !value.is_finite() || value <= 0.0 {
        return [0, 0, 0, 0];
    }
    if kind == HrrrFieldKind::Qpf {
        return qpe_rgba(value, false);
    }
    let stops: &[(f32, [u8; 4])] = match kind {
        HrrrFieldKind::Cape => &[
            (1.0, [40, 70, 180, 80]),
            (250.0, [40, 100, 230, 150]),
            (500.0, [50, 180, 100, 180]),
            (1000.0, [230, 220, 50, 205]),
            (2000.0, [255, 140, 30, 225]),
            (3000.0, [255, 50, 30, 240]),
            (4000.0, [220, 20, 160, 250]),
        ],
        HrrrFieldKind::Shear => &[
            (0.1, [40, 70, 180, 80]),
            (5.0, [40, 100, 230, 150]),
            (10.0, [50, 180, 100, 180]),
            (15.0, [230, 220, 50, 205]),
            (20.0, [255, 140, 30, 225]),
            (25.0, [255, 50, 30, 240]),
            (30.0, [220, 20, 160, 250]),
        ],
        HrrrFieldKind::Qpf => unreachable!(),
    };
    if value <= stops[0].0 {
        return stops[0].1;
    }
    for pair in stops.windows(2) {
        let (a, ca) = pair[0];
        let (b, cb) = pair[1];
        if value <= b {
            let t = ((value - a) / (b - a)).clamp(0.0, 1.0);
            let mut out = [0u8; 4];
            for i in 0..4 {
                out[i] = (ca[i] as f32 + (cb[i] as f32 - ca[i] as f32) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            return out;
        }
    }
    stops.last().unwrap().1
}

/// The 0 °C level: isohypses of the melting-layer product (the radar's CC
/// bright band), every 2 kft. Contours beat a color wash here — the echoes
/// underneath stay visible, and "snow below 6 kft, rain above" reads at a
/// glance.
///
/// The product is a single height field on the lowest cut, so this does not
/// follow the tilt selector; it is the state of the atmosphere, not a slice.
fn draw_melting_layer(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &StormApp) {
    if !app.state.show_melting_layer {
        return;
    }
    let Some(volume) = app
        .state
        .display_volume_for(radar_core::Moment::MeltingLayer)
    else {
        return;
    };
    let Some(site) = radar_core::sites::site(&app.state.site_id) else {
        return;
    };
    let Some(sweep) = volume
        .sweeps
        .iter()
        .find(|s| s.moment(radar_core::Moment::MeltingLayer).is_some())
    else {
        return;
    };
    let Some(md) = sweep.moment(radar_core::Moment::MeltingLayer) else {
        return;
    };
    // Coarse polar grid: ~180 columns and ~2 km rows. The contour is a height
    // field (smooth by nature), so this loses nothing and keeps the per-frame
    // cost trivial.
    let ray_step = (md.ray_count / 180).max(1);
    let gate_step = ((2000.0 / md.gate_size_m.max(1.0)).ceil() as usize).max(1);
    let cols = md.ray_count.div_ceil(ray_step);
    let rows = md.gate_count.div_ceil(gate_step);
    if cols < 2 || rows < 2 {
        return;
    }
    let mut grid = vec![f32::NAN; cols * rows];
    for c in 0..cols {
        let r = (c * ray_step).min(md.ray_count.saturating_sub(1));
        for row in 0..rows {
            let g = (row * gate_step).min(md.gate_count.saturating_sub(1));
            if let Some(v) = md.value(r, g) {
                grid[row * cols + c] = v;
            }
        }
    }

    // Grid coordinates → the scene: azimuth (interpolated between the sampled
    // rays, wrap-aware) and the gate's slant range.
    let az_at = |c: f32| -> f32 {
        let i = (c.floor() as usize).min(cols.saturating_sub(1));
        let t = (c - i as f32).clamp(0.0, 1.0);
        let a = sweep
            .azimuths_deg
            .get(i * ray_step)
            .copied()
            .unwrap_or(i as f32 * sweep.azimuth_width_deg);
        let b = sweep
            .azimuths_deg
            .get((i + 1) * ray_step)
            .copied()
            .unwrap_or(a);
        let d = ((b - a + 540.0) % 360.0) - 180.0;
        a + d * t
    };
    let slant_m = |row: f32| {
        let gate = row * gate_step as f32;
        md.range_start_m + gate * md.gate_size_m
    };
    let to_screen = |c: f32, row: f32| -> egui::Pos2 {
        let (lat, lon) = radar_render::gate_latlon(
            site.latitude,
            site.longitude,
            az_at(c),
            0.0,
            slant_m(row).max(0.0),
        );
        let (vx, vy) = view.lonlat_to_view_px(lon, lat);
        egui::pos2(origin.x + vx as f32, origin.y + vy as f32)
    };

    let view_rect = egui::Rect::from_min_size(
        origin,
        egui::vec2(view.width() as f32, view.height() as f32),
    );
    let color = egui::Color32::from_rgb(140, 220, 255).gamma_multiply(0.8);
    for level in [4.0f32, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0] {
        let segments = radar_render::contour_segments(cols, rows, &grid, level);
        let mut label_at: Option<egui::Pos2> = None;
        for [a, b] in &segments {
            let (p1, p2) = (to_screen(a.0, a.1), to_screen(b.0, b.1));
            painter.add(egui::Shape::line(
                vec![p1, p2],
                egui::Stroke::new(1.1, color),
            ));
            if label_at.is_none() && view_rect.contains(p1) {
                label_at = Some(p1);
            }
        }
        // Label alternate contours so the field reads without a plate per
        // segment (6 / 10 / 14 kft anchors the scale).
        if (level as i32) % 4 == 2
            && let Some(p) = label_at
        {
            draw_tag_label(
                painter,
                p + egui::vec2(4.0, -3.0),
                egui::Align2::LEFT_BOTTOM,
                &format!("{level:.0}k ft"),
                egui::FontId::proportional(9.5),
                color,
            );
        }
    }
}

/// Ground-range rings around the selected radar — the same **50-mile
/// landmarks** the 3D pane draws, from the same [`ring_radii_mi`] helper and
/// capped by the same data range, so the two views can never disagree about
/// how far 100 miles is. (They used to be 50 *km* rings here and 50 *mile*
/// rings in 3D: same circles, two different stories.) Labels sit on the NE
/// diagonal, like the pane's.
fn draw_range_rings(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &StormApp) {
    let Some(site) = radar_core::sites::site(&app.state.site_id) else {
        return;
    };
    // The displayed volume's range bounds the ring set, exactly as in 3D.
    let max_range_km = app
        .state
        .current()
        .map(|f| {
            f.volume
                .sweeps
                .iter()
                .flat_map(|s| s.moments.iter())
                .map(|m| (m.range_start_m + m.gate_count as f32 * m.gate_size_m) / 1000.0)
                .fold(0.0f32, f32::max)
        })
        .unwrap_or(0.0);
    let radii = radar_render::volume3d::ring_radii_mi(max_range_km);
    let stroke = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(60));
    let font = egui::FontId::proportional(10.5);
    let (cx, cy) = view.lonlat_to_view_px(site.longitude, site.latitude);
    let view_rect = egui::Rect::from_min_size(
        origin,
        egui::vec2(view.width() as f32, view.height() as f32),
    );
    for r_mi in radii {
        let km = r_mi as f32 * radar_render::volume3d::KM_PER_MILE;
        // Screen radius of this ring (one sampled point is enough).
        let (lat, lon) =
            radar_render::gate_latlon(site.latitude, site.longitude, 0.0, 0.0, km * 1000.0);
        let (px, py) = view.lonlat_to_view_px(lon, lat);
        let radius = ((px - cx).hypot(py - cy)).max(1.0);
        let center = egui::pos2(origin.x + cx as f32, origin.y + cy as f32);
        let ring_bbox = egui::Rect::from_center_size(
            center,
            egui::vec2(radius as f32 * 2.0, radius as f32 * 2.0),
        );
        if !view_rect.intersects(ring_bbox) {
            continue; // fully off-screen (zoomed in past a ring)
        }
        // Tessellate to the *screen* radius, not a fixed 96 points: at storm
        // zoom a 50-mile ring spans hundreds of pixels and a fixed count turns
        // the circle into visible straight chords that shimmer while the map
        // pans. Sagitta kept under a third of a pixel.
        let n = ((std::f64::consts::PI / (1.0 - 0.3 / radius).max(-1.0).acos()).ceil() as usize)
            .clamp(96, 2048);
        let mut pts = Vec::with_capacity(n + 1);
        for i in 0..=n {
            let az = i as f32 * 360.0 / n as f32;
            let (lat, lon) =
                radar_render::gate_latlon(site.latitude, site.longitude, az, 0.0, km * 1000.0);
            let (vx, vy) = view.lonlat_to_view_px(lon, lat);
            pts.push(egui::pos2(origin.x + vx as f32, origin.y + vy as f32));
        }
        stroke_closed_polyline(painter, &pts, stroke);

        // Distance label on the NE diagonal (off the storm-track arrows and
        // the measure bubble's habitual path).
        let (lat, lon) =
            radar_render::gate_latlon(site.latitude, site.longitude, 40.0, 0.0, km * 1000.0);
        let (vx, vy) = view.lonlat_to_view_px(lon, lat);
        let at = egui::pos2(origin.x + vx as f32, origin.y + vy as f32);
        if view_rect.shrink(4.0).contains(at) {
            painter.text(
                at + egui::vec2(5.0, -4.0),
                egui::Align2::LEFT_BOTTOM,
                format!("{r_mi} mi"),
                font.clone(),
                egui::Color32::from_white_alpha(110),
            );
        }
    }
}

/// County (and therefore state) outlines, painted under the radar return.
///
/// The full US county set ships with the app (about 100k points); each ring
/// carries a bounding box so a frame only projects the counties that can
/// actually appear in the viewport.
fn draw_county_borders(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
) {
    if !app.state.show_county_borders {
        return;
    }
    // At a wide regional/full-US zoom every county ring is on screen; drawing
    // the whole national grid is both unreadable and the main drag cost.
    // The basemap already carries state boundaries there; county lines return
    // once the view is close enough to use them.
    if view.zoom < 7.5 {
        return;
    }
    let (w, h) = (view.width() as f64, view.height() as f64);
    let (west, north) = view.view_px_to_lonlat(0.0, 0.0);
    let (east, south) = view.view_px_to_lonlat(w, h);
    let span_lon = (east - west).abs().max(1e-6);
    let span_lat = (north - south).abs().max(1e-6);
    let margin_lon = span_lon * 0.02;
    let margin_lat = span_lat * 0.02;
    let min_lon = west.min(east) - margin_lon;
    let max_lon = west.max(east) + margin_lon;
    let min_lat = south.min(north) - margin_lat;
    let max_lat = south.max(north) + margin_lat;

    // Thin, cool-gray lines: visible on the near-black basemap, quiet enough
    // that the radar echoes still own the picture above them.
    let stroke = egui::Stroke::new(
        1.0,
        egui::Color32::from_rgba_unmultiplied(155, 172, 195, 95),
    );
    let mut shapes = Vec::new();
    for county in crate::geodata::COUNTIES.iter() {
        for ring in &county.rings {
            if f64::from(ring.max_lon) < min_lon
                || f64::from(ring.min_lon) > max_lon
                || f64::from(ring.max_lat) < min_lat
                || f64::from(ring.min_lat) > max_lat
            {
                continue;
            }
            let pts: Vec<egui::Pos2> = ring
                .points
                .iter()
                .map(|&[lon, lat]| {
                    let (vx, vy) = view.lonlat_to_view_px(lon as f64, lat as f64);
                    egui::pos2(origin.x + vx as f32, origin.y + vy as f32)
                })
                .collect();
            if pts.len() >= 3 {
                if let Some(shape) = closed_polyline_shape(&pts, stroke) {
                    shapes.push(shape);
                }
            }
        }
    }
    painter.extend(shapes);
}

/// Every radar site whose position falls inside the viewport: a light-blue
/// PPI radar-scope icon, with its "ID City" label shown only while hovered or
/// just tapped. The selected site is emphasized.
///
/// Painted AFTER the radar/warnings/tracks layers so dots and city names
/// stay visible on top of radar data; each label gets a dark pill behind it
/// so it reads over bright echoes.
fn draw_sites(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
    ctx: &egui::Context,
) {
    let (w, h) = (view.width() as f64, view.height() as f64);
    let pad = 24.0f64;
    let now = ctx.input(|i| i.time);

    for site in radar_core::sites::SITES {
        let (vx, vy) = view.lonlat_to_view_px(site.longitude, site.latitude);
        if vx < -pad || vy < -pad || vx > w + pad || vy > h + pad {
            continue; // off-screen; "all of them on the current map section"
        }
        let selected = site.id == app.state.site_id;
        let pos = egui::pos2(origin.x + vx as f32, origin.y + vy as f32);
        let light_blue = egui::Color32::from_rgb(150, 210, 255);

        // Illustrative antenna sweep around the selected live site. It is not
        // a claim about the current beam position; NEXRAD data arrives as a
        // completed volume, so this only reinforces that the site is scanning.
        if selected && app.state.mode == crate::state::Mode::Live && app.state.radar_sweep_animation
        {
            let radius = radar_sweep_radius_px(&view, site, app).unwrap_or(140.0);
            draw_radar_sweep(painter, pos, now, radius);
            // The sweep is a continuous animation, not a 10 fps slideshow.
            // Repaint at 60 fps on desktop and 30 fps on Android (where a
            // full map frame is more expensive and battery matters).
            let frame_ms = if cfg!(target_os = "android") { 33 } else { 16 };
            ctx.request_repaint_after(std::time::Duration::from_millis(frame_ms));
        }

        // A mini PPI (radar scope) makes these read as radar stations even
        // before the hover label appears. The selected site keeps the larger
        // animated sweep around it.
        draw_radar_station_icon(painter, pos, selected, light_blue);

        // Keep the map clean: site names are hidden until the marker is
        // hovered (desktop) or tapped (a 3-second pin).
        let hovered = app.state.radar_site_hover.as_deref() == Some(site.id);
        let tapped = app
            .state
            .radar_site_label
            .as_ref()
            .is_some_and(|(id, until)| id == site.id && now < *until);
        if !(hovered || tapped) {
            continue;
        }

        // "KTLX Oklahoma City" — ID + city (state stripped), on a dark pill
        // so it stays legible over radar echoes.
        let city = site.name.split(',').next().unwrap_or(site.name).trim();
        let text = format!("{} {}", site.id, city);
        let font = if selected {
            egui::FontId::proportional(13.0)
        } else {
            egui::FontId::proportional(11.5)
        };
        let fg = if selected {
            light_blue
        } else {
            egui::Color32::from_white_alpha(235)
        };
        draw_tag_label(
            painter,
            egui::pos2(pos.x + 7.0, pos.y - 5.0),
            egui::Align2::LEFT_BOTTOM,
            &text,
            font,
            fg,
        );
    }
}

/// Small plan-position-indicator icon for a radar station: a scope ring, a
/// bright sweep wedge and a center dot. Black halo keeps it readable over
/// radar colors and basemap detail.
fn draw_radar_station_icon(
    painter: &egui::Painter,
    pos: egui::Pos2,
    selected: bool,
    color: egui::Color32,
) {
    let radius = if selected { 7.0 } else { 5.8 };
    painter.circle_filled(
        pos,
        radius + if selected { 3.5 } else { 3.0 },
        egui::Color32::from_black_alpha(220),
    );
    painter.circle_stroke(pos, radius, egui::Stroke::new(1.3, color));

    let a0 = -1.05f32;
    let a1 = -0.18f32;
    let mut wedge = Vec::with_capacity(9);
    wedge.push(pos);
    for i in 0..=8 {
        let a = a0 + (a1 - a0) * (i as f32 / 8.0);
        wedge.push(pos + egui::vec2(a.cos(), a.sin()) * (radius * 0.92));
    }
    painter.add(egui::Shape::convex_polygon(
        wedge,
        egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 70),
        egui::Stroke::NONE,
    ));
    let tip = pos + egui::vec2(a1.cos(), a1.sin()) * radius;
    painter.line_segment([pos, tip], egui::Stroke::new(1.3, color));
    painter.circle_filled(pos, 1.35, color);

    if selected {
        painter.circle_stroke(pos, radius + 2.0, egui::Stroke::new(1.0, color));
    }
}

/// Outer range-ring radius in screen pixels for the selected radar site.
fn radar_sweep_radius_px(
    view: &MapView,
    site: &radar_core::sites::RadarSite,
    app: &StormApp,
) -> Option<f32> {
    let max_range_km = app
        .state
        .current()
        .map(|f| {
            f.volume
                .sweeps
                .iter()
                .flat_map(|s| s.moments.iter())
                .map(|m| (m.range_start_m + m.gate_count as f32 * m.gate_size_m) / 1000.0)
                .fold(0.0f32, f32::max)
        })
        .unwrap_or(0.0);
    let outer_mi = radar_render::volume3d::ring_radii_mi(max_range_km)
        .last()
        .copied()
        .unwrap_or(250)
        .max(50);
    let km = outer_mi as f32 * radar_render::volume3d::KM_PER_MILE;
    let (lat, lon) =
        radar_render::gate_latlon(site.latitude, site.longitude, 0.0, 0.0, km * 1000.0);
    let (cx, cy) = view.lonlat_to_view_px(site.longitude, site.latitude);
    let (px, py) = view.lonlat_to_view_px(lon, lat);
    let radius = ((px - cx).hypot(py - cy)) as f32;
    radius.is_finite().then_some(radius.max(40.0))
}

/// A slow, translucent azimuth sweep across the selected site's **whole**
/// range-ring circle. NEXRAD antennas rotate through one elevation then step
/// to the next; this is illustrative, not the live beam position of the
/// displayed volume.
fn draw_radar_sweep(painter: &egui::Painter, pos: egui::Pos2, now: f64, radius: f32) {
    const PERIOD_SECS: f64 = 20.0;
    const TRAIL_RAD: f32 = 0.62;
    const SEGMENTS: usize = 20;

    let beam = ((now.rem_euclid(PERIOD_SECS) / PERIOD_SECS) * std::f64::consts::TAU) as f32;
    for i in 0..SEGMENTS {
        let f0 = i as f32 / SEGMENTS as f32;
        let f1 = (i + 1) as f32 / SEGMENTS as f32;
        let a0 = beam - TRAIL_RAD * f0;
        let a1 = beam - TRAIL_RAD * f1;
        let p0 = pos + egui::vec2(a0.sin() * radius, -a0.cos() * radius);
        let p1 = pos + egui::vec2(a1.sin() * radius, -a1.cos() * radius);
        let alpha = (9.0 * (1.0 - f0)).max(1.0) as u8;
        painter.add(egui::Shape::convex_polygon(
            vec![pos, p0, p1],
            egui::Color32::from_rgba_unmultiplied(150, 210, 255, alpha),
            egui::Stroke::NONE,
        ));
    }
    let tip = pos + egui::vec2(beam.sin() * radius, -beam.cos() * radius);
    painter.line_segment(
        [pos, tip],
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(170, 220, 255, 52),
        ),
    );
    painter.circle_stroke(
        pos,
        radius,
        egui::Stroke::new(
            0.6,
            egui::Color32::from_rgba_unmultiplied(150, 210, 255, 14),
        ),
    );
}

/// Compact hover card for one Synoptic station: name, network and the first
/// handful of observation values.
fn synoptic_tooltip(ui: &mut egui::Ui, st: &radar_data::synoptic::SynopticStation) {
    ui.set_max_width(320.0);
    ui.label(egui::RichText::new(st.label()).strong().size(17.0));
    let mut meta = String::new();
    if !st.network.is_empty() {
        meta.push_str(&st.network);
    }
    if !st.stid.is_empty() {
        if !meta.is_empty() {
            meta.push_str(" · ");
        }
        meta.push_str(&st.stid);
    }
    if !meta.is_empty() {
        ui.label(egui::RichText::new(meta).weak().size(13.0));
    }
    let rows = super::synoptic::obs_rows(st);
    if rows.is_empty() {
        ui.label(egui::RichText::new("No observation data").weak().size(14.0));
    } else {
        egui::Grid::new(("stormscope.synoptic.tip", st.stid.as_str()))
            .num_columns(2)
            .spacing((14.0, 4.0))
            .show(ui, |ui| {
                for (label, value) in rows.iter().take(9) {
                    ui.label(egui::RichText::new(label).weak().size(14.0));
                    ui.label(egui::RichText::new(value).strong().size(15.0));
                    ui.end_row();
                }
            });
    }
    ui.label(egui::RichText::new("click for all data").weak().size(12.0));
}

/// A hover card placed below-left of the pointer. It sizes to its content
/// (no forced width), so there is no empty right-hand band, and it sits away
/// from the marker label (which is painted to the right) and from a "Home"
/// pin above the station.
fn station_tooltip_area(ctx: &egui::Context, pointer: egui::Pos2, add: impl FnOnce(&mut egui::Ui)) {
    let pos = pointer + egui::vec2(-14.0, 14.0);
    egui::Area::new(egui::Id::new("stormscope.station.hover"))
        .order(egui::Order::Tooltip)
        .fixed_pos(pos)
        .pivot(egui::Align2::RIGHT_TOP)
        .constrain(true)
        .movable(false)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                add(ui);
            });
        });
}

/// Compact hover card for the user's Ambient station.
fn ambient_tooltip(ui: &mut egui::Ui, st: &radar_data::ambient::AmbientStation) {
    ui.set_max_width(320.0);
    ui.label(egui::RichText::new(st.label()).strong().size(17.0));
    if !st.location.is_empty() {
        ui.label(egui::RichText::new(&st.location).weak().size(13.0));
    }
    let rows = super::ambient::ambient_rows(st);
    if rows.is_empty() {
        ui.label(egui::RichText::new("No observation data").weak().size(14.0));
    } else {
        egui::Grid::new(("stormscope.ambient.tip", st.mac_address.as_str()))
            .num_columns(2)
            .spacing((14.0, 4.0))
            .show(ui, |ui| {
                for (label, value) in rows.iter().take(9) {
                    ui.label(egui::RichText::new(label).weak().size(14.0));
                    ui.label(egui::RichText::new(value).strong().size(15.0));
                    ui.end_row();
                }
            });
    }
    ui.label(egui::RichText::new("click for all data").weak().size(12.0));
}

/// Draw a station's selected label in the first candidate position that does
/// not collide with a user marker pin or its label. If every side is blocked,
/// skip the label rather than covering a pin (e.g. a "Home" marker next door).
fn draw_station_label(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
    pos: egui::Pos2,
    text: &str,
    font: egui::FontId,
    fg: egui::Color32,
) {
    let galley = painter.layout_no_wrap(text.to_string(), font.clone(), fg);
    if galley.is_empty() {
        return;
    }
    let size = galley.size();

    // Rectangles the label must avoid: user pins and their pill labels.
    let mut blocked: Vec<egui::Rect> = Vec::new();
    for (i, m) in app.state.markers.iter().enumerate() {
        let (vx, vy) = view.lonlat_to_view_px(m.lon, m.lat);
        let mpos = egui::pos2(origin.x + vx as f32, origin.y + vy as f32);
        let mut label = m.display();
        if !app.state.show_futurecast
            && let Some(eta) = app.marker_etas.get(i).and_then(|e| e.as_ref())
        {
            label.push_str(&format!(" · ~{}", fmt_eta(eta.minutes)));
        }
        let g = painter.layout_no_wrap(label, egui::FontId::proportional(14.0), fg);
        blocked.push(egui::Align2::LEFT_TOP.anchor_size(mpos + egui::vec2(14.0, -8.0), g.size()));
        blocked.push(egui::Rect::from_center_size(mpos, egui::vec2(28.0, 28.0)));
    }

    // Above-right, below-right, above-left, below-left.
    const CANDIDATES: &[(egui::Align2, egui::Vec2)] = &[
        (egui::Align2::LEFT_BOTTOM, egui::vec2(7.0, -6.0)),
        (egui::Align2::LEFT_TOP, egui::vec2(7.0, 10.0)),
        (egui::Align2::RIGHT_BOTTOM, egui::vec2(-7.0, -6.0)),
        (egui::Align2::RIGHT_TOP, egui::vec2(-7.0, 10.0)),
    ];
    for (anchor, offset) in CANDIDATES {
        let at = pos + *offset;
        let rect = anchor.anchor_size(at, size);
        if !blocked.iter().any(|b| b.expand(3.0).intersects(rect)) {
            draw_tag_label(painter, at, *anchor, text, font, fg);
            return;
        }
    }
}

/// The user's own Ambient Weather station: a green thermometer badge, larger
/// than the Synoptic dots so it is easy to find.
fn draw_ambient_stations(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
) {
    let (w, h) = (view.width() as f64, view.height() as f64);
    let pad = 24.0f64;
    let green = egui::Color32::from_rgb(80, 220, 120);
    for st in &app.state.ambient_stations {
        let Some(c) = &st.coords else { continue };
        let (vx, vy) = view.lonlat_to_view_px(c.lon, c.lat);
        if vx < -pad || vy < -pad || vx > w + pad || vy > h + pad {
            continue;
        }
        let pos = egui::pos2(origin.x + vx as f32, origin.y + vy as f32);
        let selected = app.state.ambient_selected.as_deref() == Some(st.mac_address.as_str());
        let r = if selected { 9.5 } else { 7.5 };
        painter.circle_filled(pos, r + 1.0, egui::Color32::from_black_alpha(215));
        painter.circle_stroke(
            pos,
            r + 1.0,
            egui::Stroke::new(if selected { 2.2 } else { 1.6 }, green),
        );
        draw_thermometer(painter, pos, if selected { 1.05 } else { 0.85 }, green);
        if selected {
            let text = if st.name.is_empty() {
                st.mac_address.clone()
            } else {
                st.name.clone()
            };
            draw_station_label(
                painter,
                origin,
                view,
                app,
                pos,
                &text,
                egui::FontId::proportional(12.5),
                green,
            );
        }
    }
}

/// A thermometer glyph that reads as "weather station" at map scale.
fn draw_thermometer(painter: &egui::Painter, c: egui::Pos2, s: f32, color: egui::Color32) {
    painter.line_segment(
        [c + egui::vec2(0.0, -5.0 * s), c + egui::vec2(0.0, 1.4 * s)],
        egui::Stroke::new(1.9 * s, color),
    );
    painter.circle_filled(c + egui::vec2(0.0, 2.8 * s), 2.2 * s, color);
    let tick = egui::Stroke::new(1.0 * s, egui::Color32::from_white_alpha(190));
    painter.line_segment(
        [
            c + egui::vec2(1.2 * s, -3.2 * s),
            c + egui::vec2(2.7 * s, -3.2 * s),
        ],
        tick,
    );
    painter.line_segment(
        [
            c + egui::vec2(1.2 * s, -1.4 * s),
            c + egui::vec2(2.7 * s, -1.4 * s),
        ],
        tick,
    );
}

/// Blue (cold) → green → orange → red (hot) for the station badge.
fn temp_color(c: Option<f64>) -> egui::Color32 {
    fn lerp(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
        let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
    }
    let c = c.unwrap_or(10.0).clamp(-30.0, 45.0) as f32;
    let t = ((c + 30.0) / 75.0).clamp(0.0, 1.0);
    let (r, g, b) = if t < 0.25 {
        lerp((80, 140, 255), (80, 220, 220), t / 0.25)
    } else if t < 0.5 {
        lerp((80, 220, 220), (120, 230, 120), (t - 0.25) / 0.25)
    } else if t < 0.75 {
        lerp((120, 230, 120), (255, 220, 80), (t - 0.5) / 0.25)
    } else {
        lerp((255, 220, 80), (255, 90, 70), (t - 0.75) / 0.25)
    };
    egui::Color32::from_rgb(r, g, b)
}

/// Synoptic (Mesowest) stations, drawn as blue dots with a label.
fn draw_synoptic_stations(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
) {
    let (w, h) = (view.width() as f64, view.height() as f64);
    let pad = 24.0f64;
    for st in &app.state.synoptic_stations {
        if st.source == radar_data::synoptic::StationSource::Metar && !app.state.show_metar {
            continue;
        }
        let Some(c) = &st.coords else { continue };
        let (vx, vy) = view.lonlat_to_view_px(c.lon, c.lat);
        if vx < -pad || vy < -pad || vx > w + pad || vy > h + pad {
            continue;
        }
        let pos = egui::pos2(origin.x + vx as f32, origin.y + vy as f32);
        let selected = app.state.synoptic_selected.as_deref() == Some(st.stid.as_str());
        let color = temp_color(super::synoptic::temp_c(st));
        let r = if selected { 8.5 } else { 6.5 };
        painter.circle_filled(pos, r + 1.0, egui::Color32::from_black_alpha(210));
        painter.circle_stroke(
            pos,
            r + 1.0,
            egui::Stroke::new(if selected { 2.0 } else { 1.4 }, color),
        );
        draw_thermometer(painter, pos, if selected { 1.0 } else { 0.8 }, color);
        // Label only the selected station: a dense network with every name
        // painted turns the map into unreadable text soup.
        if selected {
            let text = if st.name.is_empty() {
                st.stid.clone()
            } else {
                st.name.clone()
            };
            draw_station_label(
                painter,
                origin,
                view,
                app,
                pos,
                &text,
                egui::FontId::proportional(12.0),
                egui::Color32::from_rgb(180, 210, 255),
            );
        }
    }
}

/// Dark pill-backed text label: measures the text, paints a translucent
/// black rounded rect behind it, then the foreground text. Guarantees the
/// label stays clear over bright radar echoes / warning fills.
pub(super) fn draw_tag_label(
    painter: &egui::Painter,
    at: egui::Pos2,
    anchor: egui::Align2,
    text: &str,
    font: egui::FontId,
    fg: egui::Color32,
) {
    let galley = painter.layout_no_wrap(text.to_string(), font, fg);
    if galley.is_empty() {
        return;
    }
    let rect = anchor.anchor_size(at, galley.size());
    let bg = rect.expand2(egui::vec2(4.0, 2.5));
    painter.rect_filled(bg, 4.0, egui::Color32::from_black_alpha(195));
    painter.galley(rect.min, galley, fg);
}

/// Lon/lat bounds of the current viewport, with a small margin for lines
/// whose vertices sit just outside the screen.
fn view_lonlat_bounds(view: &MapView) -> (f64, f64, f64, f64) {
    let (w, h) = (view.width() as f64, view.height() as f64);
    let (west, north) = view.view_px_to_lonlat(0.0, 0.0);
    let (east, south) = view.view_px_to_lonlat(w, h);
    let span_lon = (east - west).abs().max(1e-6);
    let span_lat = (north - south).abs().max(1e-6);
    (
        west.min(east) - span_lon * 0.02,
        west.max(east) + span_lon * 0.02,
        south.min(north) - span_lat * 0.02,
        south.max(north) + span_lat * 0.02,
    )
}

/// Build a closed outline as an **open** egui polyline with the ring's
/// straightest vertex chosen as the seam (so the closing gap is invisible).
///
/// `egui::Shape::closed_line` uses `add_line_loop`, which disables miter
/// clipping (`CUT_OFF_SHARP_CORNERS = false`): a near-duplicate or hairpin
/// vertex gives a tiny miter length and a huge spike that shoots across the
/// map. Alert/zone outlines are full of coastal/county slivers, which is what
/// produced the long stray white lines. Open polylines cut sharp corners off
/// safely, so closing them manually avoids the miter explosion while keeping
/// ordinary corners crisp.
pub(super) fn closed_polyline_shape(
    pts: &[egui::Pos2],
    stroke: egui::Stroke,
) -> Option<egui::Shape> {
    let mut clean: Vec<egui::Pos2> = Vec::with_capacity(pts.len());
    for &p in pts {
        if clean
            .last()
            .is_none_or(|q: &egui::Pos2| q.distance(p) > 1e-3)
        {
            clean.push(p);
        }
    }
    while clean.len() > 1 && clean[0].distance(clean[clean.len() - 1]) <= 1e-3 {
        clean.pop();
    }
    match clean.len() {
        0 | 1 => return None,
        2 => return Some(egui::Shape::line_segment([clean[0], clean[1]], stroke)),
        _ => {}
    }
    let n = clean.len();
    let mut seam = 0usize;
    let mut straightest = -2.0f32;
    for i in 0..n {
        let prev = clean[(i + n - 1) % n];
        let cur = clean[i];
        let next = clean[(i + 1) % n];
        let a = (cur - prev).normalized();
        let b = (next - cur).normalized();
        let dot = a.dot(b);
        if dot > straightest {
            straightest = dot;
            seam = i;
        }
    }
    let mut line = Vec::with_capacity(n + 1);
    for k in 0..=n {
        line.push(clean[(seam + k) % n]);
    }
    Some(egui::Shape::line(line, stroke))
}

pub(super) fn stroke_closed_polyline(
    painter: &egui::Painter,
    pts: &[egui::Pos2],
    stroke: egui::Stroke,
) {
    if let Some(shape) = closed_polyline_shape(pts, stroke) {
        painter.add(shape);
    }
}

/// Does this polygon overlap the viewport? Cheap per-frame reject before
/// projecting and triangulating the (often continental) WPC geometry.
fn polygon_in_bounds(polygon: &[Vec<(f64, f64)>], bounds: (f64, f64, f64, f64)) -> bool {
    let (min_lon, max_lon, min_lat, max_lat) = bounds;
    let (mut lo_lon, mut hi_lon) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut lo_lat, mut hi_lat) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut any = false;
    for ring in polygon {
        for &(lon, lat) in ring {
            any = true;
            lo_lon = lo_lon.min(lon);
            hi_lon = hi_lon.max(lon);
            lo_lat = lo_lat.min(lat);
            hi_lat = hi_lat.max(lat);
        }
    }
    any && hi_lon >= min_lon && lo_lon <= max_lon && hi_lat >= min_lat && lo_lat <= max_lat
}

/// WPC PWPF amount/probability overlay. Vector layers get the same
/// fill-under-radar + outline-over-radar treatment as the outlooks; the ice
/// products are a raster GroundOverlay and paint only in the fill pass.
fn draw_pwpf(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &mut StormApp,
    fills: bool,
) {
    if !app.state.show_pwpf {
        return;
    }
    // Fills are static art: skip their triangulation while the user is
    // dragging/zooming, then paint them once the view settles. Outlines stay.
    let bounds = view_lonlat_bounds(view);
    // Fills are static art: while the view is moving (drag/wheel/pinch),
    // skip their projection + earcut work and paint only the outlines, then
    // repaint once the view settles.
    if fills && app.radar_view_change_at.elapsed() < std::time::Duration::from_millis(120) {
        painter
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
        return;
    }
    // Raster ice overlays arrive as RGBA; turn them into an egui texture once.
    if fills && app.state.pwpf_tex.is_none() {
        if let Some(image) = app.state.pwpf_image.clone() {
            let texture = painter.ctx().load_texture(
                "wpc-pwpf",
                (*image).clone(),
                egui::TextureOptions::LINEAR,
            );
            app.state.pwpf_tex = Some(texture);
        }
    }
    let Some(layer) = app.state.pwpf_layer.as_ref() else {
        return;
    };
    match &layer.geometry {
        radar_core::pwpf::PwpfGeometry::Vector(features) => {
            let fill_alpha = (app.state.pwpf_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
            let scale = app.sidebar_scale.max(0.5);
            let mut placed_labels: Vec<egui::Rect> = Vec::new();
            for (feature_index, feature) in features.iter().enumerate() {
                let [red, green, blue] = feature.color;
                let color = egui::Color32::from_rgb(red, green, blue);
                let emphasized = !fills
                    && (app.state.pwpf_hover == Some(PwpfHit::Feature(feature_index))
                        || app.state.pwpf_detail == Some(PwpfHit::Feature(feature_index)));
                for polygon in &feature.polygons {
                    if !polygon_in_bounds(polygon, bounds) {
                        continue;
                    }
                    let rings: Vec<Vec<egui::Pos2>> = polygon
                        .iter()
                        .map(|ring| project_ring(ring, view, origin))
                        .collect();
                    if fills {
                        if fill_alpha > 0
                            && let Some(mesh) = triangulate(
                                &rings,
                                egui::Color32::from_rgba_unmultiplied(red, green, blue, fill_alpha),
                            )
                        {
                            painter.add(egui::Shape::mesh(mesh));
                        }
                    } else {
                        for pts in &rings {
                            if pts.len() >= 3 {
                                if emphasized {
                                    stroke_closed_polyline(
                                        painter,
                                        pts,
                                        egui::Stroke::new(6.0, color.gamma_multiply(0.30)),
                                    );
                                }
                                stroke_closed_polyline(
                                    painter,
                                    pts,
                                    egui::Stroke::new(if emphasized { 3.2 } else { 1.2 }, color),
                                );
                            }
                        }
                        // Put the band's amount/probability on the map, the
                        // way WPC labels its own contours. Always use the
                        // full-resolution ring, even during a drag, so the
                        // number neither moves nor vanishes. The label goes at
                        // the ring's average when that lies in the band; if it
                        // landed in a nested band's hole (WPC cuts the 2"+
                        // area out of the 1" ring), it moves to the widest
                        // open slice of the band instead.
                        if let Some(full_ring) = polygon.first().filter(|r| r.len() >= 3) {
                            let full_outer = &rings[0];
                            let (min_x, max_x) = full_outer
                                .iter()
                                .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
                                    (lo.min(p.x), hi.max(p.x))
                                });
                            let (min_y, max_y) = full_outer
                                .iter()
                                .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
                                    (lo.min(p.y), hi.max(p.y))
                                });
                            if max_x - min_x >= 24.0 * scale
                                && max_y - min_y >= 12.0 * scale
                                && !feature.label.is_empty()
                            {
                                let (mut lon, mut lat) = (0.0f64, 0.0f64);
                                for &(lo, la) in full_ring {
                                    lon += lo;
                                    lat += la;
                                }
                                let (lon, lat) =
                                    (lon / full_ring.len() as f64, lat / full_ring.len() as f64);
                                let (vx, vy) = view.lonlat_to_view_px(lon, lat);
                                let preferred =
                                    egui::pos2(origin.x + vx as f32, origin.y + vy as f32);
                                if let Some(at) = band_label_point(preferred, &rings) {
                                    let text = if !layer.product.is_probability()
                                        && !feature.label.contains('"')
                                    {
                                        format!("{}\"", feature.label)
                                    } else {
                                        feature.label.clone()
                                    };
                                    let font = egui::FontId::proportional(10.5 * scale);
                                    let galley = painter.layout_no_wrap(
                                        text.clone(),
                                        font.clone(),
                                        egui::Color32::WHITE,
                                    );
                                    let rect =
                                        egui::Rect::from_center_size(at, galley.size()).expand(2.0);
                                    if !placed_labels.iter().any(|r| r.intersects(rect)) {
                                        placed_labels.push(rect);
                                        draw_tag_label(
                                            painter,
                                            at,
                                            egui::Align2::CENTER_CENTER,
                                            &text,
                                            font,
                                            egui::Color32::WHITE,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        radar_core::pwpf::PwpfGeometry::Raster(raster) => {
            let (west, south, north, east) = (
                raster.bounds[1],
                raster.bounds[0],
                raster.bounds[2],
                raster.bounds[3],
            );
            let (x0, y0) = view.lonlat_to_view_px(west, north);
            let (x1, y1) = view.lonlat_to_view_px(east, south);
            let rect = egui::Rect::from_min_max(
                egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
                egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
            );
            if !fills {
                if app.state.pwpf_hover == Some(PwpfHit::Raster)
                    || app.state.pwpf_detail == Some(PwpfHit::Raster)
                {
                    painter.rect_stroke(
                        rect,
                        0.0,
                        egui::Stroke::new(2.0, egui::Color32::from_rgb(0, 153, 255)),
                        egui::StrokeKind::Inside,
                    );
                }
                return;
            }
            let Some(texture) = app.state.pwpf_tex.as_ref() else {
                return;
            };
            let alpha = (app.state.pwpf_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
            painter.image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::from_white_alpha(alpha),
            );
        }
    }
}

/// WPC Winter Storm Severity Index overlay. `fills == true` paints the
/// impact areas under the radar; `fills == false` repaints only their
/// outlines above the echoes, matching the SPC two-pass pattern.
fn draw_wpc(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
    fills: bool,
) {
    if !app.state.show_wpc || app.state.wpc_layers.is_empty() {
        return;
    }
    if fills && app.radar_view_change_at.elapsed() < std::time::Duration::from_millis(120) {
        painter
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
        return;
    }
    let bounds = view_lonlat_bounds(view);
    let fill_alpha = (app.state.wpc_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    for (layer_index, layer) in app.state.wpc_layers.iter().enumerate() {
        let mut features: Vec<(usize, &radar_core::wssi::WssiFeature)> =
            layer.features.iter().enumerate().collect();
        features.sort_by_key(|(_, feature)| feature.impact.rank());
        for (feature_index, feature) in features {
            let [red, green, blue] = feature.impact.color();
            let color = egui::Color32::from_rgb(red, green, blue);
            let hovered = !fills && app.state.wpc_hover == Some((layer_index, feature_index));
            for polygon in &feature.polygons {
                if !polygon_in_bounds(polygon, bounds) {
                    continue;
                }
                let rings: Vec<Vec<egui::Pos2>> = polygon
                    .iter()
                    .map(|ring| project_ring(ring, view, origin))
                    .collect();
                if fills {
                    if fill_alpha > 0
                        && let Some(mesh) = triangulate(
                            &rings,
                            egui::Color32::from_rgba_unmultiplied(red, green, blue, fill_alpha),
                        )
                    {
                        painter.add(egui::Shape::mesh(mesh));
                    }
                } else {
                    for pts in &rings {
                        if pts.len() >= 3 {
                            if hovered {
                                stroke_closed_polyline(
                                    painter,
                                    pts,
                                    egui::Stroke::new(6.0, color.gamma_multiply(0.30)),
                                );
                            }
                            stroke_closed_polyline(
                                painter,
                                pts,
                                egui::Stroke::new(if hovered { 3.2 } else { 1.4 }, color),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// SPC convective-outlook overlay, all products for the selected day at once:
/// categorical plus the tornado/wind/hail probability bands.
///
/// `fills == true` paints translucent fills for every product (called *under*
/// the radar so echoes stay crisp); `fills == false` paints every product's
/// boundary outlines (called *over* the radar so they stay legible across
/// rain). The fill slider controls all products, including the tornado, wind
/// and hail probability areas — not just the categorical risk bands.
/// Colors come straight from SPC's GeoJSON, so the overlay matches their maps.
fn draw_outlooks(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
    fills: bool,
) -> Vec<crate::state::OutlookLabelHit> {
    if !app.state.show_outlook {
        return Vec::new();
    }
    if fills && app.radar_view_change_at.elapsed() < std::time::Duration::from_millis(120) {
        painter
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
        return Vec::new();
    }
    // Every product loaded for the current day. The fallback keeps a
    // pre-existing single `outlook` drawing while the four-product set is
    // still arriving (e.g. right after launch).
    let products: Vec<&radar_core::outlooks::Outlook> = if app.state.outlooks.is_empty() {
        app.state.outlook.iter().collect()
    } else {
        app.state.outlooks.iter().collect()
    };
    let products: Vec<&radar_core::outlooks::Outlook> = products
        .into_iter()
        .filter(|o| o.day == app.state.outlook_day)
        .collect();
    if products.is_empty() {
        return Vec::new(); // a newer day/product is on its way; don't draw a stale one
    }
    let fill_alpha = (app.state.outlook_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    // Label/outline sizing follows the same HiDPI scale the rest of the map
    // uses, so labels stay proportional on a 4K desktop and a phone.
    let scale = app.sidebar_scale.max(0.5);
    let mut label_candidates: Vec<OutlookLabel> = Vec::new();

    for o in products {
        // ALL draws every product together; picking one type narrows the
        // map to that product (the legend/discussion still follow it).
        if !app.state.outlook_all_types && o.ty != app.state.outlook_type {
            continue;
        }
        let categorical = o.ty == radar_core::outlooks::OutlookType::Categorical;
        for f in o.sorted_features() {
            let stroke = egui::Color32::from_rgb(f.stroke[0], f.stroke[1], f.stroke[2]);
            for poly in &f.polygons {
                let rings: Vec<Vec<egui::Pos2>> = poly
                    .iter()
                    .map(|ring| project_ring(ring, view, origin))
                    .collect();
                if fills {
                    let fill = egui::Color32::from_rgba_unmultiplied(
                        f.fill[0], f.fill[1], f.fill[2], fill_alpha,
                    );
                    if let Some(mesh) = triangulate(&rings, fill) {
                        painter.add(egui::Shape::mesh(mesh));
                    }
                } else {
                    // The same DN appears in every product's band set, so the
                    // hover has to match on product as well as DN — otherwise
                    // all four products glow at once (or none did, when the
                    // hovered product wasn't the selected one).
                    let hovered = app.state.outlook_hover_ty == Some(o.ty)
                        && app.state.outlook_hover == Some(f.dn);
                    let width = if hovered {
                        3.5
                    } else if categorical {
                        1.6
                    } else {
                        1.4
                    };
                    for pts in &rings {
                        if pts.len() >= 3 {
                            stroke_closed_polyline(painter, pts, egui::Stroke::new(width, stroke));
                        }
                    }
                    // Text label for the area, in SPC's own colour (the same
                    // `stroke` that outlines it), and drawn *on* that outline
                    // so it is unambiguous which boundary it names. Collected
                    // here and placed after the loop, because nested bands all
                    // want the same spot and have to be fanned apart.
                    let outer = rings.iter().filter(|r| r.len() >= 3).max_by(|a, b| {
                        ring_area(a)
                            .partial_cmp(&ring_area(b))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    if let Some(outer) = outer {
                        let candidates = ring_label_candidates(outer);
                        if !candidates.is_empty() {
                            label_candidates.push(OutlookLabel {
                                candidates,
                                text: outlook_label_text(f, o.ty),
                                color: label_text_color(f.stroke),
                                dn: f.dn,
                                categorical,
                                ty: o.ty,
                            });
                        }
                    }
                }
            }
        }
    }

    // Place the labels last, so each one can be nudged clear of the ones
    // already down. Nested bands all want the same centre — a 15% WIND area
    // and the 5% HAIL area inside it share a centroid — and overprinted
    // text is unreadable. The most severe category goes down first: it is
    // the one that most deserves the prime, unobstructed spot.
    place_outlook_labels(painter, label_candidates, label_font_px(scale))
}

/// One outlook risk area's map label, awaiting placement.
///
/// The label is drawn *on* its own outline rather than floating in the middle
/// of the shape: with nested bands and ALL mode every label otherwise lands on
/// the same centroid and it is impossible to tell which outline a number
/// belongs to. ASCII contour maps solve this the same way — the line breaks
/// behind the text and re-emerges on either side.
struct OutlookLabel {
    /// Points along the area's largest outline, in screen space, ordered
    /// around the ring starting at its topmost vertex.
    candidates: Vec<egui::Pos2>,
    text: String,
    color: egui::Color32,
    dn: u16,
    categorical: bool,
    ty: radar_core::outlooks::OutlookType,
}

/// Preferred bearing for a band's label, in screen space (y grows down).
///
/// Each product gets its own quadrant and severity nudges it further around,
/// so nested bands spread into a readable fan without any dependence on what
/// else is currently on screen.
fn outlook_label_bearing(ty: radar_core::outlooks::OutlookType, dn: u16) -> egui::Vec2 {
    use radar_core::outlooks::OutlookType as T;
    let base = match ty {
        T::Categorical => 225.0, // upper left
        T::Tornado => 315.0,     // upper right
        T::Wind => 45.0,         // lower right
        T::Hail => 135.0,        // lower left
    };
    let deg = base + dn as f32 * 4.0;
    let r = deg.to_radians();
    egui::vec2(r.cos(), r.sin())
}

/// Average of a sampled ring, used as the origin for the bearing test.
fn label_centroid(points: &[egui::Pos2]) -> egui::Pos2 {
    let n = points.len().max(1) as f32;
    let sum = points
        .iter()
        .fold(egui::Vec2::ZERO, |acc, p| acc + p.to_vec2());
    (sum / n).to_pos2()
}

/// Candidate points ordered by how well they match the band's fixed bearing.
///
/// The order is a function of the polygon alone, so it does not change when
/// the map is panned (a translation leaves every offset from the centroid
/// identical) or zoomed (only the length scales). That is what keeps labels
/// from jumping between positions while dragging.
fn outlook_label_anchor_order(
    candidates: &[egui::Pos2],
    ty: radar_core::outlooks::OutlookType,
    dn: u16,
) -> Vec<egui::Pos2> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let dir = outlook_label_bearing(ty, dn);
    let centroid = label_centroid(candidates);
    let mut order: Vec<(f32, egui::Pos2)> = candidates
        .iter()
        .map(|&p| {
            let d = p - centroid;
            let len = d.length().max(0.001);
            (d.dot(dir) / len, p)
        })
        .collect();
    order.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    order.into_iter().map(|(_, p)| p).collect()
}

/// Draw each label on its own risk-area outline.
///
/// Categorical bands go down first (the risk levels are the headline reading),
/// then the probability bands by severity.
///
/// Each label is anchored to a fixed bearing around its own area — assigned by
/// product and severity — rather than to wherever it happens to fit. The
/// earlier "furthest from the labels already placed" rule depended on which
/// labels were on screen, so every pan reshuffled the whole set and the text
/// appeared to jump around the map. A fixed bearing depends only on the
/// polygon, so panning and zooming cannot move it: translation leaves every
/// direction from the centroid unchanged, and zoom only scales it.
fn place_outlook_labels(
    painter: &egui::Painter,
    mut labels: Vec<OutlookLabel>,
    font_px: f32,
) -> Vec<crate::state::OutlookLabelHit> {
    labels.sort_by_key(|l| (!l.categorical, std::cmp::Reverse(l.dn)));
    let font = egui::FontId::proportional(font_px);
    let clip = painter.clip_rect();
    let mut taken: Vec<egui::Rect> = Vec::new();
    let mut hits: Vec<crate::state::OutlookLabelHit> = Vec::new();
    for label in labels {
        let galley = painter.layout_no_wrap(label.text.clone(), font.clone(), label.color);
        if galley.is_empty() {
            continue;
        }
        // Padding around the glyphs: the plate breaks the line cleanly and
        // stops two labels touching.
        let size = galley.size() + egui::vec2(8.0, 5.0);
        if label.candidates.is_empty() {
            continue;
        }
        let order = outlook_label_anchor_order(&label.candidates, label.ty, label.dn);
        let Some((&anchor, rest)) = order.split_first() else {
            continue;
        };
        let mut rect = egui::Rect::from_center_size(anchor, size);
        // Resolve a collision from the fixed candidate order, never from what
        // is currently on screen. The anchor and the fallback are functions of
        // the polygon alone, so panning or zooming cannot reshuffle them.
        if taken.iter().any(|t| t.intersects(rect.expand(2.0))) {
            let Some(&next) = rest.iter().find(|&&at| {
                let candidate = egui::Rect::from_center_size(at, size);
                !taken.iter().any(|t| t.intersects(candidate.expand(2.0)))
            }) else {
                continue;
            };
            rect = egui::Rect::from_center_size(next, size);
        }
        // Reserve the spot even when it is off-screen: a label entering the
        // viewport must not push an already-visible neighbour somewhere else.
        taken.push(rect);
        if !clip.contains_rect(rect) {
            continue; // off-screen labels are noise
        }
        // A dark plate in the band's own colour: the outline stops at the
        // plate and continues past it, which is what ties the text to this
        // particular boundary.
        painter.rect_filled(rect, 3.5, egui::Color32::from_black_alpha(215));
        painter.rect_stroke(
            rect,
            3.5,
            egui::Stroke::new(0.9, label.color.gamma_multiply(0.55)),
            egui::StrokeKind::Inside,
        );
        painter.galley(rect.min + egui::vec2(4.0, 2.5), galley, label.color);
        hits.push(crate::state::OutlookLabelHit {
            rect,
            ty: label.ty,
            dn: label.dn,
        });
    }
    hits
}

/// Switch to the NEXRAD site nearest a clicked observation station.
///
/// Used by the synoptic and Ambient station popups, whose detail fetch follows
/// the selected radar's coverage. Rain/snow totals deliberately do not call
/// this: their table is for the current site and clicking a station there must
/// leave the watched radar alone. Same "nearest radar" rule the
/// historical-warning jump uses, without moving the view.
fn select_nearest_radar(app: &mut StormApp, lat: f64, lon: f64) {
    let Some(site) = radar_core::sites::SITES.iter().min_by(|a, b| {
        let da = radar_render::surface_distance_m(a.longitude, a.latitude, lon, lat);
        let db = radar_render::surface_distance_m(b.longitude, b.latitude, lon, lat);
        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
    }) else {
        return;
    };
    app.select_site(site.id);
}

/// Points spaced along a screen-space ring, for on-outline label placement.
///
/// Walks the ring from its topmost vertex so labels sit at the top of their
/// band when nothing is in the way, and caps the count so a very detailed
/// SPC polygon doesn't cost anything noticeable per frame.
fn ring_label_candidates(ring: &[egui::Pos2]) -> Vec<egui::Pos2> {
    let n = ring.len();
    if n < 3 {
        return Vec::new();
    }
    // Start at the topmost vertex: the natural reading spot for a label.
    let start = ring
        .iter()
        .enumerate()
        .min_by(|a, b| {
            a.1.y
                .partial_cmp(&b.1.y)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map_or(0, |(i, _)| i);
    // Sample at a fixed *fraction* of the perimeter, not a fixed pixel
    // spacing. A zoom is a uniform scale about the view centre, so the same
    // fraction lands on the same spot of the outline at every zoom; pixel
    // spacing re-sampled the ring differently as it grew, which is what made
    // the labels hop along the border while zooming. A constant count also
    // keeps the cost flat for very detailed SPC polygons.
    const STEPS: usize = 64;
    let mut walked = Vec::with_capacity(n + 1);
    walked.push(0.0f32);
    let mut total = 0.0f32;
    for k in 0..n {
        let a = ring[(start + k) % n];
        let b = ring[(start + k + 1) % n];
        total += (b - a).length();
        walked.push(total);
    }
    if total <= 1e-4 {
        return Vec::new();
    }
    // Exactly STEPS points, at i/STEPS of the way around. The count and the
    // fractions are fixed, so scaling the ring only scales the result.
    let mut out = Vec::with_capacity(STEPS);
    let mut seg = 0usize;
    for i in 0..STEPS {
        let target = total * i as f32 / STEPS as f32;
        while seg + 1 < walked.len() && walked[seg + 1] < target {
            seg += 1;
        }
        let seg_len = walked[seg + 1] - walked[seg];
        let t = if seg_len > 1e-6 {
            (target - walked[seg]) / seg_len
        } else {
            0.0
        };
        let a = ring[(start + seg) % n];
        let b = ring[(start + seg + 1) % n];
        out.push(a + (b - a) * t);
    }
    out
}

/// Text label for one outlook risk area.
///
/// Categorical areas carry SPC's own short code ("MRGL", "SLGT", "ENH",
/// "MDT", "HIGH"); probability areas carry the chance plus the hazard, which
/// is how SPC writes them on its own maps ("10% TOR", "15% WIND"). The short
/// hazard tag is what keeps ALL mode readable, where the categorical and
/// probability outlines are drawn on top of one another and a bare "10%" would
/// not say a chance of *what*.
fn outlook_label_text(
    f: &radar_core::outlooks::OutlookFeature,
    ty: radar_core::outlooks::OutlookType,
) -> String {
    // SPC's conditional-intensity areas are labelled "CIG1" in the raw data,
    // which says nothing about the hazard. Name both, the same way the
    // probability bands do.
    if f.label.trim().to_ascii_uppercase().starts_with("CIG") {
        let hazard = ty.short();
        return if hazard.is_empty() {
            f.label.trim().to_uppercase()
        } else {
            format!("{} {}", f.label.trim().to_uppercase(), hazard)
        };
    }
    if ty.is_probability() {
        let hazard = ty.short();
        if hazard.is_empty() {
            f.probability_text()
        } else {
            format!("{} {}", f.probability_text(), hazard)
        }
    } else if f.label.trim().is_empty() {
        f.name.clone()
    } else {
        f.label.trim().to_uppercase()
    }
}

/// Text/plate colour for an outline label.
///
/// SPC ships a few features with a pure-black `stroke` (the conditional
/// intensity areas), which on the dark label plate is invisible — the plate
/// alone showed up as a black box. Lighten anything too dark to read while
/// keeping the hue, so the label still matches its outline.
fn label_text_color(rgb: [u8; 3]) -> egui::Color32 {
    let lum = 0.2126 * rgb[0] as f32 + 0.7152 * rgb[1] as f32 + 0.0722 * rgb[2] as f32;
    // Below this the text disappears against the near-black plate.
    let t = if lum < 60.0 {
        0.72
    } else if lum < 110.0 {
        0.5
    } else if lum < 160.0 {
        0.22
    } else {
        0.0
    };
    let mix = |c: u8| {
        (c as f32 + (255.0 - c as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    egui::Color32::from_rgb(mix(rgb[0]), mix(rgb[1]), mix(rgb[2]))
}

/// Shoelace area of a screen-space ring (absolute value).
/// Ray-casting point-in-ring test for placing a label inside its band.
fn ring_contains(ring: &[egui::Pos2], p: egui::Pos2) -> bool {
    let mut inside = false;
    let mut j = ring.len().saturating_sub(1);
    for i in 0..ring.len() {
        let a = ring[i];
        let b = ring[j];
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn ring_area(ring: &[egui::Pos2]) -> f32 {
    if ring.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..ring.len() {
        let a = ring[i];
        let b = ring[(i + 1) % ring.len()];
        sum += a.x * b.y - b.x * a.y;
    }
    (sum * 0.5).abs()
}

/// Where to put a PWPF band's number: the preferred spot when it lies inside
/// the band, otherwise the centre of the widest horizontal slice of the band.
///
/// WPC nests its amount bands — the 1" ring has the 2"+ area cut out as a
/// hole — so the average of a ring's vertices can fall inside the *next* band
/// and label the 1" area inside the 2" one. The widest slice guarantees the
/// number lands in open band (outer ring minus every hole), and its fixed
/// sampling keeps the spot steady while panning or zooming.
fn band_label_point(preferred: egui::Pos2, rings: &[Vec<egui::Pos2>]) -> Option<egui::Pos2> {
    let outer = rings.first().filter(|r| r.len() >= 3)?;
    let in_band = |p: egui::Pos2| {
        ring_contains(outer, p)
            && !rings[1..]
                .iter()
                .any(|hole| hole.len() >= 3 && ring_contains(hole, p))
    };
    if in_band(preferred) {
        return Some(preferred);
    }
    let (min_y, max_y) = outer
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
            (lo.min(p.y), hi.max(p.y))
        });
    if max_y - min_y < 1.0 {
        return None;
    }
    const ROWS: usize = 32;
    let mut best: Option<(f32, egui::Pos2)> = None;
    for row in 1..ROWS {
        let y = min_y + (max_y - min_y) * row as f32 / ROWS as f32;
        // Even-odd crossings of every ring: sorted x pairs alternate between
        // inside the band and inside a hole.
        let mut xs: Vec<f32> = Vec::new();
        for ring in rings {
            let n = ring.len();
            for i in 0..n {
                let a = ring[i];
                let b = ring[(i + 1) % n];
                if (a.y > y) != (b.y > y) {
                    let t = (y - a.y) / (b.y - a.y);
                    xs.push(a.x + (b.x - a.x) * t);
                }
            }
        }
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mut i = 0;
        while i + 1 < xs.len() {
            let width = xs[i + 1] - xs[i];
            if width > 0.0 && best.is_none_or(|(best_width, _)| width > best_width) {
                best = Some((width, egui::pos2((xs[i] + xs[i + 1]) * 0.5, y)));
            }
            i += 2;
        }
    }
    best.map(|(_, at)| at)
}

/// Label font size for an outlook risk area, in points.
fn label_font_px(scale: f32) -> f32 {
    // Slightly below the map's own text: the plate has to sit on a thin
    // boundary without swallowing it, and several bands are nested closely.
    (10.5 * scale).clamp(10.0, 17.0)
}

/// Open the SPC outlook discussion for an area the user clicked, promoting
/// that product to the legend/detail view.
fn open_outlook_detail(app: &mut StormApp, o: &radar_core::outlooks::Outlook, dn: u16) {
    app.state.outlook = Some(o.clone());
    app.state.outlook_type = o.ty;
    app.state.outlook_hover = None;
    app.state.outlook_hover_ty = None;
    app.state.outlook_detail_open = true;
    app.state.outlook_detail_dn = Some(dn);
    let day = app.state.outlook_day;
    if app.state.outlook_discussion_requested != Some(day) {
        app.state.outlook_discussion_requested = Some(day);
        let _ = app.tx.send(crate::app::DataCmd::LoadOutlookDiscussion(day));
    }
}

/// Project one lon/lat ring into a screen-space ring of `Pos2`s.
pub(super) fn project_ring(
    ring: &[(f64, f64)],
    view: &MapView,
    origin: egui::Pos2,
) -> Vec<egui::Pos2> {
    ring.iter()
        .map(|&(lon, lat)| {
            let (vx, vy) = view.lonlat_to_view_px(lon, lat);
            egui::pos2(origin.x + vx as f32, origin.y + vy as f32)
        })
        .collect()
}

/// Triangulate a set of rings (`[exterior, hole, ...]`) into an egui `Mesh`
/// using earcut. Outlook polygons are strongly concave, unlike most warning
/// polygons, so a fan fill (egui's `convex_polygon`) would spill outside the
/// shapes — earcut gives exact concave + holed fills.
pub(super) fn triangulate(rings: &[Vec<egui::Pos2>], color: egui::Color32) -> Option<egui::Mesh> {
    if rings.is_empty() || rings[0].len() < 3 {
        return None;
    }
    let mut verts: Vec<f64> = Vec::new();
    let mut holes: Vec<usize> = Vec::new();
    let mut all: Vec<egui::Pos2> = Vec::new();
    for (i, ring) in rings.iter().enumerate() {
        // GeoJSON rings repeat the first vertex at the end; earcut wants each
        // ring open (a duplicated point makes a zero-area edge).
        let mut pts: &[egui::Pos2] = ring.as_slice();
        if pts.len() >= 2 && pts[0] == pts[pts.len() - 1] {
            pts = &pts[..pts.len() - 1];
        }
        if pts.len() < 3 {
            if i == 0 {
                return None;
            }
            continue;
        }
        if i > 0 {
            holes.push(all.len());
        }
        for p in pts {
            verts.push(p.x as f64);
            verts.push(p.y as f64);
            all.push(*p);
        }
    }
    if all.len() < 3 {
        return None;
    }
    let indices = earcutr::earcut(&verts, &holes, 2).ok()?;
    if indices.is_empty() {
        return None;
    }
    let mut mesh = egui::Mesh::default();
    for p in &all {
        mesh.colored_vertex(*p, color);
    }
    for tri in indices.chunks_exact(3) {
        mesh.add_triangle(tri[0] as u32, tri[1] as u32, tri[2] as u32);
    }
    Some(mesh)
}

/// NWS warning polygons, colored by event type.
/// Whether the historical-warning overlay belongs on screen: a day is
/// loaded that matches the selected archive day, and the user is either
/// browsing that day's list or looking at that era's radar.
pub(super) fn archive_overlay_active(app: &StormApp) -> bool {
    if !app.state.show_alerts {
        return false;
    }
    let Some(day) = app.state.archive_warnings_date else {
        return false;
    };
    if day != app.state.archive_date {
        return false;
    }
    let browsing = app.state.alerts_popup_open
        && matches!(
            app.state.alerts_tab,
            crate::state::AlertsTab::Archive | crate::state::AlertsTab::ArchiveStation
        );
    browsing || app.state.mode == crate::state::Mode::Archive
}

/// Index (into `state.archive_warnings`) of the historical polygon under a
/// map point, when the overlay is active.
fn archive_click_target(
    app: &StormApp,
    view: &MapView,
    lon: f64,
    lat: f64,
    cx: f64,
    cy: f64,
) -> Option<usize> {
    if !archive_overlay_active(app) {
        return None;
    }
    let hit = super::alerts::warning_stack_at(
        super::alerts::archive_display_set(&app.state, archive_overlay_active(app)),
        lon,
        lat,
        |lo, la| view.lonlat_to_view_px(lo, la),
        cx,
        cy,
        WARNING_EDGE_PX,
    );
    let id = hit.first()?.id.as_str();
    app.state
        .archive_warning_view
        .iter()
        .position(|w| w.id == id)
}

/// The historical warnings of the selected archive day: calm outlines
/// (the live warnings own the loud styling), a hover highlight, and a
/// dwell tooltip that names the event and what a click will do.
fn draw_archive_warnings(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
) {
    if !archive_overlay_active(app) {
        return;
    }
    let now = painter.ctx().input(|i| i.time);
    let hovered_id = app.state.archive_hover.as_deref();
    let set = super::alerts::archive_display_set(&app.state, archive_overlay_active(app));
    for w in set {
        let Some(rings) = &w.polygon else { continue };
        let hovered = hovered_id == Some(w.id.as_str());
        let color = super::alerts::warning_color(w);
        let stroke = egui::Stroke::new(
            if hovered { 2.4 } else { 1.2 },
            if hovered {
                color
            } else {
                color.gamma_multiply(0.65)
            },
        );
        for ring in rings {
            let pts = project_ring(ring, view, origin);
            if pts.len() >= 3 {
                stroke_closed_polyline(painter, &pts, stroke);
            }
        }
    }

    // Dwell tooltip, drawn last so it sits over the outlines.
    if let Some(id) = hovered_id
        && now - app.state.archive_hover_at >= 1.0
        && let Some(w) = app.state.archive_warning_view.iter().find(|w| w.id == id)
    {
        let tz = crate::timefmt::central();
        let Some(issued) = app
            .state
            .archive_warnings
            .iter()
            .find(|h| h.id == id)
            .map(|h| {
                h.issued
                    .with_timezone(tz)
                    .format("%b %-d %H:%M")
                    .to_string()
            })
        else {
            return;
        };
        let expires = w.expires.with_timezone(tz).format("%H:%M");
        let text = format!(
            "historical · {} · WFO {} · {} → {} CDT · click: NWS text + radar",
            w.event, w.office, issued, expires
        );
        if let Some(p) = painter.ctx().pointer_hover_pos() {
            draw_tag_label(
                painter,
                p + egui::vec2(12.0, 10.0),
                egui::Align2::LEFT_TOP,
                &text,
                egui::FontId::proportional(12.0),
                super::alerts::warning_color(w),
            );
        }
    }
}

fn draw_warnings(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &StormApp) {
    if !app.state.show_alerts && !app.state.show_watches {
        return;
    }
    // Today's warnings over a past scan would be a sync lie: in archive mode
    // the archive day's polygons (time-filtered) are the warning layer.
    if !super::alerts::showing_live_radar(&app.state) {
        return;
    }
    // egui time drives the flash; request_repaint below keeps it animating.
    let now = painter.ctx().input(|i| i.time);
    let mut animating = false;
    let bounds = view_lonlat_bounds(view);

    for w in &app.state.alerts {
        if !super::alerts::visible_on_map(&app.state, w) {
            continue;
        }
        let Some(rings) = &w.polygon else { continue };
        // The map now carries every national watch/advisory plus the
        // station-radius warnings; reject off-screen polygons before
        // projecting and triangulating them.
        if !polygon_in_bounds(rings, bounds) {
            continue;
        }
        let color = super::alerts::warning_color(w);
        let watch = super::alerts::is_watch_layer(w);

        // Glow strength: 1.0 while the row is hovered in the alerts browser,
        // 0.8 for the warning the map pointer is on (a touch gentler —
        // pointing at the map should hint, not shout), 0.35 for the rest of a
        // stack the pointer is standing on (so overlapping warnings all light
        // up while the one a click opens is unmistakable), and a flash that
        // settles into a steady highlight for the alert last jumped to (so
        // the clicked one stays identifiable).
        let hovered_list = app.state.alerts_hover.as_deref() == Some(w.id.as_str());
        let stack_pos = app.state.alerts_map_stack.iter().position(|id| id == &w.id);
        let focus_fade = if app.state.alerts_focus.as_deref() == Some(w.id.as_str()) {
            let age = (now - app.state.alerts_focus_at).max(0.0);
            Some((1.0 - age / 3.0).clamp(0.0, 1.0))
        } else {
            None
        };
        let glow: f32 = if hovered_list {
            1.0
        } else if let Some(pos) = stack_pos {
            if pos == 0 { 0.8 } else { 0.35 }
        } else {
            focus_fade.map_or(0.0, |f| 0.35 + 0.65 * f) as f32
        };
        let pulse = (0.5 + 0.5 * (now * 5.0).sin()) as f32;
        let intensity = glow * (0.65 + 0.35 * pulse);
        if glow > 0.0 {
            animating = true;
        }

        // Zone-based alerts arrive as a set of county/zone ring groups. Draw
        // each cell with its own outline (the NWS county grid), but level of
        // detail by screen size: zoomed out to CONUS, hundreds of alerts ×
        // dozens of rings × hundreds of vertices would otherwise project and
        // earcut hundreds of thousands of points every frame. Tiny rings are
        // skipped, mid-sized ones decimated, and near-invisible fills skipped.
        let px_per_lon_deg = 256.0 * 2f64.powf(view.zoom) / 360.0;
        let projected: Vec<(Vec<egui::Pos2>, f32)> = rings
            .iter()
            .filter_map(|ring| {
                if ring.len() < 3 {
                    return None;
                }
                let (mut lo_lon, mut hi_lon) = (f64::INFINITY, f64::NEG_INFINITY);
                let (mut lo_lat, mut hi_lat) = (f64::INFINITY, f64::NEG_INFINITY);
                for &(lon, lat) in ring {
                    lo_lon = lo_lon.min(lon);
                    hi_lon = hi_lon.max(lon);
                    lo_lat = lo_lat.min(lat);
                    hi_lat = hi_lat.max(lat);
                }
                let mid_lat = ((lo_lat + hi_lat) * 0.5).clamp(-80.0, 80.0);
                let lat_scale = 1.0 / mid_lat.to_radians().cos().max(0.15);
                let w_px = (hi_lon - lo_lon) * px_per_lon_deg;
                let h_px = (hi_lat - lo_lat) * px_per_lon_deg * lat_scale;
                let extent = w_px.max(h_px) as f32;
                if extent < 1.2 {
                    return None;
                }
                let max_pts = if extent < 10.0 {
                    8
                } else if extent < 28.0 {
                    16
                } else if extent < 64.0 {
                    32
                } else {
                    usize::MAX
                };
                let step = if max_pts == usize::MAX {
                    1
                } else {
                    (ring.len() / max_pts).max(1)
                };
                let pts: Vec<egui::Pos2> = ring
                    .iter()
                    .step_by(step)
                    .map(|&(lon, lat)| {
                        let (vx, vy) = view.lonlat_to_view_px(lon, lat);
                        egui::pos2(origin.x + vx as f32, origin.y + vy as f32)
                    })
                    .collect();
                (pts.len() >= 3).then_some((pts, extent))
            })
            .collect();
        // Filled at rest; the wash clears while the pointer is on it so the
        // radar is visible where the user is looking. The sliders scale the
        // resting fill for both warnings and the watch/advisory layer (watch
        // and advisory default 5%).
        let fill = if watch {
            watch_fill_alpha(intensity, app.state.watch_fill)
        } else {
            warning_fill_alpha(intensity, app.state.alerts_fill)
        };
        for (pts, extent) in &projected {
            // The 5% watch/advisory wash is nearly invisible on a
            // county-sized cell at regional zoom, while earcutting hundreds
            // of those cells per frame is what made the zoomed-out map lag.
            // Below zoom 7.5 draw their outlines only; warnings keep their
            // stronger wash down to 2.5 px.
            let draw_fill = fill > 0.0
                && if watch {
                    view.zoom >= 7.5 && *extent >= 6.0
                } else {
                    *extent >= 2.5
                };
            if draw_fill {
                // Earcut, not `convex_polygon`: zone/watch polygons are
                // concave (a union of counties is a notched block), and a
                // convex mesh of a concave ring renders as a starburst of
                // triangles from its first vertex — the gray/white fans.
                if let Some(mesh) =
                    triangulate(std::slice::from_ref(pts), color.gamma_multiply(fill))
                {
                    painter.add(mesh);
                }
            }
            draw_alert_outline(painter, pts, color, glow, intensity);
        }

        // Name the warning on the map only while the pointer is on it (the
        // map directly, or its row in the alerts browser): the label answers
        // "which polygon is this?". A clicked alert keeps its afterglow
        // without leaving a name floating over the map once the pointer has
        // moved on.
        if hovered_list || stack_pos.is_some() {
            if let Some((lat, lon)) = w.centroid() {
                let (vx, vy) = view.lonlat_to_view_px(lon, lat);
                let at = egui::pos2(origin.x + vx as f32, origin.y + vy as f32);
                draw_tag_label(
                    painter,
                    at,
                    egui::Align2::CENTER_CENTER,
                    &w.event,
                    egui::FontId::proportional(13.0),
                    color,
                );
            }
        }
    }

    if animating {
        // Keep the pulse (and the focus flash decay) moving.
        painter.ctx().request_repaint();
    }
}

/// One alert outline with the hover glow, shared by warnings and watches.
fn draw_alert_outline(
    painter: &egui::Painter,
    pts: &[egui::Pos2],
    color: egui::Color32,
    glow: f32,
    intensity: f32,
) {
    if pts.len() < 3 {
        return;
    }
    // Soft outer glow: two widening, fading strokes behind the edge.
    if glow > 0.0 {
        for (width, alpha) in [(6.0, 0.30), (11.0, 0.15)] {
            stroke_closed_polyline(
                painter,
                pts,
                egui::Stroke::new(width, color.gamma_multiply(alpha * intensity)),
            );
        }
    }
    stroke_closed_polyline(
        painter,
        pts,
        egui::Stroke::new(2.0 + 1.5 * intensity, color),
    );
}

/// Recompute storm tracks when the frame pair or tilt changes. Cheap enough
/// to redo per frame change (~30k gate projections), but cached anyway.
fn update_tracks(app: &mut StormApp) {
    let Some(site) = radar_core::sites::site(&app.state.site_id) else {
        app.tracks_cache = None;
        return;
    };
    let ph = app.state.playhead;
    if ph == 0 || app.state.ring.len() < 2 {
        app.tracks_cache = None;
        return;
    }
    let prev = &app.state.ring[ph - 1];
    let cur = &app.state.ring[ph];
    let tilt = app.state.tilt_deg;
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    prev.volume_start.timestamp_millis().hash(&mut h);
    cur.volume_start.timestamp_millis().hash(&mut h);
    tilt.to_bits().hash(&mut h);
    let sig = h.finish();
    if app.tracks_cache.as_ref().map_or(true, |(s, _)| *s != sig) {
        let tracks = radar_render::compute_tracks(
            &prev.volume,
            &cur.volume,
            tilt,
            site.latitude,
            site.longitude,
        );
        // Blend with the previous set (matched by proximity) so velocities
        // — and the marker ETAs built on them — settle instead of jumping
        // with every scan's sampling noise.
        let tracks = smooth_tracks(&app.prev_tracks, tracks);
        app.prev_tracks = tracks.clone();
        app.tracks_cache = Some((sig, tracks));
    }
}

/// Match radius (km) for blending a fresh track with its previous self.
const SMOOTH_MATCH_KM: f64 = 25.0;

/// Blend fresh cell velocities 50/50 with the previous set's (nearest match
/// within [`SMOOTH_MATCH_KM`], one-to-one). Frame-to-frame blob centroids
/// jitter with sampling noise; the blend is what makes ETAs converge instead
/// of swinging scan to scan.
fn smooth_tracks(
    prev: &[radar_render::StormTrack],
    fresh: Vec<radar_render::StormTrack>,
) -> Vec<radar_render::StormTrack> {
    let mut used = vec![false; prev.len()];
    fresh
        .into_iter()
        .map(|mut t| {
            let mut best: Option<(usize, f64)> = None;
            for (i, p) in prev.iter().enumerate() {
                if used[i] {
                    continue;
                }
                let d = radar_render::surface_distance_m(t.lon, t.lat, p.lon, p.lat) / 1000.0;
                if d <= SMOOTH_MATCH_KM && best.map_or(true, |(_, bd)| d < bd) {
                    best = Some((i, d));
                }
            }
            if let Some((i, _)) = best {
                used[i] = true;
                let p = &prev[i];
                t.vel_e = 0.5 * t.vel_e + 0.5 * p.vel_e;
                t.vel_n = 0.5 * t.vel_n + 0.5 * p.vel_n;
                t.speed_kmh = (t.vel_e.hypot(t.vel_n) * 60.0).round();
                t.bearing_deg = t.vel_e.atan2(t.vel_n).to_degrees().rem_euclid(360.0);
            }
            t
        })
        .collect()
}

/// Recompute every marker's arrival estimate from the current (smoothed)
/// tracks: earliest incoming cell wins. Aligned with `state.markers`.
fn update_marker_etas(app: &mut StormApp) {
    // Clone out of the cache: the borrow can't live across the assignment.
    let tracks: Vec<radar_render::StormTrack> = app
        .tracks_cache
        .as_ref()
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    app.marker_etas = app
        .state
        .markers
        .iter()
        .map(|m| {
            let mut best: Option<(f64, &radar_render::StormTrack)> = None;
            for t in &tracks {
                if let Some(e) = radar_render::eta_to_point(t, m.lon, m.lat) {
                    if best.map_or(true, |(bm, _)| e.minutes < bm) {
                        best = Some((e.minutes, t));
                    }
                }
            }
            best.map(|(minutes, t)| crate::app::MarkerEta {
                minutes,
                speed_mph: t.speed_kmh * 0.621371,
                compass: compass16(t.bearing_deg),
            })
        })
        .collect();
}

/// 16-wind compass point for a heading in degrees.
pub(super) fn compass16(deg: f64) -> &'static str {
    const PTS: [&str; 16] = [
        "N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW",
        "NW", "NNW",
    ];
    PTS[((deg.rem_euclid(360.0) / 22.5).round() as usize) % 16]
}

/// ETA countdown text (`14 min`, `2h 05m`).
pub(super) fn fmt_eta(minutes: f64) -> String {
    let total = minutes.round().max(0.0) as i64;
    if total < 90 {
        format!("{total} min")
    } else {
        let h = total / 60;
        let m = total % 60;
        format!("{h}h {m:02}m")
    }
}

/// Recompute rotation and hail caches only when the volume/ring changes.
fn update_severe_layers(app: &mut StormApp) {
    let Some(site) = radar_core::sites::site(&app.state.site_id) else {
        return;
    };
    let Some(volume) = app
        .state
        .current()
        .map(|f| std::sync::Arc::clone(&f.volume))
    else {
        return;
    };
    let key = volume.meta.volume_start.timestamp_millis() as u64;
    if app.rotation_cache.as_ref().map(|(k, _)| *k) != Some(key) {
        let sigs = radar_core::severe::rotation_signatures(&volume, site.latitude, site.longitude);
        app.rotation_cache = Some((key, sigs));
    }
    if app.state.show_hail_cores {
        let mut hkey = key;
        for f in &app.state.ring {
            hkey = hkey
                .wrapping_mul(1_000_003)
                .wrapping_add(f.volume.meta.volume_start.timestamp_millis() as u64);
        }
        if app.hail_cache.as_ref().map(|(k, _)| *k) != Some(hkey) {
            let vols: Vec<&radar_core::Volume> =
                app.state.ring.iter().map(|f| f.volume.as_ref()).collect();
            let cores = radar_core::severe::hail_swath(&vols, site.latitude, site.longitude);
            app.hail_cache = Some((hkey, cores));
        }
    } else {
        app.hail_cache = None;
    }
}

fn draw_rotation_signatures(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
) {
    let Some((_, sigs)) = &app.rotation_cache else {
        return;
    };
    let (w, h) = (view.width() as f64, view.height() as f64);
    for sig in sigs {
        let (x, y) = view.lonlat_to_view_px(sig.lon, sig.lat);
        if x < -30.0 || y < -30.0 || x > w + 30.0 || y > h + 30.0 {
            continue;
        }
        let pos = egui::pos2(origin.x + x as f32, origin.y + y as f32);
        let color = if sig.tvs {
            egui::Color32::from_rgb(255, 55, 55)
        } else {
            egui::Color32::from_rgb(255, 155, 40)
        };
        painter.circle_stroke(pos, 8.0, egui::Stroke::new(2.0, color));
        painter.circle_filled(pos, 2.5, color);
        let label = format!(
            "{} {:.0} m/s",
            if sig.tvs { "TVS?" } else { "MESO" },
            sig.delta_v_ms
        );
        draw_tag_label(
            painter,
            egui::pos2(pos.x + 10.0, pos.y - 6.0),
            egui::Align2::LEFT_BOTTOM,
            &label,
            egui::FontId::proportional(11.0),
            color,
        );
    }
}

fn draw_hail_cores(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &StormApp) {
    let Some((_, cores)) = &app.hail_cache else {
        return;
    };
    let (w, h) = (view.width() as f64, view.height() as f64);
    let mut prev: Option<(egui::Pos2, &radar_core::severe::HailCore)> = None;
    for core in cores {
        let (x, y) = view.lonlat_to_view_px(core.lon, core.lat);
        if x < -30.0 || y < -30.0 || x > w + 30.0 || y > h + 30.0 {
            continue;
        }
        let pos = egui::pos2(origin.x + x as f32, origin.y + y as f32);
        if let Some((p, old)) = prev {
            let gap_min = (core.time - old.time).num_minutes().abs();
            let dist_m = radar_render::surface_distance_m(old.lon, old.lat, core.lon, core.lat);
            if gap_min <= 20 && dist_m <= 25_000.0 {
                painter.line_segment(
                    [p, pos],
                    egui::Stroke::new(
                        1.5,
                        egui::Color32::from_rgb(255, 120, 40).gamma_multiply(0.45),
                    ),
                );
            }
        }
        let color = if core.mehs_in >= 1.5 {
            egui::Color32::from_rgb(255, 60, 30)
        } else {
            egui::Color32::from_rgb(255, 185, 40)
        };
        painter.circle_filled(pos, 3.5, color);
        if core.mehs_in >= 1.5 {
            draw_tag_label(
                painter,
                egui::pos2(pos.x + 6.0, pos.y + 5.0),
                egui::Align2::LEFT_TOP,
                &format!("{:.1} in", core.mehs_in),
                egui::FontId::proportional(10.0),
                color,
            );
        }
        prev = Some((pos, core));
    }
}

/// Draw storm-motion arrows from each cell centroid plus a dashed 30-minute
/// nowcast line and an mph speed label.
fn draw_tracks(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &StormApp) {
    const NOWCAST_MIN: f64 = 30.0;
    let Some((_, tracks)) = &app.tracks_cache else {
        return;
    };
    if tracks.is_empty() {
        return;
    }
    let (w, h) = (view.width() as f64, view.height() as f64);
    let white = egui::Color32::from_white_alpha(235);
    let dim = egui::Color32::from_white_alpha(130);

    for t in tracks {
        let (vx, vy) = view.lonlat_to_view_px(t.lon, t.lat);
        if vx < -40.0 || vy < -40.0 || vx > w + 40.0 || vy > h + 40.0 {
            continue;
        }
        let pos = egui::pos2(origin.x + vx as f32, origin.y + vy as f32);

        // Motion direction in screen px (y grows south): east -> +x, north -> -y.
        let (de, dn) = (t.vel_e, t.vel_n);
        let mag = de.hypot(dn);
        if mag < 1e-9 {
            continue;
        }
        let ux = de / mag;
        let uy = -dn / mag;

        // Solid arrow, fixed 30 px length (direction over speed; speed is in
        // the label).
        let tip = egui::pos2(pos.x + (ux * 30.0) as f32, pos.y + (uy * 30.0) as f32);
        painter.line_segment([pos, tip], egui::Stroke::new(2.0, white));
        // Arrowhead.
        let (cs, sn) = (25.0f64.to_radians().cos(), 25.0f64.to_radians().sin());
        for sign in [-1.0, 1.0] {
            let hx = ux * cs - uy * sn * sign;
            let hy = ux * sn * sign + uy * cs;
            let barb = egui::pos2(tip.x - (hx * 9.0) as f32, tip.y - (hy * 9.0) as f32);
            painter.line_segment([tip, barb], egui::Stroke::new(2.0, white));
        }

        // Dashed 30-minute nowcast to where the cell is headed.
        let (flat, flon) = radar_render::extrapolate(t, NOWCAST_MIN);
        let (fvx, fvy) = view.lonlat_to_view_px(flon, flat);
        let fut = egui::pos2(origin.x + fvx as f32, origin.y + fvy as f32);
        if pos.distance(fut) > 120.0 {
            log::debug!(
                "LONG track {:.0}px at {:.2},{:.2} speed={:.0}",
                pos.distance(fut),
                t.lat,
                t.lon,
                t.speed_kmh
            );
        }
        draw_dashed(painter, pos, fut, dim, 7.0, 5.0);
        painter.circle_stroke(fut, 3.5, egui::Stroke::new(1.5, dim));

        // Centroid dot + speed/trend label (mph — US convention).
        painter.circle_filled(pos, 3.0, white);
        let mph = (t.speed_kmh * 0.621371).round() as i64;
        let trend = t.trend_label();
        let area_delta = t.delta_cells() * 16;
        let text = format!("{mph} mph · {trend} · {area_delta:+} km²");
        let trend_color = if t.delta_dbz() >= 4.0 {
            egui::Color32::from_rgb(120, 255, 160)
        } else if t.delta_dbz() <= -4.0 {
            egui::Color32::from_rgb(255, 150, 120)
        } else {
            egui::Color32::from_white_alpha(190)
        };
        let at = egui::pos2(pos.x + 6.0, pos.y + 6.0);
        let font = egui::FontId::proportional(11.0);
        painter.text(
            at + egui::vec2(1.0, 1.0),
            egui::Align2::LEFT_TOP,
            &text,
            font.clone(),
            egui::Color32::BLACK.gamma_multiply(0.85),
        );
        painter.text(at, egui::Align2::LEFT_TOP, &text, font, trend_color);
    }
}

/// Dashed line helper (egui has no built-in dash stroke).
fn draw_dashed(
    painter: &egui::Painter,
    a: egui::Pos2,
    b: egui::Pos2,
    color: egui::Color32,
    dash: f32,
    gap: f32,
) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    let period = dash + gap;
    let mut d = 0.0;
    while d < len {
        let e = (d + dash).min(len);
        painter.line_segment(
            [
                egui::pos2(a.x + ux * d, a.y + uy * d),
                egui::pos2(a.x + ux * e, a.y + uy * e),
            ],
            egui::Stroke::new(1.6, color),
        );
        d += period;
    }
}

/// Draw the resume strip when one is due, returning the vertical space it
/// consumed (0 when there is nothing to show). Also enforces the timeout so
/// a lost [`crate::app::DataMsg::LiveCatchupDone`] cannot leave the strip up forever.
fn resume_catchup_strip_height(
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: egui::Rect,
    app: &mut StormApp,
) -> f32 {
    let Some(catchup) = app.state.resume_catchup else {
        return 0.0;
    };
    if catchup.since.elapsed() > std::time::Duration::from_secs(75) {
        app.state.end_resume_catchup();
        return 0.0;
    }
    draw_resume_catchup_strip(ui, painter, rect, app)
}

/// Fullscreen variant: the badge rail is hidden there, but a long-resume
/// catch-up still needs to say why the frame is stale. The strip is pinned
/// below the status-bar inset so it stays tappable-free but readable.
pub(super) fn draw_resume_catchup_in_fullscreen(
    ui: &egui::Ui,
    full: egui::Rect,
    app: &mut StormApp,
) {
    let safe_top = ui.ctx().input(|i| i.safe_area_insets().0.top);
    let strip_rect =
        egui::Rect::from_min_max(egui::pos2(full.min.x, full.min.y + safe_top), full.max);
    let painter = ui.painter_at(full);
    let _ = resume_catchup_strip_height(ui, &painter, strip_rect, app);
}

/// Full-width strip announcing the post-background catch-up download.
///
/// It is shown only while [`crate::state::AppState::resume_catchup`] is set — i.e. after a
/// long Android background spell — and never for downloads started while the
/// app is in use. It sits in the same top strip as the mode/age pills, so it
/// announces the download without covering the middle of the radar; the
/// badges move down by its height while it is up.
fn draw_resume_catchup_strip(
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: egui::Rect,
    app: &StormApp,
) -> f32 {
    let scale = app.sidebar_scale.clamp(0.5, 1.2);
    let now = ui.ctx().input(|i| i.time) as f32;
    // A slow pulse on the border (the arc spins faster) reads as "working"
    // without looking like an alarm.
    let pulse = 0.6 + 0.4 * (now * 3.0).sin();
    let amber = egui::Color32::from_rgb(255, 205, 96);
    let h = 44.0 * scale;
    let bg = egui::Rect::from_min_size(
        egui::pos2(rect.min.x + 4.0, rect.min.y + 8.0),
        egui::vec2((rect.width() - 8.0).max(1.0), h),
    );
    painter.rect_filled(bg, 9.0, egui::Color32::from_black_alpha(240));
    painter.rect_stroke(
        bg,
        9.0,
        egui::Stroke::new(1.8, amber.gamma_multiply(0.5 + 0.5 * pulse)),
        egui::StrokeKind::Outside,
    );

    // Spinner: a rotating 280-degree arc in the strip's accent colour.
    let center = egui::pos2(bg.min.x + 26.0 * scale, bg.center().y);
    let radius = 9.5 * scale;
    let start = now * 5.0;
    let steps = 22;
    let arc: Vec<egui::Pos2> = (0..=steps)
        .map(|i| {
            let a = start + i as f32 / steps as f32 * std::f32::consts::TAU * 0.78;
            egui::pos2(center.x + radius * a.cos(), center.y + radius * a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(
        arc,
        egui::Stroke::new(2.6 * scale, amber),
    ));

    // Shrink to fit narrow phones instead of running under the border, so
    // the strip stays fully legible on the Pixel 9A.
    let max_w = (bg.width() - 64.0 * scale).max(80.0);
    let mut font_px = 16.5 * scale;
    let galley = loop {
        let galley = painter.layout_no_wrap(
            "Downloading the latest radar frame…".to_owned(),
            egui::FontId::proportional(font_px),
            egui::Color32::WHITE,
        );
        if galley.size().x <= max_w || font_px <= 11.0 * scale {
            break galley;
        }
        font_px -= 0.5 * scale;
    };
    painter.galley(
        egui::pos2(
            center.x + radius + 14.0 * scale,
            bg.center().y - galley.size().y / 2.0,
        ),
        galley,
        egui::Color32::WHITE,
    );

    // Keep the arc spinning and the timeout below ticking.
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(50));
    h + 6.0
}

/// Top-center badges: the scan-mode badge (precip vs clear-air, with VCP)
/// plus the exact age of the newest radar data. Clear-air returns are
/// legitimately thin and speckled — the mode badge answers "why does the
/// radar look like dots?" at a glance; the age badge answers "how stale is
/// this?", turning amber then red as the data ages past its scan cadence.
/// Top-center badge row: scan mode (precip vs clear-air, with VCP), the age
/// of the newest scan, and the alerts count.
///
/// The alerts badge is the entry point to the alerts browser. When the
/// selected station has a watch or warning in force nearby, the badge
/// flashes in that alert's family color (dimmed for watches), so an issued
/// watch/warning is visible without opening anything.
pub(super) fn draw_top_badges(
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: egui::Rect,
    app: &mut StormApp,
) {
    use radar_core::vcp::ScanMode;
    // The age readout ticks every second, so keep a 1 Hz repaint coming even
    // when the loop is paused and nothing else animates.
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_secs(1));

    // Long Android resume: a full-width strip across the badge row announces
    // the catch-up download. Only resumes set it, so live polling and archive
    // loads started in-app never paint anything.
    let banner_h = resume_catchup_strip_height(ui, painter, rect, app);

    let mut badges: Vec<TopBadge> = Vec::new();
    if app.state.current().is_some() {
        let mode = app.state.scan_mode();
        let vcp = app.state.current().and_then(|f| f.volume.meta.vcp);
        let mode_text = match vcp {
            Some(v) => format!("{} · VCP {v}", mode.label()),
            None => mode.label().to_string(),
        };
        let mode_color = match mode {
            ScanMode::Precip => egui::Color32::from_rgb(125, 255, 176), // green
            ScanMode::ClearAir => egui::Color32::from_rgb(255, 209, 102), // amber
            ScanMode::Unknown => egui::Color32::from_white_alpha(190),
        };
        badges.push(TopBadge {
            text: mode_text,
            color: mode_color,
            kind: BadgeKind::Mode,
            pulse: false,
        });

        if let Some(lat) = app.state.latency() {
            let secs = lat.num_seconds().max(0);
            let age_color = match age_band(mode, secs) {
                AgeBand::Fresh => egui::Color32::from_white_alpha(220),
                AgeBand::Warn => egui::Color32::from_rgb(255, 209, 102), // amber
                AgeBand::Old => egui::Color32::from_rgb(255, 96, 96),    // red
            };
            badges.push(TopBadge {
                text: format!("{} old", fmt_data_age(secs)),
                color: age_color,
                kind: BadgeKind::Age,
                pulse: false,
            });
        }
    }

    // Alerts: the count is nationwide (nothing hidden); the flash is for
    // watches/warnings near the *selected station*.
    let alert_count = if app.state.all_alerts.is_empty() {
        app.state.alerts.len()
    } else {
        app.state.all_alerts.len()
    };
    // Copy out what the badge needs (event name + color): the app is mutated
    // further down for the pill's click handling.
    //
    // Two sources of "worth flashing": the fast lane (the API says the alert
    // applies to the station — this is the only way a zone-based alert, which
    // has no polygon and therefore no centroid, can flash) and the wider
    // sweep filtered by proximity. Most severe across both wins.
    let significant: Option<(String, egui::Color32)> = {
        let fast_best = app
            .state
            .alerts_fast
            .iter()
            .filter_map(|w| super::alerts::significant_priority(w).map(|p| (p, w)))
            .max_by_key(|(p, _)| *p);
        let slow_best = radar_core::sites::site(&app.state.site_id)
            .and_then(|s| {
                super::alerts::significant_near(
                    &app.state.alerts,
                    s.latitude,
                    s.longitude,
                    crate::state::STATION_ALERT_RADIUS_KM,
                )
            })
            .and_then(|w| super::alerts::significant_priority(w).map(|p| (p, w)));
        [fast_best, slow_best]
            .into_iter()
            .flatten()
            .max_by_key(|(p, _)| *p)
            .map(|(_, w)| (w.event.clone(), super::alerts::pulse_color(w)))
    };
    let alerts_color = significant
        .as_ref()
        .map_or(egui::Color32::from_white_alpha(220), |(_, c)| *c);
    badges.push(TopBadge {
        text: format!("⚠ {alert_count} alerts"),
        color: alerts_color,
        kind: BadgeKind::Alerts,
        pulse: significant.is_some(),
    });

    // Forecast for the selected station (or a picked point).
    badges.push(TopBadge {
        text: "📈 Forecast".to_string(),
        color: egui::Color32::from_white_alpha(220),
        kind: BadgeKind::Forecast,
        pulse: false,
    });

    // FutureCast toggles the model layer; once active this same pill says
    // "Live Radar" and returns to the newest observed scan. There is no
    // separate LIVE pill.
    badges.push(TopBadge {
        text: if app.state.show_futurecast {
            "● Live Radar".to_string()
        } else {
            "⏩ FutureCast".to_string()
        },
        color: if app.state.show_futurecast {
            egui::Color32::from_rgb(120, 230, 140)
        } else {
            egui::Color32::from_white_alpha(220)
        },
        kind: BadgeKind::Futurecast,
        pulse: false,
    });

    // Flash phase for pulsing badges (also drives the repaint below).
    let now = ui.ctx().input(|i| i.time);
    let flash = (0.55 + 0.45 * (now * 4.0).sin()) as f32;
    if badges.iter().any(|b| b.pulse) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(120));
    }

    // Forecast and FutureCast are the two primary actions: bigger text and
    // padding, and on Android they get their own row under the status pills.
    // Every pill follows the same UI scale as the rest of the chrome.
    let badge_scale = app.sidebar_scale.max(crate::state::UI_SCALE_MIN);
    let is_action = |kind: BadgeKind| matches!(kind, BadgeKind::Forecast | BadgeKind::Futurecast);
    let font_for = |kind: BadgeKind| {
        if cfg!(target_os = "android") {
            egui::FontId::proportional(if is_action(kind) { 15.0 } else { 11.0 } * badge_scale)
        } else {
            egui::FontId::proportional(15.0 * badge_scale)
        }
    };
    let pad_for = |kind: BadgeKind| {
        if cfg!(target_os = "android") && is_action(kind) {
            egui::vec2(30.0, 16.0) * badge_scale
        } else {
            egui::vec2(24.0, 12.0) * badge_scale
        }
    };
    let galleys: Vec<_> = badges
        .iter()
        .map(|b| {
            ui.ctx()
                .fonts_mut(|f| f.layout_no_wrap(b.text.clone(), font_for(b.kind), b.color))
        })
        .collect();
    let gap = 8.0 * badge_scale;
    let top = rect.min.y + 8.0 * badge_scale + banner_h;
    // Lay the pills out into rows that fit, then centre each row. Force the
    // Forecast pill to start a fresh row on Android so Forecast and
    // FutureCast always share one row.
    let avail = (rect.width() - 8.0 * badge_scale).max(1.0);
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut row: Vec<usize> = Vec::new();
    let mut row_w = 0.0;
    for (i, g) in galleys.iter().enumerate() {
        let badge = &badges[i];
        let pad = pad_for(badge.kind);
        if cfg!(target_os = "android") && badge.kind == BadgeKind::Forecast && !row.is_empty() {
            rows.push(std::mem::take(&mut row));
            row_w = 0.0;
        }
        let w = g.size().x + pad.x;
        let extra = if row.is_empty() { w } else { w + gap };
        if !row.is_empty() && row_w + extra > avail {
            rows.push(std::mem::take(&mut row));
            row_w = 0.0;
        }
        row_w += if row.is_empty() { w } else { w + gap };
        row.push(i);
    }
    if !row.is_empty() {
        rows.push(row);
    }

    let mut y = top;
    let mut rects: Vec<(BadgeKind, egui::Rect)> = Vec::new();
    for row in &rows {
        let row_h = row
            .iter()
            .map(|&i| galleys[i].size().y + pad_for(badges[i].kind).y)
            .fold(0.0_f32, f32::max);
        let base_total: f32 = row
            .iter()
            .map(|&i| galleys[i].size().x + pad_for(badges[i].kind).x)
            .sum::<f32>()
            + gap * row.len().saturating_sub(1) as f32;
        // On the phone the chips used to sit in a centred block, leaving a
        // wide strip of empty map at the right edge. Stretch the chips of
        // multi-chip rows to fill the map width (text stays centred in its
        // pill); a lone LIVE / GO LIVE pill stays centred.
        let stretch = cfg!(target_os = "android") && row.len() > 1;
        let share = if stretch {
            ((avail - base_total).max(0.0)) / row.len() as f32
        } else {
            0.0
        };
        let total = base_total + share * row.len() as f32;
        let mut x = if stretch {
            rect.min.x + 4.0 * badge_scale
        } else {
            (rect.center().x - total / 2.0).max(rect.min.x + 4.0 * badge_scale)
        };
        for &i in row {
            let badge = &badges[i];
            let galley = &galleys[i];
            let size = galley.size();
            let pad = pad_for(badge.kind);
            let w = size.x + pad.x + share;
            let bg = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, size.y + pad.y));
            let hovered = app.top_badge_hovered == Some(badge.kind);
            painter.rect_filled(bg, 7.0 * badge_scale, egui::Color32::from_black_alpha(230));
            if badge.pulse {
                // Flash: a glow ring whose width and opacity follow the phase.
                painter.rect_stroke(
                    bg.expand((1.0 + 2.0 * flash) * badge_scale),
                    9.0 * badge_scale,
                    egui::Stroke::new(
                        2.0 * badge_scale,
                        badge.color.gamma_multiply(0.35 + 0.5 * flash),
                    ),
                    egui::StrokeKind::Outside,
                );
            }
            if !hovered {
                painter.rect_stroke(
                    bg,
                    7.0 * badge_scale,
                    egui::Stroke::new(
                        if badge.pulse { 1.8 } else { 1.0 } * badge_scale,
                        badge.color.gamma_multiply(0.5),
                    ),
                    egui::StrokeKind::Outside,
                );
            }
            let text_x = if stretch {
                bg.center().x - size.x / 2.0
            } else {
                bg.min.x + pad.x / 2.0
            };
            painter.galley(
                egui::pos2(text_x, y + pad.y / 2.0),
                (*galley).clone(),
                badge.color,
            );
            rects.push((badge.kind, bg));
            x += w + gap;
        }
        y += row_h + 6.0 * badge_scale;
    }

    // Interactive pills: alerts opens the browser, forecast opens the window.
    let mut hovered_kind = None;
    for (kind, bg) in rects {
        if !matches!(
            kind,
            BadgeKind::Alerts | BadgeKind::Forecast | BadgeKind::Futurecast
        ) {
            continue;
        }
        let resp = ui.interact(
            bg,
            egui::Id::new(("stormscope.topbadge", badge_id(kind))),
            egui::Sense::click(),
        );
        if resp.hovered() {
            hovered_kind = Some(kind);
        }
        let hover_text = match kind {
            BadgeKind::Alerts => match &significant {
                Some((event, _)) => format!(
                    "{event} in force near {} — click for the alerts browser",
                    app.state.site_id
                ),
                None => format!("{alert_count} active alerts — click to browse"),
            },
            BadgeKind::Forecast => {
                "NWS forecast for the selected station — click to open".to_string()
            }
            BadgeKind::Futurecast => {
                if app.state.show_futurecast {
                    "FutureCast is showing — click to return to the newest live radar scan"
                        .to_string()
                } else if app.state.futurecast_extended {
                    "Show the 48-hour HRRR simulated-reflectivity run — a model forecast, not live radar".to_string()
                } else {
                    "Show the 18-hour HRRR simulated-reflectivity run — a model forecast, not live radar".to_string()
                }
            }
            _ => String::new(),
        };
        if resp.on_hover_text(hover_text).clicked() {
            match kind {
                BadgeKind::Alerts => app.state.alerts_popup_open = true,
                BadgeKind::Forecast => {
                    app.state.forecast_open = true;
                    // Fetch now if what is loaded is not what the window will
                    // show (station follow, or a stale point).
                    super::forecast::request_forecast_if_stale(app);
                }
                BadgeKind::Futurecast => {
                    let show = !app.state.show_futurecast;
                    app.set_futurecast(show);
                    if show {
                        app.state.loop_state = crate::state::LoopState::Paused;
                        app.state.futurecast_playing = true;
                        app.state.futurecast_last_step = ui.input(|i| i.time);
                        app.state.futurecast_requested_at = None;
                    } else {
                        app.state.futurecast_playing = false;
                        if app.state.mode != crate::state::Mode::Live
                            || app.state.playhead + 1 < app.state.ring.len().max(1)
                        {
                            app.snap_to_live();
                        }
                    }
                }
                _ => {}
            }
        }
    }
    app.top_badge_hovered = hovered_kind;
}

fn badge_id(kind: BadgeKind) -> &'static str {
    match kind {
        BadgeKind::Mode => "mode",
        BadgeKind::Age => "age",
        BadgeKind::Alerts => "alerts",
        BadgeKind::Forecast => "forecast",
        BadgeKind::Futurecast => "futurecast",
    }
}

/// One pill in the top-center badge row.
struct TopBadge {
    text: String,
    color: egui::Color32,
    kind: BadgeKind,
    /// Flash this pill (a watch/warning is in force near the station).
    pulse: bool,
}

/// Freshness of the newest radar frame against its scan cadence: fresh under
/// 1.5× cadence, warning under 2.5×, old beyond. Cadences match the
/// `scan_mode` medians (precip ~5 min, clear-air ~10 min).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgeBand {
    Fresh,
    Warn,
    Old,
}

fn age_band(mode: radar_core::vcp::ScanMode, age_secs: i64) -> AgeBand {
    let cadence = match mode {
        radar_core::vcp::ScanMode::Precip => 5 * 60,
        radar_core::vcp::ScanMode::ClearAir => 10 * 60,
        radar_core::vcp::ScanMode::Unknown => 8 * 60,
    };
    if age_secs < cadence * 3 / 2 {
        AgeBand::Fresh
    } else if age_secs < cadence * 5 / 2 {
        AgeBand::Warn
    } else {
        AgeBand::Old
    }
}

/// Exact data age with seconds precision (`4m 32s`, `1h 05m`, `45s`).
fn fmt_data_age(total_secs: i64) -> String {
    if total_secs < 60 {
        format!("{total_secs}s")
    } else if total_secs < 3600 {
        format!("{}m {:02}s", total_secs / 60, total_secs % 60)
    } else {
        format!("{}h {:02}m", total_secs / 3600, (total_secs % 3600) / 60)
    }
}

/// Notches (steps) of wheel input in `events`, consuming them and any
/// pointer-unit debris (`acc`, in points) as it goes.
///
/// Working from the raw events — not egui's `smooth_scroll_delta` — is what
/// makes one notch equal one step: egui spreads a notch across frames for
/// smooth scrolling, so any threshold on the smoothed value drops most
/// notches and the wheel feels like it needs several flicks per tick.
pub(super) fn consume_wheel_steps(events: &mut Vec<egui::Event>, acc: &mut f32) -> f32 {
    let mut steps = 0.0f32;
    events.retain(|e| {
        if let egui::Event::MouseWheel { unit, delta, .. } = e {
            match unit {
                egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => steps += delta.y,
                // Point-unit devices (touchpads) deliver fractions of a
                // notch; accumulate until they cover one (~50 points).
                egui::MouseWheelUnit::Point => *acc += delta.y,
            }
            false // consumed: nothing else (the map) should see the wheel
        } else {
            true
        }
    });
    let extra = (*acc / 50.0).trunc();
    *acc -= extra * 50.0;
    steps + extra
}

/// Tooltip for the warning polygons under the pointer, shown once the pointer
/// has rested on them for a second (a passing pointer should not pop text).
///
/// Contents are the brief form of the leading warning — event, issuer, expiry,
/// distance, affected area and the opening line of the NOAA text — plus, when
/// several warnings are stacked at that spot, the names of the ones behind it,
/// since those are exactly the ones a click can reach next.
fn warning_hover_tooltip(ui: &egui::Ui, response: &egui::Response, app: &StormApp) {
    let Some(id) = app.state.alerts_map_stack.first() else {
        return;
    };
    let dwell = ui.input(|i| i.time) - app.state.alerts_map_hover_at;
    if dwell < 1.0 {
        return;
    }
    let Some(w) = app.state.alerts.iter().find(|w| &w.id == id) else {
        return;
    };
    let behind: Vec<&str> = app
        .state
        .alerts_map_stack
        .iter()
        .skip(1)
        .filter_map(|id| {
            app.state
                .alerts
                .iter()
                .find(|w| &w.id == id)
                .map(|w| w.event.as_str())
        })
        .collect();
    let (site_lat, site_lon) = radar_core::sites::site(&app.state.site_id)
        .map(|s| (s.latitude, s.longitude))
        .unwrap_or((35.3331, -97.2778));
    egui::containers::Tooltip::for_widget(response)
        .at_pointer()
        .show(|ui| {
            // Tooltips live in their own layer, so they do not inherit the
            // per-panel scaling; give the text the same monitor-aware scale
            // as the sidebar and the windows.
            super::apply_text_scale(ui, app.sidebar_scale.max(0.5));
            super::alerts::brief_alert_ui(ui, w, site_lat, site_lon, &app.state.site_id);
            if !behind.is_empty() {
                ui.label(
                    egui::RichText::new(format!("stacked here as well: {}", behind.join(", ")))
                        .weak()
                        .small(),
                );
            }
            ui.label(
                egui::RichText::new(if behind.is_empty() {
                    "click for the full NOAA text"
                } else {
                    "click for the full NOAA text · click again for the next one"
                })
                .weak()
                .small(),
            );
        });
}

/// How close (viewport px) the pointer must be to an SPC outline for the
/// hover emphasis, the brief tooltip and the click target: all three share
/// one reach, so what lights up is what a click will open.
pub(super) const OUTLOOK_BORDER_PX: f64 = if cfg!(target_os = "android") {
    // A fingertip is much wider than a mouse pointer: 40 px (~18 dp on the
    // Pixel) makes the thin SPC outlines a realistic touch target without
    // swallowing half the map. Desktop keeps the precise 8 px reach.
    40.0
} else {
    8.0
};

/// Which displayed product's outline is under a click. In ALL mode every
/// loaded product is eligible; otherwise only the selected product.
/// Prefers the selected product, then the others in map draw order.
pub(super) fn outlook_hit<'a>(
    app: &'a StormApp,
    view: &MapView,
    lon: f64,
    lat: f64,
) -> Option<(
    &'a radar_core::outlooks::Outlook,
    &'a radar_core::outlooks::OutlookFeature,
)> {
    let day = app.state.outlook_day;
    let selected = app.state.outlook_type;
    let mut products: Vec<&radar_core::outlooks::Outlook> = if app.state.outlooks.is_empty() {
        app.state.outlook.iter().collect()
    } else {
        app.state.outlooks.iter().collect()
    };
    products.retain(|o| o.day == day && (app.state.outlook_all_types || o.ty == selected));
    // Selected product first; then the rest.
    products.sort_by_key(|o| o.ty != selected);
    for o in products {
        if let Some(f) = outlook_border_at(o, view, lon, lat, OUTLOOK_BORDER_PX) {
            return Some((o, f));
        }
    }
    None
}

/// WPC WSSI impact border under the pointer. Same 8 px reach and
/// most-severe-wins rule as the SPC outlines; returns `(layer, feature)` so
/// the tooltip and popup can resolve the exact WSSI area.
fn wpc_border_at(
    app: &StormApp,
    view: &MapView,
    lon: f64,
    lat: f64,
    tolerance_px: f64,
) -> Option<(usize, usize)> {
    let (px, py) = view.lonlat_to_view_px(lon, lat);
    let mut best: Option<(usize, usize, u8, f64)> = None;
    for (layer_index, layer) in app.state.wpc_layers.iter().enumerate() {
        for (feature_index, feature) in layer.features.iter().enumerate() {
            let mut nearest = f64::INFINITY;
            for polygon in &feature.polygons {
                for ring in polygon {
                    if ring.len() < 2 {
                        continue;
                    }
                    for i in 0..ring.len() {
                        let a = ring[i];
                        let b = ring[(i + 1) % ring.len()];
                        let (ax, ay) = view.lonlat_to_view_px(a.0, a.1);
                        let (bx, by) = view.lonlat_to_view_px(b.0, b.1);
                        nearest = nearest.min(point_segment_distance(px, py, ax, ay, bx, by));
                    }
                }
            }
            if nearest > tolerance_px {
                continue;
            }
            let better = match best {
                Some((_, _, rank, distance)) => {
                    (feature.impact.rank(), -nearest) > (rank, -distance)
                }
                None => true,
            };
            if better {
                best = Some((layer_index, feature_index, feature.impact.rank(), nearest));
            }
        }
    }
    best.map(|(layer, feature, _, _)| (layer, feature))
}

/// Which PWPF band or ice raster contains a lon/lat. Nested vector bands are
/// resolved by the smallest containing polygon, so the 2-4" area wins over the
/// 1-2" ring that surrounds it. The ice raster is sampled for alpha so a click
/// on its transparent background does not open a false detail card.
fn pwpf_at(app: &StormApp, lon: f64, lat: f64) -> Option<PwpfHit> {
    let layer = app.state.pwpf_layer.as_ref()?;
    match &layer.geometry {
        radar_core::pwpf::PwpfGeometry::Vector(features) => {
            let mut best: Option<(usize, f64)> = None;
            for (index, feature) in features.iter().enumerate() {
                for polygon in &feature.polygons {
                    let Some(outer) = polygon.first() else {
                        continue;
                    };
                    if outer.len() < 3 || !lonlat_in_ring(lon, lat, outer) {
                        continue;
                    }
                    if polygon[1..]
                        .iter()
                        .any(|hole| lonlat_in_ring(lon, lat, hole))
                    {
                        continue;
                    }
                    let area = lonlat_ring_area(outer).abs();
                    if best.is_none_or(|(_, best_area)| area < best_area) {
                        best = Some((index, area));
                    }
                }
            }
            best.map(|(index, _)| PwpfHit::Feature(index))
        }
        radar_core::pwpf::PwpfGeometry::Raster(raster) => {
            let [south, west, north, east] = raster.bounds;
            if lon < west
                || lon > east
                || lat < south
                || lat > north
                || (east - west).abs() < 1e-9
                || (north - south).abs() < 1e-9
            {
                return None;
            }
            if raster.width == 0 || raster.height == 0 {
                return Some(PwpfHit::Raster);
            }
            let u = ((lon - west) / (east - west)).clamp(0.0, 0.999_999);
            let v = ((north - lat) / (north - south)).clamp(0.0, 0.999_999);
            let x = (u * raster.width as f64) as usize;
            let y = (v * raster.height as f64) as usize;
            let alpha = raster
                .rgba
                .get((y * raster.width + x) * 4 + 3)
                .copied()
                .unwrap_or(255);
            (alpha >= 16).then_some(PwpfHit::Raster)
        }
    }
}

fn lonlat_in_ring(lon: f64, lat: f64, ring: &[(f64, f64)]) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = ring.len() - 1;
    for i in 0..ring.len() {
        let (xi, yi) = ring[i];
        let (xj, yj) = ring[j];
        if (yi > lat) != (yj > lat) && lon < (xj - xi) * (lat - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn lonlat_ring_area(ring: &[(f64, f64)]) -> f64 {
    let mut sum = 0.0;
    for i in 0..ring.len() {
        let (x1, y1) = ring[i];
        let (x2, y2) = ring[(i + 1) % ring.len()];
        sum += x1 * y2 - x2 * y1;
    }
    sum * 0.5
}

fn pwpf_feature_bounds(feature: &radar_core::pwpf::PwpfFeature) -> Option<(f64, f64, f64, f64)> {
    let mut bounds: Option<(f64, f64, f64, f64)> = None;
    for polygon in &feature.polygons {
        for ring in polygon {
            for &(lon, lat) in ring {
                bounds = Some(match bounds {
                    Some((west, south, east, north)) => {
                        (west.min(lon), south.min(lat), east.max(lon), north.max(lat))
                    }
                    None => (lon, lat, lon, lat),
                });
            }
        }
    }
    bounds
}

/// Is any part of this PWPF band within `radius_km` of the selected radar?
/// Used to keep the legend to bands that actually affect the station's area.
pub(super) fn pwpf_feature_near_site(
    feature: &radar_core::pwpf::PwpfFeature,
    site_lat: f64,
    site_lon: f64,
    radius_km: f64,
) -> bool {
    let km_per_deg_lat = 110.57;
    let km_per_deg_lon = 111.32 * site_lat.to_radians().cos().abs().max(0.15);
    for polygon in &feature.polygons {
        let Some(outer) = polygon.first() else {
            continue;
        };
        if lonlat_in_ring(site_lon, site_lat, outer) {
            return true;
        }
        for ring in polygon {
            for i in 0..ring.len() {
                let a = ring[i];
                let b = ring[(i + 1) % ring.len()];
                let ax = (a.0 - site_lon) * km_per_deg_lon;
                let ay = (a.1 - site_lat) * km_per_deg_lat;
                let bx = (b.0 - site_lon) * km_per_deg_lon;
                let by = (b.1 - site_lat) * km_per_deg_lat;
                if point_segment_distance(0.0, 0.0, ax, ay, bx, by) <= radius_km {
                    return true;
                }
            }
        }
    }
    false
}

/// Center the map on every polygon carrying this legend label. The same
/// amount band can be split into several geographic Placemarks, so the union
/// is what the legend row represents.
/// Center the map on one PWPF band. The legend row already represents the
/// nearby feature, so focus that feature instead of every same-label polygon
/// across the national product.
pub(super) fn focus_pwpf_feature(app: &mut StormApp, index: usize) {
    let Some(layer) = app.state.pwpf_layer.as_ref() else {
        return;
    };
    let radar_core::pwpf::PwpfGeometry::Vector(features) = &layer.geometry else {
        return;
    };
    let Some(feature) = features.get(index) else {
        return;
    };
    if let Some((west, south, east, north)) = pwpf_feature_bounds(feature) {
        fit_view_to_bounds(app, west, south, east, north);
    }
}

/// Center the map on the ice GroundOverlay.
pub(super) fn focus_pwpf_raster(app: &mut StormApp) {
    let Some(layer) = app.state.pwpf_layer.as_ref() else {
        return;
    };
    let radar_core::pwpf::PwpfGeometry::Raster(raster) = &layer.geometry else {
        return;
    };
    let [south, west, north, east] = raster.bounds;
    fit_view_to_bounds(app, west, south, east, north);
}

/// Fit a lon/lat box into the current map with a little breathing room.
fn fit_view_to_bounds(app: &mut StormApp, west: f64, south: f64, east: f64, north: f64) {
    let (x1, y1) = radar_render::lonlat_to_merc_px(west, north, 0.0);
    let (x2, y2) = radar_render::lonlat_to_merc_px(east, south, 0.0);
    let width = (x2 - x1).abs().max(1.0);
    let height = (y2 - y1).abs().max(1.0);
    let fit = ((app.state.view.width_px as f64 * 0.78 / width)
        .min(app.state.view.height_px as f64 * 0.78 / height))
    .log2();
    let (center_lon, center_lat) =
        radar_render::merc_px_to_lonlat((x1 + x2) * 0.5, (y1 + y2) * 0.5, 0.0);
    app.state.view.center_lon = center_lon.clamp(-180.0, 180.0);
    app.state.view.center_lat = center_lat.clamp(-85.0, 85.0);
    app.state.view.zoom = fit.clamp(MIN_ZOOM, MAX_ZOOM);
    app.radar_view_change_at = std::time::Instant::now();
}

/// Border of the SPC risk area under the pointer: a click within
/// `tolerance_px` of an outline opens that day's discussion. Risk areas nest,
/// so the most severe one within tolerance wins (ties go to the closer edge).
pub(super) fn outlook_border_at<'a>(
    o: &'a radar_core::outlooks::Outlook,
    view: &MapView,
    lon: f64,
    lat: f64,
    tolerance_px: f64,
) -> Option<&'a radar_core::outlooks::OutlookFeature> {
    let (px, py) = view.lonlat_to_view_px(lon, lat);
    let mut best: Option<(&radar_core::outlooks::OutlookFeature, f64)> = None;
    for f in &o.features {
        if !o.ty.is_probability() && f.risk_level().is_none() && f.dn != 2 {
            continue;
        }
        let mut nearest = f64::INFINITY;
        for poly in &f.polygons {
            for ring in poly {
                if ring.len() < 2 {
                    continue;
                }
                // Walk every edge including the closing one: the last vertex
                // to the first is a real edge of the outline and clicking it
                // must work like any other.
                for i in 0..ring.len() {
                    let a = ring[i];
                    let b = ring[(i + 1) % ring.len()];
                    let (ax, ay) = view.lonlat_to_view_px(a.0, a.1);
                    let (bx, by) = view.lonlat_to_view_px(b.0, b.1);
                    nearest = nearest.min(point_segment_distance(px, py, ax, ay, bx, by));
                }
            }
        }
        if nearest > tolerance_px {
            continue;
        }
        let level: u16 = if o.ty.is_probability() {
            f.dn
        } else {
            u16::from(f.risk_level().unwrap_or(0))
        };
        let better = match best {
            Some((bf, bd)) => {
                let best_level = if o.ty.is_probability() {
                    bf.dn
                } else {
                    u16::from(bf.risk_level().unwrap_or(0))
                };
                (level, -nearest) > (best_level, -bd)
            }
            None => true,
        };
        if better {
            best = Some((f, nearest));
        }
    }
    best.map(|(f, _)| f)
}

/// Raster timestamps inside the churn window: push `now`, drop what fell out,
/// and report how many are left — the count behind the churn warning.
fn prune_raster_times(
    times: &mut std::collections::VecDeque<std::time::Instant>,
    now: std::time::Instant,
    window: std::time::Duration,
) -> usize {
    times.push_back(now);
    while times
        .front()
        .is_some_and(|t| now.duration_since(*t) > window)
    {
        times.pop_front();
    }
    times.len()
}

/// Distance from a point to a line segment, in the same (pixel) units.
pub(super) fn point_segment_distance(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    if len2 <= f64::EPSILON {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
    (px - (ax + t * dx)).hypot(py - (ay + t * dy))
}

/// Alpha of a warning polygon's fill: the shipped wash (5% at rest, 22%
/// under the pointer) scaled by the user's fill setting, where 0% leaves the
/// outline alone on the map. The 3D pane's ground polygons share it, so a
/// warning washes out the same in both views.
pub(super) fn warning_fill_alpha(intensity: f32, user_fill: f32) -> f32 {
    // Polygons are filled at rest and clear to the outline while the pointer
    // is on them, so the radar underneath is readable exactly where the user
    // is inspecting it. `intensity` is hover/highlight (1 = fully clear).
    // The slider scales the resting fill (100 % = 95 %).
    0.95 * (1.0 - intensity.clamp(0.0, 1.0)) * user_fill.clamp(0.0, 1.0)
}

/// Watch boxes use the watch-fill slider's opacity (default 5%, i.e. 95%
/// transparent). The outline stays at full strength so the boundary is still
/// easy to follow over radar and satellite, and the pointer clears the wash
/// locally.
pub(super) fn watch_fill_alpha(intensity: f32, user_fill: f32) -> f32 {
    user_fill.clamp(0.0, 1.0) * (1.0 - intensity.clamp(0.0, 1.0))
}

/// How close (viewport px) the pointer must be to a warning polygon's outline
/// for the hover and the click to treat it as aimed at that polygon: the same
/// 8 px reach the SPC outlines use (`OUTLOOK_BORDER_PX`), so "what lights up is
/// what a click opens" holds for both. It is what keeps a warning drawn under
/// another one reachable where their borders cross.
pub(super) const WARNING_EDGE_PX: f64 = 8.0;
/// Same reach for WPC WSSI outlines, so hovering/clicking a winter impact
/// boundary feels like the SPC outlines next to it.
const WPC_EDGE_PX: f64 = 8.0;
/// Lift the Android dBZ crosshair above the finger so the touch target does
/// not hide the edge being inspected.
const DBZ_FINGER_OFFSET_PX: f32 = 72.0;

/// How close (px) two clicks must be to count as "the same spot" when walking
/// a stack of overlapping warnings.
const STACK_CLICK_PX: f32 = 6.0;

/// Which member of the warning stack under the pointer a click selects.
///
/// The first click at a spot takes the most clickable member (see
/// `warning_stack_at`); clicking the same spot again steps to the next one, so
/// every polygon in a stack can be opened even where they fully cover each
/// other. Clicking anywhere else starts over, and so does a stack that has
/// changed under the pointer — a new warning arriving must not reshuffle what
/// the next click opens.
fn cycle_pick(
    prev: Option<&(egui::Pos2, Vec<String>, usize)>,
    pos: egui::Pos2,
    ids: &[String],
) -> usize {
    if ids.is_empty() {
        return 0;
    }
    match prev {
        Some((at, prev_ids, idx)) if at.distance(pos) <= STACK_CLICK_PX && prev_ids == ids => {
            (idx + 1) % ids.len()
        }
        _ => 0,
    }
}

/// Tooltip for the WPC WSSI outline under the pointer, using the same
/// one-second dwell as the SPC and warning tooltips.
fn wpc_hover_tooltip(ui: &egui::Ui, response: &egui::Response, app: &StormApp) {
    if !app.state.show_wpc {
        return;
    }
    let Some((layer_index, feature_index)) = app.state.wpc_hover else {
        return;
    };
    if ui.input(|i| i.time) - app.state.wpc_hover_at < 1.0 {
        return;
    }
    let Some(layer) = app.state.wpc_layers.get(layer_index) else {
        return;
    };
    let Some(feature) = layer.features.get(feature_index) else {
        return;
    };
    let [red, green, blue] = feature.impact.color();
    let color = egui::Color32::from_rgb(red, green, blue);
    egui::containers::Tooltip::for_widget(response)
        .at_pointer()
        .show(|ui| {
            super::apply_text_scale(ui, app.sidebar_scale.max(0.5));
            ui.horizontal(|ui| {
                ui.colored_label(color, "●");
                ui.strong(format!(
                    "WSSI {} — {}",
                    layer.component.label(),
                    feature.impact.label()
                ));
            });
            ui.label(egui::RichText::new(feature.impact.description()).small());
            let mut meta = vec![layer.period.label().to_string()];
            if !layer.issue.is_empty() {
                meta.push(format!("issued {}", layer.issue));
            }
            if !layer.valid.is_empty() {
                meta.push(format!("valid {}", layer.valid));
            }
            ui.label(egui::RichText::new(meta.join(" · ")).weak().small());
            ui.label(
                egui::RichText::new("Click the outline for the full WPC impact details")
                    .weak()
                    .small(),
            );
        });
}

/// Tooltip for a WPC PWPF snow/ice band (or the ice raster) under the pointer,
/// using the same one-second dwell as the SPC and WSSI cards.
fn pwpf_hover_tooltip(ui: &egui::Ui, response: &egui::Response, app: &StormApp) {
    if !app.state.show_pwpf {
        return;
    }
    let Some(hit) = app.state.pwpf_hover else {
        return;
    };
    if ui.input(|i| i.time) - app.state.pwpf_hover_at < 1.0 {
        return;
    }
    let Some(layer) = app.state.pwpf_layer.as_ref() else {
        return;
    };
    let product = layer.product;
    let day = layer.day;
    let issue = layer.issue.clone();
    let valid = layer.valid.clone();
    let (color, title, explanation) = match (&layer.geometry, hit) {
        (radar_core::pwpf::PwpfGeometry::Vector(features), PwpfHit::Feature(index)) => {
            let Some(feature) = features.get(index) else {
                return;
            };
            let [red, green, blue] = feature.color;
            (
                egui::Color32::from_rgb(red, green, blue),
                format!("{} — {}", product.label(), feature.label),
                super::pwpf_band_explanation(product, &feature.label),
            )
        }
        (radar_core::pwpf::PwpfGeometry::Raster(_), PwpfHit::Raster) => (
            egui::Color32::from_rgb(0, 153, 255),
            product.label().to_string(),
            super::pwpf_band_explanation(product, ""),
        ),
        _ => return,
    };
    egui::containers::Tooltip::for_widget(response)
        .at_pointer()
        .show(|ui| {
            super::apply_text_scale(ui, app.sidebar_scale.max(0.5));
            ui.horizontal(|ui| {
                ui.colored_label(color, "●");
                ui.strong(title);
            });
            ui.label(egui::RichText::new(explanation).small());
            let mut meta = vec![day.label().to_string()];
            if !issue.is_empty() {
                meta.push(format!("issued {issue}"));
            }
            if !valid.is_empty() {
                meta.push(format!("valid {valid}"));
            }
            ui.label(egui::RichText::new(meta.join(" · ")).weak().small());
            ui.label(
                egui::RichText::new("Click for the full WPC explanation")
                    .weak()
                    .small(),
            );
        });
}

/// Tooltip for the SPC outline under the pointer: what that risk level means
/// in the NWS's wording, after the same one-second dwell the warnings use.
/// Fires only on the border (see the hover state), so it never covers the map
/// while the pointer is merely inside a risk area.
fn outlook_hover_tooltip(ui: &egui::Ui, response: &egui::Response, app: &StormApp) {
    let Some(dn) = app.state.outlook_hover else {
        return;
    };
    if ui.input(|i| i.time) - app.state.outlook_hover_at < 1.0 {
        return;
    }
    // Resolve the product the hover actually came from, not just the one
    // currently promoted into `state.outlook`.
    let ty = app.state.outlook_hover_ty;
    let candidates = if app.state.outlooks.is_empty() {
        app.state.outlook.iter().collect::<Vec<_>>()
    } else {
        app.state.outlooks.iter().collect::<Vec<_>>()
    };
    let Some(o) = candidates
        .iter()
        .find(|o| ty.is_none_or(|t| o.ty == t) && o.features.iter().any(|f| f.dn == dn))
    else {
        return;
    };
    let Some(f) = o.features.iter().find(|f| f.dn == dn) else {
        return;
    };
    let color = egui::Color32::from_rgb(f.stroke[0], f.stroke[1], f.stroke[2]);
    egui::containers::Tooltip::for_widget(response)
        .at_pointer()
        .show(|ui| {
            super::apply_text_scale(ui, app.sidebar_scale.max(0.5));
            let prob = o.ty.is_probability();
            ui.horizontal(|ui| {
                ui.colored_label(color, "●");
                // headline()/description() are categorical wording; a
                // probability feature's identity is SPC's LABEL2 ("2% Tornado
                // Risk") and its meaning is the 25-mile definition below.
                ui.strong(if prob {
                    if f.name.is_empty() {
                        f.probability_text()
                    } else {
                        f.name.clone()
                    }
                } else {
                    f.headline()
                });
            });
            if prob {
                let def = f
                    .label
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| (0.0..=1.0).contains(v))
                    .map(|v| {
                        format!(
                            "{:.0}% chance of {} within 25 miles of a point",
                            v * 100.0,
                            o.ty.noun()
                        )
                    });
                ui.label(egui::RichText::new(def.unwrap_or_else(|| f.label.clone())).small());
            } else {
                ui.label(egui::RichText::new(f.description()).small());
            }
            let mut meta = vec![if prob {
                format!("SPC Day {} {} probability outlook", o.day, o.ty.label())
            } else {
                format!("SPC Day {} categorical outlook", o.day)
            }];
            if !o.forecaster.is_empty() {
                meta.push(o.forecaster.clone());
            }
            if let Some(expire) = o.expire {
                meta.push(format!(
                    "valid until {}",
                    crate::timefmt::fmt_central(&expire)
                ));
            }
            ui.label(egui::RichText::new(meta.join(" · ")).weak().small());
            ui.label(
                egui::RichText::new("click the outline for the full discussion")
                    .weak()
                    .small(),
            );
        });
}

/// RadarScope-style measurement: A–B line, endpoint pins, and the draggable
/// blue bubble with the miles readout (tap to expand km + bearing).
/// Topmost tool layer so pins stay grabbable over markers.
fn draw_measure(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &mut StormApp) {
    let (Some(a), Some(b)) = (app.state.measure_a, app.state.measure_b) else {
        app.state.measure_bubble_rect = None;
        return;
    };
    let (ax, ay) = view.lonlat_to_view_px(a.0, a.1);
    let (bx, by) = view.lonlat_to_view_px(b.0, b.1);
    let pa = egui::pos2(origin.x + ax as f32, origin.y + ay as f32);
    let pb = egui::pos2(origin.x + bx as f32, origin.y + by as f32);

    // Line with a dark casing so it reads over echoes.
    painter.line_segment(
        [pa, pb],
        egui::Stroke::new(4.0, egui::Color32::from_black_alpha(200)),
    );
    painter.line_segment([pa, pb], egui::Stroke::new(2.0, egui::Color32::WHITE));

    // Endpoint pins (A green, B red) + amber halo when snapped to a pin/site.
    draw_measure_pin(
        painter,
        pa,
        egui::Color32::from_rgb(80, 220, 100),
        is_snapped(app, a),
    );
    draw_measure_pin(
        painter,
        pb,
        egui::Color32::from_rgb(255, 90, 90),
        is_snapped(app, b),
    );

    // Blue bubble at the midpoint (+ user drag offset).
    let meters = radar_render::surface_distance_m(a.0, a.1, b.0, b.1);
    let brg = radar_render::initial_bearing_deg(a.0, a.1, b.0, b.1);
    let mut lines: Vec<(String, egui::FontId, egui::Color32)> = vec![(
        format_miles(meters / 1609.344),
        egui::FontId::proportional(16.0),
        egui::Color32::WHITE,
    )];
    if app.state.measure_expanded {
        lines.push((
            format!("{:.1} km · brg {brg:03.0}°", meters / 1000.0),
            egui::FontId::proportional(12.0),
            egui::Color32::from_rgb(215, 235, 255),
        ));
    }
    let mid = egui::pos2((pa.x + pb.x) / 2.0, (pa.y + pb.y) / 2.0);
    let (ox, oy) = app.state.measure_label_offset.unwrap_or(BUBBLE_HOME);
    let rect = draw_bubble(painter, mid + egui::vec2(ox, oy), &lines);
    app.state.measure_bubble_rect = Some(rect);
}

/// One measurement endpoint pin with an optional snapped-on halo.
fn draw_measure_pin(painter: &egui::Painter, at: egui::Pos2, fill: egui::Color32, snapped: bool) {
    painter.circle_filled(at, 8.0, egui::Color32::from_black_alpha(200));
    painter.circle_filled(at, 6.0, fill);
    painter.circle_stroke(at, 6.0, egui::Stroke::new(1.5, egui::Color32::WHITE));
    if snapped {
        painter.circle_stroke(
            at,
            11.0,
            egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 209, 102)),
        );
    }
}

/// True when an endpoint sits exactly on a manual marker or radar site
/// (snapped points are copied verbatim, so exact equality holds).
fn is_snapped(app: &StormApp, pt: (f64, f64)) -> bool {
    app.state.markers.iter().any(|m| (m.lon, m.lat) == pt)
        || radar_core::sites::SITES
            .iter()
            .any(|s| (s.longitude, s.latitude) == pt)
}

/// Blue info bubble: stacked centered lines on a blue pill. Returns the
/// bubble rect for next frame's drag/tap hit-testing.
fn draw_bubble(
    painter: &egui::Painter,
    center: egui::Pos2,
    lines: &[(String, egui::FontId, egui::Color32)],
) -> egui::Rect {
    let galleys: Vec<_> = lines
        .iter()
        .map(|(t, f, c)| painter.layout_no_wrap(t.clone(), f.clone(), *c))
        .collect();
    let w = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max);
    let h: f32 = galleys.iter().map(|g| g.size().y).sum();
    let pad = egui::vec2(12.0, 8.0);
    let rect = egui::Rect::from_center_size(center, egui::vec2(w, h) + pad * 2.0);
    painter.rect_filled(rect, 10.0, egui::Color32::from_rgb(10, 132, 255));
    painter.rect_stroke(
        rect,
        10.0,
        egui::Stroke::new(1.5, egui::Color32::from_rgb(6, 82, 160)),
        egui::StrokeKind::Outside,
    );
    let mut y = rect.min.y + pad.y;
    for (galley, (_, _, color)) in galleys.iter().zip(lines.iter()) {
        let x = rect.center().x - galley.size().x / 2.0;
        painter.galley(egui::pos2(x, y), galley.clone(), *color);
        y += galley.size().y;
    }
    rect
}

/// The device's GPS fix: a blue dot with a white collar and a soft halo.
/// Drawn above the radar so "where am I" never disappears into the echoes,
/// but below the user's pins (a marker at the same spot stays visible).
fn draw_gps_position(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &StormApp) {
    let Some((lat, lon)) = app.state.gps_fix else {
        return;
    };
    if !lat.is_finite() || !lon.is_finite() {
        return;
    }
    let (w, h) = (view.width() as f64, view.height() as f64);
    let (vx, vy) = view.lonlat_to_view_px(lon, lat);
    if vx < -40.0 || vy < -40.0 || vx > w + 40.0 || vy > h + 40.0 {
        return;
    }
    let at = origin + egui::vec2(vx as f32, vy as f32);
    let blue = egui::Color32::from_rgb(66, 148, 255);
    let now = painter.ctx().input(|i| i.time) as f32;
    let breath = 0.5 + 0.5 * (now * 2.4).sin();
    // Soft breathing glow plus an outward ring that fades as it expands: the
    // classic live-location beacon, readable over any radar color.
    painter.circle_filled(at, 26.0, blue.gamma_multiply(0.05 + 0.05 * breath));
    painter.circle_filled(
        at,
        15.0 + 3.0 * breath,
        blue.gamma_multiply(0.12 + 0.10 * breath),
    );
    let phase = (now * 0.8).fract();
    painter.circle_stroke(
        at,
        11.0 + 22.0 * phase,
        egui::Stroke::new(
            2.0,
            blue.gamma_multiply(0.55 * (1.0 - phase) * (0.6 + 0.4 * breath)),
        ),
    );
    painter.circle_filled(at, 11.0, egui::Color32::from_black_alpha(110));
    painter.circle_stroke(at, 9.0, egui::Stroke::new(3.0, egui::Color32::WHITE));
    painter.circle_filled(at, 5.5, blue);
    painter
        .ctx()
        .request_repaint_after(std::time::Duration::from_millis(40));

    let label_at = egui::pos2(at.x + 15.0, at.y - 2.0);
    let font = egui::FontId::proportional(11.0);
    painter.text(
        label_at + egui::vec2(1.0, 1.0),
        egui::Align2::LEFT_CENTER,
        "You",
        font.clone(),
        egui::Color32::from_black_alpha(190),
    );
    painter.text(
        label_at,
        egui::Align2::LEFT_CENTER,
        "You",
        font,
        egui::Color32::WHITE,
    );
}

/// User-placed pins: amber dot + ring with a pill-backed label. Drawn last,
/// above radar, outlooks, warnings, tracks, sites, station/total labels and
/// the GPS dot (below only the measure tool), so dropped markers are never
/// buried; the dark pill keeps the label clear over bright echoes.
fn draw_markers(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &StormApp) {
    let (w, h) = (view.width() as f64, view.height() as f64);
    const PAD: f64 = 60.0;
    for (i, m) in app.state.markers.iter().enumerate() {
        let (vx, vy) = view.lonlat_to_view_px(m.lon, m.lat);
        if vx < -PAD || vy < -PAD || vx > w + PAD || vy > h + PAD {
            continue;
        }
        let pos = egui::pos2(origin.x + vx as f32, origin.y + vy as f32);
        let amber = egui::Color32::from_rgb(255, 209, 102);
        // Pin: dark-backed amber ring + solid core.
        painter.circle_filled(pos, 9.0, egui::Color32::from_black_alpha(200));
        painter.circle_filled(pos, 7.5, amber);
        painter.circle_stroke(
            pos,
            12.0,
            egui::Stroke::new(2.0, egui::Color32::from_black_alpha(180)),
        );
        // Pill-backed label so it reads over any radar color. An incoming
        // cell's ETA rides along when the tracker has one.
        let mut label = m.display();
        if !app.state.show_futurecast
            && let Some(eta) = app.marker_etas.get(i).and_then(|e| e.as_ref())
        {
            label.push_str(&format!(" · ~{}", fmt_eta(eta.minutes)));
        }
        draw_tag_label(
            painter,
            egui::pos2(pos.x + 14.0, pos.y - 8.0),
            egui::Align2::LEFT_TOP,
            &label,
            egui::FontId::proportional(14.0),
            amber,
        );
    }
}

/// GLM flash density over the last 20 minutes. Flashes are binned into
/// ~0.1° cells; the cell colour/alpha ramps from a single flash to a dense
/// cluster. This is the same data as the bolt glyphs, viewed as a field.
fn draw_lightning_density(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
) {
    use std::collections::HashMap;
    const BIN_DEG: f64 = 0.10;
    let now = chrono::Utc::now();
    let mut bins: HashMap<(i64, i64), u32> = HashMap::new();
    for strike in &app.state.lightning {
        if (now - strike.time).num_seconds() > 1200 {
            continue;
        }
        let key = (
            (strike.lat / BIN_DEG).floor() as i64,
            (strike.lon / BIN_DEG).floor() as i64,
        );
        *bins.entry(key).or_insert(0) += 1;
    }
    let max = bins.values().copied().max().unwrap_or(1).max(1);
    let clip = painter.clip_rect();
    for ((iy, ix), count) in bins {
        let south = iy as f64 * BIN_DEG;
        let west = ix as f64 * BIN_DEG;
        let (x0, y0) = view.lonlat_to_view_px(west, south + BIN_DEG);
        let (x1, y1) = view.lonlat_to_view_px(west + BIN_DEG, south);
        let rect = egui::Rect::from_min_max(
            egui::pos2(origin.x + x0 as f32, origin.y + y0 as f32),
            egui::pos2(origin.x + x1 as f32, origin.y + y1 as f32),
        );
        if !clip.intersects(rect) {
            continue;
        }
        let t = (count as f32 / max as f32).clamp(0.0, 1.0).sqrt();
        let color = egui::Color32::from_rgba_unmultiplied(
            (255.0 - 40.0 * t) as u8,
            (225.0 - 120.0 * t) as u8,
            (90.0 - 70.0 * t) as u8,
            (45.0 + 150.0 * t) as u8,
        );
        painter.rect_filled(rect, 0.0, color);
    }
}

/// GOES GLM flashes: a small lightning-bolt glyph for every strike. Fresh
/// strikes pulse (white/yellow with a glow), older ones settle to amber and
/// fade over 20 minutes.
fn draw_lightning(painter: &egui::Painter, origin: egui::Pos2, view: &MapView, app: &StormApp) {
    if app.state.lightning.is_empty() {
        return;
    }
    if app.state.lightning_density {
        draw_lightning_density(painter, origin, view, app);
        return;
    }
    let now = chrono::Utc::now();
    let time = painter.ctx().input(|i| i.time) as f32;
    let clip = painter.clip_rect();
    let mut animating = false;
    for strike in &app.state.lightning {
        let age = (now - strike.time).num_seconds().max(0) as f32;
        if age > 1200.0 {
            continue;
        }
        let (x, y) = view.lonlat_to_view_px(strike.lon, strike.lat);
        let at = egui::pos2(origin.x + x as f32, origin.y + y as f32);
        if !clip.contains(at) {
            continue;
        }
        let fade = (1.0 - age / 1200.0).clamp(0.2, 1.0);
        let fresh = age < 120.0;
        if fresh {
            animating = true;
        }
        let pulse = if fresh {
            0.55 + 0.45
                * (time * 5.0 + strike.time.timestamp_subsec_millis() as f32 / 1000.0)
                    .sin()
                    .abs()
        } else {
            1.0
        };
        let alpha = (fade * if fresh { 255.0 } else { 210.0 } * pulse.max(0.55)) as u8;
        let scale = if fresh {
            1.15 + 0.35 * pulse
        } else if age < 600.0 {
            0.95
        } else {
            0.8
        };
        let color = if fresh {
            egui::Color32::from_rgba_unmultiplied(255, 255, 225, alpha)
        } else if age < 600.0 {
            egui::Color32::from_rgba_unmultiplied(255, 200, 90, alpha)
        } else {
            egui::Color32::from_rgba_unmultiplied(255, 150, 70, alpha)
        };
        if fresh {
            // Soft concentric glow, not a hard badge: one filled disc read as
            // a gray circle around the bolt.
            for (radius, glow) in [(13.0, 8.0), (9.0, 13.0), (5.0, 20.0)] {
                painter.circle_filled(
                    at,
                    radius * scale,
                    egui::Color32::from_rgba_unmultiplied(
                        255,
                        255,
                        210,
                        (fade * glow * pulse) as u8,
                    ),
                );
            }
        }
        draw_lightning_bolt(painter, at, scale, color);
    }
    if animating {
        painter
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(80));
    }
}

/// A three-segment bolt, dark-outlined so it reads over bright radar.
fn draw_lightning_bolt(painter: &egui::Painter, at: egui::Pos2, scale: f32, color: egui::Color32) {
    let points: Vec<egui::Pos2> = [(0.0, -7.0), (-2.6, -0.6), (0.4, -0.6), (-2.0, 6.0)]
        .iter()
        .map(|(x, y)| at + egui::vec2(x * scale, y * scale))
        .collect();
    painter.add(egui::Shape::line(
        points.clone(),
        egui::Stroke::new(
            4.0 * scale,
            egui::Color32::from_rgba_unmultiplied(10, 12, 20, (color.a() as f32 * 0.75) as u8),
        ),
    ));
    painter.add(egui::Shape::line(
        points,
        egui::Stroke::new(2.0 * scale, color),
    ));
}

/// The model's marks: a labelled circle at the ground position, with the
/// altitude appended when the feature belongs in 3D.
fn draw_ai_annotations(
    painter: &egui::Painter,
    origin: egui::Pos2,
    view: &MapView,
    app: &StormApp,
) {
    for annotation in &app.state.ai_annotations {
        let (x, y) = view.lonlat_to_view_px(annotation.lon, annotation.lat);
        let center = egui::pos2(origin.x + x as f32, origin.y + y as f32);
        let mpp = radar_render::meters_per_pixel(annotation.lat, view.zoom).max(1.0);
        let radius_px = (annotation.radius_mi * 1609.344 / mpp).clamp(4.0, 400.0) as f32;
        let color = egui::Color32::from_rgb(
            annotation.kind.rgb()[0],
            annotation.kind.rgb()[1],
            annotation.kind.rgb()[2],
        );
        painter.circle_filled(center, radius_px, color.gamma_multiply(0.16));
        painter.circle_stroke(center, radius_px, egui::Stroke::new(1.8, color));
        painter.circle_filled(center, 3.0, color);
        let mut label = annotation.label.clone();
        if annotation.alt_kft > 0.5 {
            label.push_str(&format!(" · {:.0}k ft", annotation.alt_kft));
        }
        draw_tag_label(
            painter,
            egui::pos2(center.x + radius_px + 6.0, center.y - 6.0),
            egui::Align2::LEFT_BOTTOM,
            &label,
            egui::FontId::proportional(13.0),
            color,
        );
    }
}

/// Small modal for naming a new marker or editing an existing one.
fn marker_popup(ui: &egui::Ui, app: &mut StormApp) {
    let Some(idx) = app.state.pending_marker else {
        return;
    };
    if idx >= app.state.markers.len() {
        app.state.pending_marker = None;
        return;
    }
    let is_new = app.state.markers[idx].label.trim().is_empty();
    // The TextEdit is immediate-mode: its content must persist across frames
    // in app state, or every keystroke is erased on the next repaint (it
    // showed as "one flashing letter"). Edit the draft directly.
    let draft = &mut app.state.pending_marker_label;
    // The popup auto-focuses the field for a new pin so typing works
    // immediately. That request must fire exactly once per popup: doing it
    // every frame re-opens the Android IME, whose keyboard then opens and
    // closes in a loop.
    let mut focus = app.state.marker_focus_pending;
    let mut kbd = false;
    let mut to_save = false;
    let mut to_delete = false;
    let mut to_cancel = false;

    egui::Window::new(if is_new {
        "Name this marker"
    } else {
        "Edit marker"
    })
    .collapsible(false)
    .resizable(false)
    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, -140.0))
    .show(ui.ctx(), |ui| {
        ui.label("Label");
        let resp = ui
            .add(egui::TextEdit::singleline(draft).desired_width(260.0))
            .on_hover_text("Type a name, then press Enter or Save");
        // Grab focus automatically while naming a new pin so typing works
        // immediately (no need to click the field first).
        if is_new && focus {
            resp.request_focus();
            focus = false;
        }
        kbd = resp.has_focus();
        let typed_ok = !draft.trim().is_empty();
        if typed_ok && resp.lost_focus() {
            to_save = true; // Enter or click-away commits a non-empty name
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(typed_ok, egui::Button::new("Save"))
                .clicked()
            {
                to_save = true;
            }
            if ui.button("Delete").clicked() {
                to_delete = true;
            }
            if ui.button("Cancel").clicked() {
                to_cancel = true;
            }
        });
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            to_cancel = true;
        }
    });
    app.state.marker_focus_pending = focus;
    app.state.text_focus |= kbd;
    if kbd {
        // Mirror the field for the Android IME bridge: Gboard edits this text.
        app.state.text_focus_text = app.state.pending_marker_label.clone();
    }

    if to_delete {
        if idx < app.state.markers.len() {
            app.state.markers.remove(idx);
        }
        app.state.persist_markers();
        app.state.pending_marker = None;
        app.state.pending_marker_label.clear();
    } else if to_cancel {
        app.state.pending_marker = None;
        app.state.pending_marker_label.clear();
    } else if to_save {
        let name = app.state.pending_marker_label.trim().to_string();
        if !name.is_empty() {
            if let Some(m) = app.state.markers.get_mut(idx) {
                m.label = name;
            }
            app.state.persist_markers();
            app.state.pending_marker = None;
            app.state.pending_marker_label.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Labels ride the outline they name, so the line is visibly tied to the
    /// text. Every candidate has to be a point on the ring, not inside it.
    #[test]
    fn outlook_label_candidates_sit_on_the_outline() {
        let ring: Vec<egui::Pos2> = vec![
            egui::pos2(10.0, 10.0),
            egui::pos2(110.0, 10.0),
            egui::pos2(110.0, 110.0),
            egui::pos2(10.0, 110.0),
        ];
        let candidates = ring_label_candidates(&ring);
        assert!(candidates.len() >= 4, "expected points around the ring");
        // Every candidate lies on one of the four edges.
        for p in &candidates {
            let on_edge = (p.x - 10.0).abs() < 0.01
                || (p.x - 110.0).abs() < 0.01
                || (p.y - 10.0).abs() < 0.01
                || (p.y - 110.0).abs() < 0.01;
            assert!(on_edge, "candidate {p:?} is not on the outline");
        }
    }

    /// Candidate generation starts at the top of the ring, so a label lands
    /// somewhere readable when nothing is in the way.
    #[test]
    fn outlook_label_candidates_start_at_the_top() {
        let ring: Vec<egui::Pos2> = vec![
            egui::pos2(10.0, 10.0),
            egui::pos2(110.0, 10.0),
            egui::pos2(110.0, 110.0),
            egui::pos2(10.0, 110.0),
        ];
        let first = ring_label_candidates(&ring)[0];
        assert!((first.y - 10.0).abs() < 0.01, "first candidate {first:?}");
    }

    /// The anchor must not move when the map is panned: dragging translates
    /// every point by the same amount, so the chosen vertex has to follow.
    #[test]
    fn outlook_label_anchor_is_stable_under_pan() {
        use radar_core::outlooks::OutlookType as T;
        let ring: Vec<egui::Pos2> = vec![
            egui::pos2(40.0, 40.0),
            egui::pos2(170.0, 55.0),
            egui::pos2(140.0, 150.0),
            egui::pos2(60.0, 130.0),
        ];
        let before = ring_label_candidates(&ring);
        let a = outlook_label_anchor_order(&before, T::Tornado, 5)[0];
        let pan = egui::vec2(313.0, -87.0);
        let moved: Vec<egui::Pos2> = before.iter().map(|p| *p + pan).collect();
        let b = outlook_label_anchor_order(&moved, T::Tornado, 5)[0];
        assert!(
            (b - (a + pan)).length() < 0.01,
            "anchor moved relative to the map: {a:?} -> {b:?}"
        );
    }

    /// Zooming is a uniform scale, so the sampled outline and the chosen
    /// anchor must scale with it. Before this was pinned to a fixed pixel
    /// spacing, which re-sampled the ring on every zoom and made the labels
    /// hop along the border.
    #[test]
    fn outlook_label_candidates_are_stable_under_zoom() {
        use radar_core::outlooks::OutlookType as T;
        let ring: Vec<egui::Pos2> = vec![
            egui::pos2(40.0, 40.0),
            egui::pos2(170.0, 55.0),
            egui::pos2(140.0, 150.0),
            egui::pos2(60.0, 130.0),
        ];
        let before = ring_label_candidates(&ring);
        let a = outlook_label_anchor_order(&before, T::Tornado, 5)[0];
        let zoom = 2.5;
        let scaled: Vec<egui::Pos2> = ring
            .iter()
            .map(|p| egui::pos2(p.x * zoom, p.y * zoom))
            .collect();
        let after = ring_label_candidates(&scaled);
        assert_eq!(before.len(), after.len(), "sample count changed with zoom");
        for (p, q) in before.iter().zip(&after) {
            let expected = egui::pos2(p.x * zoom, p.y * zoom);
            assert!(
                (*q - expected).length() < 0.01,
                "candidate moved on the outline: {p:?} -> {q:?}"
            );
        }
        let b = outlook_label_anchor_order(&after, T::Tornado, 5)[0];
        let expected = egui::pos2(a.x * zoom, a.y * zoom);
        assert!(
            (b - expected).length() < 0.05,
            "label anchor jumped when zooming: {a:?} -> {b:?}"
        );
    }

    /// Different products take different sides of the same area, so nested
    /// bands do not stack on one bearing.
    #[test]
    fn outlook_label_bearings_differ_by_product() {
        use radar_core::outlooks::OutlookType as T;
        let north = outlook_label_bearing(T::Categorical, 4).y;
        let south = outlook_label_bearing(T::Wind, 5).y;
        assert!(north < 0.0 && south > 0.0);
        let west = outlook_label_bearing(T::Categorical, 4).x;
        let east = outlook_label_bearing(T::Tornado, 5).x;
        assert!(west < 0.0 && east > 0.0);
    }

    /// Degenerate geometry yields no label rather than a panic.
    #[test]
    fn outlook_label_candidates_skip_degenerate_rings() {
        assert!(ring_label_candidates(&[]).is_empty());
        assert!(ring_label_candidates(&[egui::pos2(1.0, 1.0), egui::pos2(2.0, 2.0)]).is_empty());
    }

    /// Probability labels name their hazard, so ALL mode (where categorical
    /// and probability outlines are drawn together) can tell a 10% tornado
    /// chance from a 10% hail chance.
    #[test]
    fn outlook_labels_name_the_hazard() {
        use radar_core::outlooks::{OutlookFeature, OutlookType as T};
        let base = |label: &str| OutlookFeature {
            dn: 4,
            label: label.into(),
            name: String::new(),
            stroke: [0, 0, 0],
            fill: [0, 0, 0],
            polygons: Vec::new(),
        };
        let cat = base("SLGT");
        assert_eq!(outlook_label_text(&cat, T::Categorical), "SLGT");
        let prob = base("0.10");
        assert_eq!(outlook_label_text(&prob, T::Tornado), "10% TOR");
        assert_eq!(outlook_label_text(&prob, T::Wind), "10% WIND");
        assert_eq!(outlook_label_text(&prob, T::Hail), "10% HAIL");
        // Conditional-intensity areas ship a bare "CIG1"; name the hazard too.
        let cig = base("CIG1");
        assert_eq!(outlook_label_text(&cig, T::Tornado), "CIG1 TOR");
        assert_eq!(outlook_label_text(&cig, T::Wind), "CIG1 WIND");
    }

    /// SPC ships the CIG areas with a pure-black stroke. The label text must
    /// be lightened or it vanishes into the dark plate, leaving a black box.
    #[test]
    fn outlook_label_colour_stays_legible() {
        let black = label_text_color([0, 0, 0]);
        assert!(
            black.r() > 120 && black.g() > 120 && black.b() > 120,
            "black label colour was not lightened: {black:?}"
        );
        // A bright SPC colour passes through untouched.
        let yellow = label_text_color([0xDD, 0xAA, 0x00]);
        assert_eq!(yellow, egui::Color32::from_rgb(0xDD, 0xAA, 0x00));
    }

    /// The map's hover probe reads the gate the pixel is in, reports the beam
    /// height and the geometry, and finds the column maximum for
    /// reflectivity-like products.
    #[test]
    fn hover_probe_reads_the_displayed_gate() {
        use radar_core::{MomentCalibration, MomentData, Sweep, Volume, VolumeMeta};
        let cal = MomentCalibration {
            scale: 1.0,
            offset: 2.0,
            threshold: 0.0,
        };
        // 50 km of 250 m gates: a 45 dBZ core inside 40 km, 10 beyond (and
        // 55 dBZ on the upper cut, to have a column maximum to find).
        let mk = |elev: f32, inner: f32| {
            let rays: Vec<f32> = (0..360).map(|i| i as f32).collect();
            let mut data = vec![0i16; 360 * 200];
            for r in 0..360 {
                for g in 0..200 {
                    let range_km = (g as f32 + 0.5) * 0.25;
                    let dbz = if range_km < 40.0 { inner } else { 10.0 };
                    data[r * 200 + g] = (dbz + 2.0) as i16;
                }
            }
            Sweep {
                elevation_deg: elev,
                elevation_measured_deg: elev,
                azimuth_width_deg: 1.0,
                azimuths_deg: rays,
                moments: vec![MomentData {
                    kind: radar_core::Moment::Reflectivity,
                    calibration: cal,
                    range_start_m: 0.0,
                    gate_size_m: 250.0,
                    gate_count: 200,
                    ray_count: 360,
                    data,
                }],
            }
        };
        let vol = Volume {
            meta: VolumeMeta {
                site_id: "KTWX".into(),
                volume_start: chrono::Utc::now(),
                vcp: None,
                sequence_number: None,
                sweep_count: 3,
                moments: vec![radar_core::Moment::Reflectivity],
            },
            sweeps: vec![mk(0.5, 45.0), mk(1.5, 55.0), mk(2.5, 45.0)],
        };
        let (slat, slon) = (39.0f64, -96.2f64);
        let at = |km_north: f64| slat + km_north / 111.0;

        let read = map_probe_at(
            &vol,
            None,
            radar_core::Moment::Reflectivity,
            0.5,
            slat,
            slon,
            at(30.0),
            slon,
            0.0,
            false,
        )
        .expect("a readout over the core");
        assert!(
            (read.range_km - 30.0).abs() < 1.0,
            "range {}",
            read.range_km
        );
        assert!(
            read.bearing_deg.abs() < 1.0 || (read.bearing_deg - 360.0).abs() < 1.0,
            "bearing {}",
            read.bearing_deg
        );
        assert_eq!(read.value, Some(45.0), "the pixel's own gate");
        assert!(
            (read.height_km - radar_core::sampling::beam_height_km(30.0, 0.5)).abs() < 0.05,
            "beam height {}",
            read.height_km
        );
        let (v, h) = read.column_max.expect("column maximum");
        assert_eq!(v, 55.0, "the strongest cut");
        assert!(h > read.height_km, "it comes from higher up");

        // Weak returns past the core: the value says so, it is not "nothing".
        let far = map_probe_at(
            &vol,
            None,
            radar_core::Moment::Reflectivity,
            0.5,
            slat,
            slon,
            at(45.0),
            slon,
            0.0,
            false,
        )
        .unwrap();
        assert_eq!(far.value, Some(10.0));

        // No echo under the pointer, no readout: past the volume's range...
        assert!(
            map_probe_at(
                &vol,
                None,
                radar_core::Moment::Reflectivity,
                0.5,
                slat,
                slon,
                at(555.0),
                slon,
                0.0,
                false,
            )
            .is_none(),
            "beyond the data"
        );
        // ...and where the Min dBZ filter hides the echo the map draws.
        assert!(
            map_probe_at(
                &vol,
                None,
                radar_core::Moment::Reflectivity,
                0.5,
                slat,
                slon,
                at(45.0),
                slon,
                20.0,
                false,
            )
            .is_none(),
            "below the map's own filter"
        );

        // The lines are in the pane's units (k ft, miles, compass).
        let lines = read.lines(radar_core::Moment::Reflectivity);
        assert!(lines[0].starts_with("REF 45 dBZ"), "{lines:?}");
        assert!(
            lines[1].contains("k ft") && lines[1].contains("mi "),
            "{lines:?}"
        );
        assert!(lines[2].starts_with("column max 55"), "{lines:?}");

        // The 0 °C overlay answers on hover whatever product is selected:
        // build a melting-layer sweep (a CC dip on the 2nd of 3 cuts) and add
        // it to the volume, then probe where the *echo* gate is empty.
        let mut melt_vol = vol.clone();
        for (sweep, cc) in melt_vol.sweeps.iter_mut().zip([0.99f32, 0.90, 0.99]) {
            let fine = radar_core::MomentCalibration {
                scale: 100.0,
                offset: 0.0,
                threshold: 0.0,
            };
            sweep.moments.push(MomentData {
                kind: radar_core::Moment::CorrelationCoefficient,
                calibration: fine,
                range_start_m: 0.0,
                gate_size_m: 250.0,
                gate_count: 200,
                ray_count: 360,
                data: vec![(cc * 100.0).round() as i16; 360 * 200],
            });
        }
        let melt = radar_core::derived::melting_layer_sweep(&melt_vol).expect("melting layer");
        assert!(melt.moments[0].value(0, 119).is_some(), "a dip was found");
        melt_vol.sweeps.push(melt);

        // Past the volume's range the echo value is gone, but the level
        // exists at the probe's own gate; want_melting=true must still answer.
        let with_level = map_probe_at(
            &melt_vol,
            None,
            radar_core::Moment::Reflectivity,
            0.5,
            slat,
            slon,
            at(30.0),
            slon,
            0.0,
            true,
        )
        .expect("the level answers even without a product match");
        let level = with_level.melting_kft.expect("a 0 °C level");
        // The dip is on the 1.5° cut: at 30 km that beam is ~0.84 km up,
        // i.e. about 2.7 kft.
        assert!(level > 1.5 && level < 6.0, "level {level} kft");
        let lines = with_level.lines(radar_core::Moment::Reflectivity);
        assert!(
            lines.iter().any(|l| l.starts_with("0 °C level")),
            "{lines:?}"
        );
        // With the overlay off, the same probe is just the echo readout.
        assert!(
            map_probe_at(
                &melt_vol,
                None,
                radar_core::Moment::Reflectivity,
                0.5,
                slat,
                slon,
                at(555.0),
                slon,
                0.0,
                false,
            )
            .is_none(),
            "no overlay, no level"
        );

        // A product this volume does not carry: no readout at all.
        assert!(
            map_probe_at(
                &vol,
                None,
                radar_core::Moment::Velocity,
                0.5,
                slat,
                slon,
                at(30.0),
                slon,
                0.0,
                false,
            )
            .is_none()
        );
    }

    fn view(zoom: f64) -> MapView {
        MapView {
            center_lat: 35.3331,
            center_lon: -97.2778,
            zoom,
            width_px: 1200.0,
            height_px: 800.0,
        }
    }

    /// Clicking an SPC outline: near an edge hits (most severe band wins),
    /// deep inside or well outside does not — the border is the target.
    #[test]
    fn outlook_border_click_hits_the_outline_only() {
        use radar_core::outlooks::{Outlook, OutlookFeature};
        let outer = vec![vec![vec![
            (-98.0, 34.0),
            (-96.0, 34.0),
            (-96.0, 36.0),
            (-98.0, 36.0),
        ]]];
        let inner = vec![vec![vec![
            (-97.4, 34.6),
            (-96.6, 34.6),
            (-96.6, 35.4),
            (-97.4, 35.4),
        ]]];
        let feature = |label: &str, dn: u16, polygons: Vec<Vec<Vec<(f64, f64)>>>| OutlookFeature {
            dn,
            label: label.to_string(),
            name: format!("{label} Risk"),
            stroke: [255, 255, 255],
            fill: [0, 0, 0],
            polygons,
        };
        let o = Outlook {
            day: 1,
            ty: radar_core::outlooks::OutlookType::Categorical,
            issue: None,
            valid: None,
            expire: None,
            forecaster: "SPC".into(),
            features: vec![feature("SLGT", 4, outer), feature("ENH", 5, inner)],
        };
        let view = MapView {
            center_lat: 35.0,
            center_lon: -97.0,
            zoom: 8.0,
            width_px: 800.0,
            height_px: 600.0,
        };
        // On the ENH edge (the inner box's west side at -97.4).
        let hit = outlook_border_at(&o, &view, -97.4, 35.0, 8.0).expect("border hit");
        assert_eq!(hit.label, "ENH");
        // On the outer edge, away from the inner band.
        let hit = outlook_border_at(&o, &view, -98.0, 35.0, 8.0).expect("outer border");
        assert_eq!(hit.label, "SLGT");
        // Inside the ENH box, far from every edge: no hit.
        assert!(outlook_border_at(&o, &view, -97.0, 35.0, 8.0).is_none());
        // Far outside: no hit.
        assert!(outlook_border_at(&o, &view, -90.0, 40.0, 8.0).is_none());
    }

    /// Segment distance is the primitive the border test is built on.
    #[test]
    fn point_segment_distance_is_clamped_to_the_segment() {
        // Perpendicular distance to a horizontal segment.
        assert!((point_segment_distance(5.0, 3.0, 0.0, 0.0, 10.0, 0.0) - 3.0).abs() < 1e-9);
        // Beyond the end: distance to the endpoint, not the infinite line.
        assert!((point_segment_distance(13.0, 4.0, 0.0, 0.0, 10.0, 0.0) - 5.0).abs() < 1e-9);
        // Degenerate segment.
        assert!((point_segment_distance(3.0, 4.0, 0.0, 0.0, 0.0, 0.0) - 5.0).abs() < 1e-9);
    }

    /// The churn window ages rasters out, so the count is per-second and a
    /// one-off burst does not warn forever.
    #[test]
    fn raster_churn_window_is_one_second() {
        use std::time::{Duration, Instant};
        let base = Instant::now();
        let mut q = std::collections::VecDeque::new();
        assert_eq!(prune_raster_times(&mut q, base, Duration::from_secs(1)), 1);
        assert_eq!(
            prune_raster_times(
                &mut q,
                base + Duration::from_millis(200),
                Duration::from_secs(1)
            ),
            2
        );
        // Two seconds later the early ones have aged out: only the new one.
        assert_eq!(
            prune_raster_times(
                &mut q,
                base + Duration::from_millis(2200),
                Duration::from_secs(1)
            ),
            1
        );
    }

    /// The polygon fill follows the user's slider, and 0% means no wash at
    /// all — overlapping warnings then show only their outlines.
    #[test]
    fn warning_fill_alpha_follows_the_slider() {
        assert!(
            (warning_fill_alpha(0.0, 1.0) - 0.95).abs() < 1e-6,
            "filled at rest"
        );
        assert_eq!(
            warning_fill_alpha(1.0, 1.0),
            0.0,
            "outline only under the pointer"
        );
        assert_eq!(warning_fill_alpha(0.5, 1.0), 0.475);
        assert_eq!(warning_fill_alpha(0.0, 0.5), 0.475);
        assert_eq!(warning_fill_alpha(0.0, 0.0), 0.0, "slider at zero");
        // Out-of-range values clamp instead of misbehaving.
        assert!((warning_fill_alpha(0.0, 3.0) - 0.95).abs() < 1e-6);
        assert_eq!(warning_fill_alpha(1.0, -1.0), 0.0);
    }

    #[test]
    fn watch_fill_follows_the_slider() {
        // The shipped default is 5% fill (95% transparent).
        assert!((watch_fill_alpha(0.0, 0.05) - 0.05).abs() < 1e-6);
        assert_eq!(watch_fill_alpha(1.0, 0.05), 0.0, "clears under the pointer");
        assert_eq!(watch_fill_alpha(-1.0, 0.05), 0.05, "clamped");
        assert!((watch_fill_alpha(0.0, 0.5) - 0.5).abs() < 1e-6);
        assert_eq!(watch_fill_alpha(0.0, 2.0), 1.0, "slider clamped");
    }

    /// Clicking a stack of overlapping warnings: the first click takes the
    /// most clickable one, the next click on the same spot steps to the one
    /// behind it and wraps, and a click anywhere else — or a stack that has
    /// changed — starts from the top again.
    #[test]
    fn warning_stack_clicks_walk_the_stack() {
        let ids: Vec<String> = ["small", "big"].iter().map(|s| s.to_string()).collect();
        let at = egui::pos2(100.0, 50.0);
        assert_eq!(cycle_pick(None, at, &ids), 0, "first click: most clickable");
        let first = Some((at, ids.clone(), 0));
        assert_eq!(cycle_pick(first.as_ref(), at, &ids), 1, "same spot: next");
        let second = Some((at, ids.clone(), 1));
        assert_eq!(cycle_pick(second.as_ref(), at, &ids), 0, "wraps around");
        // A few pixels of jitter are still "the same spot".
        assert_eq!(cycle_pick(first.as_ref(), egui::pos2(103.0, 52.0), &ids), 1);
        // Elsewhere, or with the stack changed, start over.
        assert_eq!(
            cycle_pick(first.as_ref(), egui::pos2(300.0, 200.0), &ids),
            0
        );
        let replaced: Vec<String> = vec!["new".to_string()];
        assert_eq!(cycle_pick(first.as_ref(), at, &replaced), 0);
        assert_eq!(
            cycle_pick(first.as_ref(), at, &[]),
            0,
            "empty stack is safe"
        );
    }

    /// The geo point under the anchor must stay under the anchor after
    /// zooming. A previous implementation double-counted the probe offset and
    /// flung the view thousands of km away on every zoom ("map disappears").
    #[test]
    fn zoom_keeps_anchor_point_stable() {
        for &(z0, z1) in &[(8.0, 9.0), (9.0, 8.0), (7.3, 11.9), (12.0, 4.0)] {
            for &anchor in &[(600.0, 400.0), (100.0, 700.0), (1150.0, 50.0)] {
                let cur = view(z0);
                let (lon, lat) = cur.view_px_to_lonlat(anchor.0, anchor.1);
                let mut dst = cur;
                zoom_view(&mut dst, cur, z1, anchor);
                let (nx, ny) = dst.lonlat_to_view_px(lon, lat);
                assert!(
                    (nx - anchor.0).abs() < 1e-6 && (ny - anchor.1).abs() < 1e-6,
                    "zoom {z0}->{z1} anchor {anchor:?}: point drifted to ({nx}, {ny})"
                );
            }
        }
    }

    /// Zooming straight in at the exact center must keep the center fixed.
    #[test]
    fn zoom_at_center_keeps_center() {
        let cur = view(8.0);
        let anchor = (600.0, 400.0);
        let mut dst = cur;
        zoom_view(&mut dst, cur, 9.5, anchor);
        assert!((dst.center_lat - cur.center_lat).abs() < 1e-6);
        assert!((dst.center_lon - cur.center_lon).abs() < 1e-6);
    }

    /// A concave polygon must come back fully triangulated (a fan fill would
    /// leak outside it — which is why earcut is used here).
    #[test]
    fn triangulate_fills_concave_polygon() {
        let ring = vec![
            egui::pos2(0.0, 0.0),
            egui::pos2(10.0, 0.0),
            egui::pos2(10.0, 10.0),
            egui::pos2(5.0, 5.0),
            egui::pos2(0.0, 10.0),
        ];
        let mesh = triangulate(&[ring], egui::Color32::RED).expect("mesh");
        assert_eq!(mesh.vertices.len(), 5);
        assert!(
            mesh.indices.len() >= 3,
            "must produce at least one triangle"
        );
        assert_eq!(mesh.indices.len() % 3, 0);
    }

    /// Exterior + hole ring must both be included and result in a valid
    /// triangulation (>=2 triangles for a square with a square hole).
    #[test]
    fn triangulate_handles_holes() {
        let outer = vec![
            egui::pos2(0.0, 0.0),
            egui::pos2(10.0, 0.0),
            egui::pos2(10.0, 10.0),
            egui::pos2(0.0, 10.0),
            egui::pos2(0.0, 0.0), // GeoJSON-style closed ring
        ];
        let hole = vec![
            egui::pos2(3.0, 3.0),
            egui::pos2(7.0, 3.0),
            egui::pos2(7.0, 7.0),
            egui::pos2(3.0, 7.0),
            egui::pos2(3.0, 3.0),
        ];
        let mesh = triangulate(&[outer, hole], egui::Color32::BLUE).expect("mesh");
        // 4 + 4 points, all referenced.
        assert_eq!(mesh.vertices.len(), 8);
        assert!(mesh.indices.len() >= 6, "square hole needs >=2 triangles");
        assert_eq!(mesh.indices.len() % 3, 0);
    }

    /// A band label must never be placed inside the hole that WPC cuts for
    /// the next amount band (the "1 inch inside the 2 inch area" bug).
    #[test]
    fn band_label_avoids_nested_hole() {
        let outer = vec![
            egui::pos2(0.0, 0.0),
            egui::pos2(100.0, 0.0),
            egui::pos2(100.0, 100.0),
            egui::pos2(0.0, 100.0),
        ];
        let hole = vec![
            egui::pos2(30.0, 30.0),
            egui::pos2(70.0, 30.0),
            egui::pos2(70.0, 70.0),
            egui::pos2(30.0, 70.0),
        ];
        let rings = [outer, hole];
        let at = band_label_point(egui::pos2(50.0, 50.0), &rings).expect("label spot");
        assert!(!ring_contains(&rings[1], at), "label landed in the hole");
        assert!(ring_contains(&rings[0], at), "label left the outer ring");
        // A spot already inside the band is kept as-is.
        let inside = egui::pos2(15.0, 50.0);
        assert_eq!(band_label_point(inside, &rings), Some(inside));
    }

    #[test]
    fn snap_prefers_manual_markers_then_sites() {
        use crate::state::MeasureEnd;
        let v = view(8.0);
        let markers = vec![(-97.0, 35.5)];
        let sites = vec![(-97.2778, 35.3331)];
        // Dead on a manual pin: snaps to it.
        let (mx, my) = v.lonlat_to_view_px(-97.0, 35.5);
        assert_eq!(
            snap_measure_point(&v, &markers, &sites, mx, my),
            (-97.0, 35.5)
        );
        // A few px off the pin: still snaps.
        assert_eq!(
            snap_measure_point(&v, &markers, &sites, mx + 5.0, my),
            (-97.0, 35.5)
        );
        // On a site (no marker near): snaps to the site.
        let (sx, sy) = v.lonlat_to_view_px(-97.2778, 35.3331);
        assert_eq!(
            snap_measure_point(&v, &[], &sites, sx, sy),
            (-97.2778, 35.3331)
        );
        // Open water: raw geo position round-trips through pixels.
        let (lon, lat) = snap_measure_point(&v, &markers, &sites, 100.0, 100.0);
        let (ex, ey) = v.lonlat_to_view_px(lon, lat);
        assert!((ex - 100.0).abs() < 1e-6 && (ey - 100.0).abs() < 1e-6);
        // Endpoint hit-testing finds the right pin.
        let a = (-97.0, 35.5);
        let b = (-96.0, 35.5);
        let (ax, ay) = v.lonlat_to_view_px(a.0, a.1);
        assert_eq!(
            endpoint_hit(&v, Some(a), Some(b), ax, ay),
            Some(MeasureEnd::A)
        );
        let (bx, by) = v.lonlat_to_view_px(b.0, b.1);
        assert_eq!(
            endpoint_hit(&v, Some(a), Some(b), bx, by),
            Some(MeasureEnd::B)
        );
        assert_eq!(endpoint_hit(&v, Some(a), Some(b), 5.0, 5.0), None);
    }

    #[test]
    fn wheel_notches_map_to_steps_one_for_one() {
        use egui::{Event, MouseWheelUnit, Vec2};
        let mut acc = 0.0f32;
        // One line notch = exactly one step (the "have to scroll a few times"
        // bug was a smoothed-delta threshold that dropped most notches).
        let mut ev = vec![Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            modifiers: Default::default(),
        }];
        assert_eq!(consume_wheel_steps(&mut ev, &mut acc), 1.0);
        assert!(ev.is_empty(), "wheel events must be consumed");
        // Up is negative.
        let mut ev = vec![Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0.0, -2.0),
            phase: egui::TouchPhase::Move,
            modifiers: Default::default(),
        }];
        assert_eq!(consume_wheel_steps(&mut ev, &mut acc), -2.0);
        // Touchpad points accumulate: 30 + 30 points = one step, 10 left over.
        let mk = |pts: f32| {
            vec![Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: Vec2::new(0.0, pts),
                phase: egui::TouchPhase::Move,
                modifiers: Default::default(),
            }]
        };
        let mut ev = mk(30.0);
        assert_eq!(consume_wheel_steps(&mut ev, &mut acc), 0.0);
        let mut ev = mk(30.0);
        assert_eq!(consume_wheel_steps(&mut ev, &mut acc), 1.0);
        assert!(
            (acc - 10.0).abs() < 1e-3,
            "residue kept for next time: {acc}"
        );
        // Non-wheel events pass through untouched.
        let mut ev = vec![Event::Key {
            key: egui::Key::Space,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }];
        assert_eq!(consume_wheel_steps(&mut ev, &mut acc), 0.0);
        assert_eq!(ev.len(), 1);
    }

    #[test]
    fn miles_readout_uses_statute_miles() {
        // 1 degree of latitude ≈ 69.1 mi; long hauls drop the decimal.
        assert_eq!(format_miles(111_194.9 / 1609.344), "69.1 mi");
        assert_eq!(format_miles(150.0), "150 mi");
    }

    #[test]
    fn data_age_formats_with_seconds_precision() {
        assert_eq!(fmt_data_age(0), "0s");
        assert_eq!(fmt_data_age(45), "45s");
        assert_eq!(fmt_data_age(272), "4m 32s");
        assert_eq!(fmt_data_age(3600 + 300), "1h 05m");
    }

    #[test]
    fn age_bands_follow_scan_cadence() {
        use radar_core::vcp::ScanMode;
        // Precip (~5 min cadence): fresh < 7.5 min, warn < 12.5 min.
        assert_eq!(age_band(ScanMode::Precip, 60), AgeBand::Fresh);
        assert_eq!(age_band(ScanMode::Precip, 8 * 60), AgeBand::Warn);
        assert_eq!(age_band(ScanMode::Precip, 20 * 60), AgeBand::Old);
        // Clear-air (~10 min cadence): an 11-min-old frame is still fresh.
        assert_eq!(age_band(ScanMode::ClearAir, 11 * 60), AgeBand::Fresh);
        assert_eq!(age_band(ScanMode::ClearAir, 20 * 60), AgeBand::Warn);
        assert_eq!(age_band(ScanMode::ClearAir, 30 * 60), AgeBand::Old);
    }

    #[test]
    fn eta_text_is_readable() {
        assert_eq!(fmt_eta(0.4), "0 min");
        assert_eq!(fmt_eta(14.2), "14 min");
        assert_eq!(fmt_eta(89.0), "89 min");
        assert_eq!(fmt_eta(119.8), "2h 00m");
        assert_eq!(fmt_eta(125.0), "2h 05m");
    }

    #[test]
    fn moment_value_formatting_preserves_small_range_precision() {
        assert_eq!(
            format_moment_value(radar_core::Moment::CorrelationCoefficient, 0.94),
            "CC 0.94"
        );
        assert_eq!(
            format_moment_value(radar_core::Moment::DifferentialReflectivity, 1.5),
            "ZDR 1.5 dB"
        );
        assert_eq!(
            format_moment_value(radar_core::Moment::SpecificDifferentialPhase, 2.3),
            "KDP 2.3 deg/km"
        );
        assert_eq!(
            format_moment_value(radar_core::Moment::Reflectivity, 52.4),
            "REF 52 dBZ"
        );
    }

    #[test]
    fn model_field_zero_is_transparent_and_probability_outlooks_are_clickable() {
        assert_eq!(model_field_rgba(radar_data::HrrrFieldKind::Cape, 0.0)[3], 0);
        assert_eq!(
            model_field_rgba(radar_data::HrrrFieldKind::Shear, 0.0)[3],
            0
        );
        assert!(model_field_rgba(radar_data::HrrrFieldKind::Cape, 500.0)[3] > 0);

        // Degenerate exterior ring must not promote a hole ring to exterior.
        let deg_outer = vec![
            egui::pos2(0.0, 0.0),
            egui::pos2(1.0, 0.0),
            egui::pos2(0.0, 0.0),
        ];
        let hole = vec![
            egui::pos2(2.0, 2.0),
            egui::pos2(5.0, 2.0),
            egui::pos2(5.0, 5.0),
            egui::pos2(2.0, 5.0),
        ];
        assert!(triangulate(&[deg_outer, hole], egui::Color32::RED).is_none());

        // Probability outlooks (Tornado 10%) must be hit-testable on their border.
        let o = radar_core::outlooks::Outlook {
            day: 1,
            ty: radar_core::outlooks::OutlookType::Tornado,
            issue: None,
            valid: None,
            expire: None,
            forecaster: "SPC".into(),
            features: vec![radar_core::outlooks::OutlookFeature {
                dn: 10,
                label: "0.10".into(),
                name: "10%".into(),
                stroke: [255, 255, 0],
                fill: [255, 255, 0],
                polygons: vec![vec![vec![
                    (-98.0, 34.0),
                    (-96.0, 34.0),
                    (-96.0, 36.0),
                    (-98.0, 36.0),
                ]]],
            }],
        };
        let v = MapView {
            center_lat: 35.0,
            center_lon: -97.0,
            zoom: 8.0,
            width_px: 800.0,
            height_px: 600.0,
        };
        let hit = outlook_border_at(&o, &v, -98.0, 35.0, 8.0).expect("tornado prob border hit");
        assert_eq!(hit.dn, 10);
    }

    #[test]
    fn compass_points_at_16_winds() {
        assert_eq!(compass16(0.0), "N");
        assert_eq!(compass16(45.0), "NE");
        assert_eq!(compass16(90.0), "E");
        assert_eq!(compass16(180.0), "S");
        assert_eq!(compass16(270.0), "W");
        assert_eq!(compass16(359.0), "N"); // wraps
    }

    #[test]
    fn smoothing_blends_matched_velocities() {
        let mk = |lon: f64, lat: f64, ve: f64, vn: f64| radar_render::StormTrack {
            lat,
            lon,
            vel_e: ve,
            vel_n: vn,
            speed_kmh: ve.hypot(vn) * 60.0,
            bearing_deg: 0.0,
            max_dbz: 50.0,
            prev_max_dbz: 48.0,
            cells: 18,
            prev_cells: 16,
        };
        // Fresh cell 5 km from the previous one: 50/50 blend.
        let prev = vec![mk(-97.0, 35.0, 1.0, 0.0)];
        let fresh = vec![mk(-96.95, 35.0, 1.2, 0.2)];
        let out = smooth_tracks(&prev, fresh);
        assert_eq!(out.len(), 1);
        assert!((out[0].vel_e - 1.1).abs() < 1e-9);
        assert!((out[0].vel_n - 0.1).abs() < 1e-9);
        // An unmatched cell keeps its own velocity.
        let far = vec![mk(-90.0, 40.0, 2.0, 0.0)];
        let out = smooth_tracks(&prev, far);
        assert!((out[0].vel_e - 2.0).abs() < 1e-9);
    }
}
