//! Application state: which site/product/tilt are selected, the animation
//! ring buffer of decoded volumes, live-vs-archive mode, and the current
//! map view + playhead.

use chrono::{DateTime, Utc};
use radar_core::{Moment, Volume};
use radar_render::MapView;
use std::collections::VecDeque;
use std::sync::Arc;

/// How many decoded volumes are kept resident for looping. 5 scans ≈ 25
/// minutes of wall-clock radar time: enough for a live loop without pinning
/// gigabytes of decoded gates.
///
/// Android gets the same small ring; phones are shared with the OS and the
/// per-app native budget is much tighter.
pub const RING_CAPACITY: usize = 5;

/// Resident-memory budget for the animation ring. Evicting oldest-first down
/// to this keeps the app's footprint predictable: leaving it open all night
/// must not push the system into swap (and, on a shared-memory GPU, into
/// driver buffer-eviction stalls that stutter the whole desktop). A decoded
/// volume runs ~125 MB, so 768 MiB fits the five-frame ring with headroom
/// and trims to four if a volume comes in unusually large.
#[cfg(not(target_os = "android"))]
pub const RING_BUDGET_BYTES: usize = 768 * 1024 * 1024;
#[cfg(target_os = "android")]
pub const RING_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// Never trim below this many frames — a loop needs a few scans to be a loop.
/// Archive windows and explicit "recent loop" loads are sized to this floor,
/// so a loaded window is never partially evicted by the memory budget.
#[cfg(not(target_os = "android"))]
pub const MIN_RING_FRAMES: usize = 4;
#[cfg(target_os = "android")]
pub const MIN_RING_FRAMES: usize = 3;

/// How long a live-timeline scrub hold lasts after the last touch. While a
/// hold is active, newly arriving live scans do not yank the playhead back to
/// the newest frame; once the user has been idle this long, it snaps back.
pub const TIMELINE_HOLD_SECS: u64 = 30;

/// Total 2D radar panes supported by this build (main + secondaries).
pub fn max_radar_panes() -> usize {
    if cfg!(target_os = "android") { 2 } else { 4 }
}

/// One secondary 2D radar pane. The main pane keeps the full app feature set;
/// secondary panes intentionally load only the newest scan from their own
/// site and render a lightweight map canvas.
#[derive(Clone)]
pub struct RadarPane {
    pub site_id: String,
    /// Default product for this pane (persisted in site.json).
    pub product: Option<Moment>,
    pub view: MapView,
    pub volume: Option<Arc<Volume>>,
    pub fetched_at: Option<std::time::Instant>,
    pub requested_at: Option<std::time::Instant>,
    pub error: Option<String>,
}

impl Default for RadarPane {
    fn default() -> Self {
        Self {
            site_id: String::new(),
            product: None,
            view: MapView::default(),
            volume: None,
            fetched_at: None,
            requested_at: None,
            error: None,
        }
    }
}

/// A map view centred on a radar site, used as the initial secondary-pane view.
pub fn view_for_site(site_id: &str) -> MapView {
    let Some(site) = radar_core::sites::site(site_id) else {
        return MapView::default();
    };
    MapView {
        center_lat: site.latitude,
        center_lon: site.longitude,
        zoom: 7.5,
        ..MapView::default()
    }
}

/// Parse a persisted product label (REF, VEL, ...) back into a [`Moment`].
pub fn moment_from_label(label: &str) -> Option<Moment> {
    [
        Moment::Reflectivity,
        Moment::Velocity,
        Moment::SpectrumWidth,
        Moment::DifferentialReflectivity,
        Moment::DifferentialPhase,
        Moment::SpecificDifferentialPhase,
        Moment::CorrelationCoefficient,
        Moment::CompositeReflectivity,
        Moment::Vil,
        Moment::EchoTops,
        Moment::Mesh,
        Moment::StormRelativeVelocity,
        Moment::DealiasedVelocity,
        Moment::Hydrometeor,
        Moment::SnowRate,
        Moment::MeltingLayer,
    ]
    .into_iter()
    .find(|moment| moment.label() == label)
}

/// Where a sounding came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SoundingKind {
    /// Open-Meteo pressure-level model profile (current default).
    #[default]
    Model,
    /// RAP 13 km analysis profile.
    Rap,
    /// Observed radiosonde (RAOB).
    Observed,
}

/// Approximate resident size of one decoded volume: gate data is the bulk
/// (i16 per gate per moment), plus azimuth tables and struct overhead.
fn volume_bytes(v: &radar_core::Volume) -> usize {
    let mut n = std::mem::size_of::<radar_core::Volume>() + v.sweeps.len() * 64;
    for s in &v.sweeps {
        n += std::mem::size_of::<radar_core::Sweep>();
        n += s.azimuths_deg.len() * std::mem::size_of::<f32>();
        for m in &s.moments {
            n += std::mem::size_of::<radar_core::MomentData>() + m.data.len() * 2;
        }
    }
    n
}

/// Products the selector offers for the current volume: whatever the volume
/// carries (decoded base moments plus the derived products attached at
/// decode), plus storm-relative velocity whenever velocity is present — SRM
/// is derived on demand from the motion sliders.
pub fn available_moments(state: &AppState) -> Vec<Moment> {
    let mut moments: Vec<Moment> = state
        .current()
        .map(|f| f.volume.meta.moments.clone())
        .unwrap_or_default();
    if moments.contains(&Moment::Velocity) && !moments.contains(&Moment::StormRelativeVelocity) {
        moments.push(Moment::StormRelativeVelocity);
    }
    if moments.is_empty() {
        moments.push(Moment::Reflectivity);
    }
    moments
}

/// Identity of one storm-relative derivation: the frame's scan time plus the
/// motion setting. Any change means a new SRM volume.
pub fn srm_key_of(volume: &Volume, toward_deg: f32, speed_kt: f32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    volume.meta.site_id.hash(&mut h);
    volume.meta.volume_start.timestamp_millis().hash(&mut h);
    toward_deg.to_bits().hash(&mut h);
    speed_kt.to_bits().hash(&mut h);
    h.finish()
}

/// A user-placed, labeled location pin on the map. Persisted to
/// `~/.config/stormscope/markers.json`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MapMarker {
    pub lat: f64,
    pub lon: f64,
    #[serde(default)]
    pub label: String,
}

impl MapMarker {
    /// Display name: the label, or a coordinate-based fallback.
    pub fn display(&self) -> String {
        if self.label.trim().is_empty() {
            format!("{:.3}, {:.3}", self.lat, self.lon)
        } else {
            self.label.trim().to_string()
        }
    }
}

/// Which pane the AI window is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiTab {
    #[default]
    Chat,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Follow the newest volume from the live poller.
    Live,
    /// Scrub through archive volumes for a chosen date.
    Archive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopState {
    Playing,
    Paused,
}

/// Which pill in the top-center badge row is under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeKind {
    Mode,
    Age,
    Alerts,
    Forecast,
    /// The "FutureCast" pill: HRRR simulated reflectivity. While it is
    /// active the same pill says "Live Radar" and turns the layer off.
    Futurecast,
}

/// Loaded HRRR FutureCast run: its plan, the frames received so far, and the
/// frame the user is looking at. Frames arrive progressively from the data
/// thread; a missing slot is still downloading.
pub struct FuturecastState {
    pub init: DateTime<Utc>,
    pub bbox: [f64; 4],
    pub plan: Vec<radar_data::futurecast::FrameInfo>,
    pub frames: Vec<Option<Arc<radar_data::futurecast::Frame>>>,
    pub selected: usize,
    /// True for the 48-hour extended cycle, false for the latest 18-hour run.
    pub extended: bool,
    /// When the run finished downloading; the overlay refreshes after 30 min.
    pub received_at: std::time::Instant,
}

impl FuturecastState {
    pub fn new(
        init: DateTime<Utc>,
        bbox: [f64; 4],
        plan: Vec<radar_data::futurecast::FrameInfo>,
        extended: bool,
    ) -> Self {
        let frames = vec![None; plan.len()];
        Self {
            init,
            bbox,
            plan,
            frames,
            selected: 0,
            extended,
            received_at: std::time::Instant::now(),
        }
    }

    pub fn selected_info(&self) -> Option<&radar_data::futurecast::FrameInfo> {
        self.plan.get(self.selected)
    }

    pub fn selected_frame(&self) -> Option<&Arc<radar_data::futurecast::Frame>> {
        self.frames.get(self.selected).and_then(Option::as_ref)
    }

    /// Store a frame in its plan slot. Returns whether it was useful.
    pub fn insert(&mut self, frame: Arc<radar_data::futurecast::Frame>) -> bool {
        let Some(index) = self.plan.iter().position(|info| info.hour == frame.hour) else {
            return false;
        };
        if let Some(slot) = self.frames.get_mut(index) {
            *slot = Some(frame);
            true
        } else {
            false
        }
    }

    pub fn loaded(&self) -> usize {
        self.frames.iter().filter(|f| f.is_some()).count()
    }

    /// First/last slot with a decoded frame, for the jump buttons and the
    /// auto-loop (missing frames just extend the wait).
    pub fn first_loaded(&self) -> Option<usize> {
        self.frames.iter().position(Option::is_some)
    }

    pub fn last_loaded(&self) -> Option<usize> {
        self.frames.iter().rposition(Option::is_some)
    }
}

/// An in-flight bulk radar load (a live prime refill or an archive window):
/// what is downloading, and how far along. The map shows it as a prominent
/// pill so a multi-second download never reads as the app being stuck.
#[derive(Clone, Debug)]
pub struct LoadProgress {
    pub label: String,
    pub done: u32,
    pub total: u32,
    /// True when the current file is coming from the on-disk cache; false
    /// only when it is actually being downloaded from S3.
    pub cached: bool,
    pub at: std::time::Instant,
}

/// A long Android background spell just ended and the live feed is catching
/// up. `from` is the newest scan that was already on screen when the app
/// resumed; a frame newer than that is the one the catch-up is waiting for.
///
/// The map draws a full-width "downloading the latest radar frame" strip
/// while this is set. It is created only on resume, never by a download
/// started while the app is in use, so live polling and archive loads stay
/// quiet.
#[derive(Clone, Copy, Debug)]
pub struct ResumeCatchup {
    pub from: Option<DateTime<Utc>>,
    pub since: std::time::Instant,
}

/// Which page the map Controls window is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapControlsTab {
    /// Radar layers, analysis tools, QC and alert display.
    Display,
    /// SPC convective outlook layers, legend and fill.
    Outlook,
    /// WPC Winter Storm Severity Index layers, legend and fill.
    Wpc,
}

/// A PWPF map area: one vector band, or the continuous ice raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PwpfHit {
    Feature(usize),
    Raster,
}

/// State captured before entering winter mode, so the Winter mode button and
/// automatic mode can restore the user's normal setup when they leave it.
#[derive(Clone, Debug)]
pub struct WinterSnapshot {
    pub moment: Moment,
    pub tilt_deg: f32,
    pub min_dbz: f32,
    pub show_melting_layer: bool,
    pub view3d_shell_preset: ShellPreset,
    pub show_futurecast: bool,
    pub show_tracks: bool,
    pub show_rotation: bool,
    pub show_hail_cores: bool,
    pub show_outlook: bool,
    pub show_alerts: bool,
    pub show_watches: bool,
    pub show_wpc: bool,
    pub wpc_all_components: bool,
    pub wpc_component: radar_core::wssi::WssiComponent,
    pub wpc_period: radar_core::wssi::WssiPeriod,
    pub show_pwpf: bool,
    pub pwpf_product: radar_core::pwpf::PwpfProduct,
    pub pwpf_day: radar_core::pwpf::PwpfDay,
}

/// Which set the alerts browser is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertsTab {
    /// Every active alert nationwide.
    All,
    /// Only alerts whose polygon lies near the selected radar site.
    Station,
    /// Active NWS watches nationwide. Kept separate from the warning lists so
    /// the watch layer can be toggled independently on the map.
    Watches,
    /// Active alerts with no polygon (zone/county based). Text and timing
    /// only — nothing to draw or center the map on — so they live on their
    /// own tab instead of crowding the polygon alerts.
    Zones,
    /// Historical warnings for the archive day (IEM VTEC archive).
    Archive,
    /// The same archive day, restricted to the selected station's area
    /// (polygon-based warnings only).
    ArchiveStation,
}

/// Union of the sweep set and the point set, deduped by alert id (the sweep
/// entry stays when both have it, so ordering by severity is preserved).
pub fn merge_alerts(
    slow: &[radar_core::warnings::Warning],
    fast: &[radar_core::warnings::Warning],
) -> Vec<radar_core::warnings::Warning> {
    let mut out: Vec<radar_core::warnings::Warning> = slow.to_vec();
    for w in fast {
        if let Some(existing) = out.iter_mut().find(|s| s.id == w.id) {
            // The fast point fetch is the one enriched with NWS zone
            // geometry. Keep it over the unshaded nationwide copy.
            if existing.polygon.is_none() && w.polygon.is_some() {
                *existing = w.clone();
            }
        } else {
            out.push(w.clone());
        }
    }
    out
}

/// Watches and advisories are large, national boxes: a site-radius alert
/// fetch can miss one that still belongs on the map (and advisories share the
/// watch layer). Add every watch/advisory from the nationwide list the site
/// list does not already carry, preserving order; if a live copy came in
/// unshaded, prefer the nationwide copy's zone geometry.
pub fn merge_watch_layer(
    mut live: Vec<radar_core::warnings::Warning>,
    all: &[radar_core::warnings::Warning],
) -> Vec<radar_core::warnings::Warning> {
    for w in all {
        if !w.is_watch_layer() || w.is_marine() {
            continue;
        }
        if let Some(existing) = live.iter_mut().find(|x| x.id == w.id) {
            if existing.polygon.is_none() && w.polygon.is_some() {
                *existing = w.clone();
            }
        } else {
            live.push(w.clone());
        }
    }
    live
}

/// Radius (km) within which an alert counts as "at" the selected station:
/// the same radius the near-site fetch uses, i.e. the radar's practical
/// warning area.
pub const STATION_ALERT_RADIUS_KM: f64 = 400.0;

/// One end of the measure-tool line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasureEnd {
    A,
    B,
}

/// Whatever a measure-mode drag is currently moving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasureDrag {
    End(MeasureEnd),
    Label,
}

/// Which pane owns the central area while the 3D volume pane is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaneMax {
    /// Side-by-side split: 2D map and 3D volume with a draggable divider.
    #[default]
    None,
    /// The 2D map fills the central area.
    Map,
    /// The 3D volume fills the central area.
    View3d,
}

/// One line of the meteorologist conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AiRole {
    User,
    Assistant,
    /// An error or status note (never sent to the model).
    Note,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AiChatMessage {
    pub role: AiRole,
    pub text: String,
}

/// What an AI map mark means; drives its colour and where it reads best.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiAnnotationKind {
    Tornado,
    Hail,
    Wind,
    Flood,
    /// An updraft / storm-top feature that only makes sense in 3D.
    Updraft,
    Generic,
}

impl AiAnnotationKind {
    pub fn rgb(self) -> [u8; 3] {
        match self {
            AiAnnotationKind::Tornado => [255, 90, 180],
            AiAnnotationKind::Hail => [255, 175, 60],
            AiAnnotationKind::Wind => [255, 225, 90],
            AiAnnotationKind::Flood => [80, 220, 150],
            AiAnnotationKind::Updraft => [120, 200, 255],
            AiAnnotationKind::Generic => [120, 200, 255],
        }
    }
}

/// A mark the AI put on the maps: a labelled circle on the 2D map and a ring
/// (plus an altitude pole in 3D) in the volume pane.
#[derive(Debug, Clone)]
pub struct AiAnnotation {
    pub lat: f64,
    pub lon: f64,
    /// Circle radius on the ground, miles.
    pub radius_mi: f64,
    /// Height of the feature (kft AGL); 0 = surface. 3D-only features use this.
    pub alt_kft: f32,
    pub label: String,
    pub kind: AiAnnotationKind,
}

/// The view the AI is allowed to change, captured before a `MAP:` manoeuvre
/// so the report window can put everything back.
#[derive(Debug, Clone)]
pub struct AiViewSaved {
    pub center_lat: f64,
    pub center_lon: f64,
    pub zoom: f64,
    pub moment: Moment,
    pub tilt_deg: f32,
    pub view3d_open: bool,
    pub pane_max: PaneMax,
    pub view3d_yaw: f32,
    pub view3d_pitch: f32,
    pub view3d_dist_km: f32,
    pub view3d_ve: f32,
    pub view3d_section: bool,
    pub view3d_section_az: f32,
    pub show_melting_layer: bool,
}

/// One Central day of cached scans for the selected site.
#[derive(Debug, Clone)]
pub struct CachedDay {
    pub date: chrono::NaiveDate,
    pub scans: usize,
    pub bytes: u64,
    pub first: chrono::DateTime<chrono::Utc>,
    pub last: chrono::DateTime<chrono::Utc>,
}

/// One radar volume present in the on-disk cache for the selected site.
#[derive(Debug, Clone, Copy)]
pub struct CachedScan {
    pub start: chrono::DateTime<chrono::Utc>,
    pub bytes: u64,
}

/// One frame in the animation ring.
pub struct Frame {
    pub volume_start: DateTime<Utc>,
    pub volume: Arc<Volume>,
    /// Approximate resident bytes of `volume` (ring budget accounting).
    pub bytes: usize,
}

/// The video currently open in the in-app player.
#[derive(Debug, Clone)]
pub struct YouTubePlayer {
    pub id: String,
    pub title: String,
}

/// One placed SPC outlook map label: its screen rect and which product/risk
/// level it names. Labels behave like the outlines they sit on — hover lights
/// the boundary, click opens the discussion — so the text is a real target
/// rather than decoration.
#[derive(Debug, Clone, Copy)]
pub struct OutlookLabelHit {
    pub rect: egui::Rect,
    pub ty: radar_core::outlooks::OutlookType,
    pub dn: u16,
}

pub struct AppState {
    pub mode: Mode,
    /// Selected archive day (Central-date; edited in the Archive popup).
    pub archive_date: chrono::NaiveDate,
    /// The Archive popup (opened from Settings), and the time of day
    /// (Central, minutes since midnight) the user wants to pull from.
    pub archive_popup_open: bool,
    /// The product explainer window (the (i) beside the Product selector).
    pub product_help_open: bool,
    pub archive_minute: u32,
    /// Warning-archive backfill progress (from the background crawler).
    pub archive_crawl: Option<radar_data::warnings_archive::CrawlStatus>,
    /// Historical warnings loaded for the archive tab (Central day), and the
    /// same list presented as live-alert-shaped values (index aligned).
    pub archive_warnings: Vec<radar_data::warnings_archive::HistoricWarning>,
    pub archive_warning_view: Vec<radar_core::warnings::Warning>,
    /// Which Central day `archive_warnings` holds.
    pub archive_warnings_date: Option<chrono::NaiveDate>,
    /// In-flight request (day + when sent): dedupes tab clicks and bounds
    /// retries, exactly like the totals window does.
    pub archive_warnings_requested: Option<(chrono::NaiveDate, std::time::Instant)>,
    /// Historical warning whose NWS text popup is open (PROD_ID), the
    /// fetched texts (None = unavailable), and the in-flight requests.
    pub archive_detail: Option<String>,
    pub archive_texts: std::collections::HashMap<String, Option<String>>,
    pub archive_text_requested: std::collections::HashSet<String>,
    /// The in-flight bulk radar load, if any (see [`LoadProgress`]).
    pub load_progress: Option<LoadProgress>,
    /// When this app last asked its data thread for the shared two-hour
    /// window that keeps every pane's timeline scrubbable. Throttles the
    /// automatic seed so a short pane window is not re-requested every frame.
    pub window_requested_at: Option<std::time::Instant>,
    /// Android: a long spell in the background just ended and the newest
    /// scan is being fetched (see [`ResumeCatchup`]). Drives the prominent
    /// resume strip; `None` for every download started in-app.
    pub resume_catchup: Option<ResumeCatchup>,
    /// The first live radar frame has actually been painted on the map.
    /// Startup keeps the large loading card up until this becomes true.
    pub startup_radar_visible: bool,
    /// Last site whose volumes were dropped as "not the selected station"
    /// (logs once per distinct site so a desync is visible).
    pub site_mismatch_logged: Option<String>,
    /// Pending "park the playhead at this moment once the radar lands"
    /// (armed by clicking a historical warning; consumed in the pump).
    pub archive_jump: Option<(chrono::DateTime<chrono::Utc>, std::time::Instant)>,
    /// Historical warning under the map pointer, and when its hover began
    /// (the overlay's tooltip dwell).
    pub archive_hover: Option<String>,
    pub archive_hover_at: f64,
    /// Historical warning just selected in the browser: keep its polygon on
    /// screen for a short while even if the loaded scan is slightly outside
    /// its in-effect window (the playhead seek can lag the archive load).
    pub archive_focus: Option<(String, std::time::Instant)>,
    /// The per-pane control windows (opened from each pane's bottom-right
    /// "Controls" chip). The sidebar keeps everything else.
    pub map_controls_open: bool,
    pub map_controls_tab: MapControlsTab,
    pub view3d_controls_open: bool,
    pub loop_state: LoopState,
    /// Draw the rotating sweep around the selected live radar site. Off leaves
    /// the site marker static and stops its continuous repaint. Persisted in
    /// the shared site prefs on Linux, Windows and Android.
    pub radar_sweep_animation: bool,
    /// Product to save for pane 1 while winter mode is active. The preset is
    /// temporary, so a settings save must not make SNOW the startup product.
    pub persist_product_override: Option<Moment>,
    /// Android: a map drag temporarily paused an active loop; resume it when
    /// the finger lifts. Without this, every playback frame rasterized under
    /// the drag and produced judder.
    pub resume_loop_after_drag: bool,
    /// The user is dragging the timeline scrub strip. The map uses this to
    /// rasterize at reduced resolution instead of doing a full raster for
    /// every pointer event.
    pub timeline_scrubbing: bool,
    /// Live-mode scrub hold: when the user last touched the radar timeline.
    /// While set, new live scans must not move the playhead forward; it is
    /// cleared after [`TIMELINE_HOLD_SECS`] of no touches, when the app
    /// resumes, or when the user returns to live/archive mode.
    pub timeline_scrub_last_touch: Option<std::time::Instant>,
    /// The pointer is currently held down on the scrub strip. A stationary
    /// finger still counts as touching, so the idle timer must not fire.
    pub timeline_scrub_pointer_down: bool,
    /// The Last 2hr confirmation modal is open.
    pub confirm_last_two_hours: bool,
    pub fps: f32,

    // Selection
    pub site_id: String,
    /// Explicit startup site chosen with "Set default"; `None` = automatic
    /// (nearest radar to the GPS fix on Android, otherwise the hard-coded
    /// fallback KTLX/Norman).
    pub default_site: Option<String>,
    pub moment: Moment,
    pub tilt_deg: f32,
    pub opacity: f32,
    /// Minimum dBZ filter (the "Min dBZ" slider): suppresses returns below
    /// this strength — the fix for clear-air clutter reading as a green blob.
    /// Only applied to Reflectivity-family moments.
    pub min_dbz: f32,

    // Map
    pub view: MapView,
    /// Total 2D radar panes (1 = normal single map). Desktop/Linux/Windows
    /// allow up to 4; Android allows 2.
    pub radar_panes: usize,
    /// Which pane fills the whole central area in multi-pane mode: 0 is pane 1,
    /// 1.. are the secondary panes. `None` is the normal grid.
    pub maximized_pane: Option<usize>,
    /// Secondary panes for slots 2..=4. Always three slots are allocated; the
    /// active count is `radar_panes`.
    pub secondary_radar_panes: Vec<RadarPane>,
    /// Pane count to restore when FutureCast is switched back to Live Radar.
    /// FutureCast owns the whole central map, so entering it collapses the
    /// multi-pane layout temporarily without losing the user's pane setup.
    pub futurecast_pane_restore: Option<usize>,

    // Animation ring: index 0 = oldest retained, last = newest.
    pub ring: VecDeque<Frame>,
    /// Playhead into `ring` (0..ring.len()). Clamped on push.
    pub playhead: usize,
    /// Resident bytes across `ring` (sum of `Frame::bytes`).
    pub ring_bytes: usize,
    /// Eviction budget for `ring_bytes` (a field, not just the const, so
    /// tests can shrink it).
    pub ring_budget_bytes: usize,

    // Alerts
    /// Every alert the app draws and lists: the 400 km sweep merged with the
    /// fast-lane point set below (`rebuild_alerts`).
    pub alerts: Vec<radar_core::warnings::Warning>,
    /// The slower 400 km sweep around the station (newest fetch).
    pub alerts_slow: Vec<radar_core::warnings::Warning>,
    /// Alerts the API says apply *exactly to the station*, polled every
    /// minute (a few hundred bytes per fetch). New warnings show up here
    /// first, so the badge flashes and the polygons appear within a minute of
    /// issuance, while the wider sweep catches up on its own cadence.
    pub alerts_fast: Vec<radar_core::warnings::Warning>,
    /// Every active alert nationwide, for the alerts browser.
    pub all_alerts: Vec<radar_core::warnings::Warning>,
    /// Master switch for spoken alerts (desktop builds only). Persisted in
    /// `voice-alerts.json`; the per-family switches narrow it.
    pub voice_alerts: bool,
    pub voice_tornado: bool,
    pub voice_severe_thunderstorm: bool,
    pub voice_watches: bool,
    pub voice_other_warnings: bool,
    /// Piper voice id selected in Settings (`None` = best installed voice,
    /// currently the female lessac high model). Android uses system TTS.
    pub voice_model: Option<String>,
    /// Android opt-in background Storm Watch service. The Android
    /// SharedPreferences value is the source of truth; this is synced from
    /// Java for the Settings checkbox.
    pub storm_watch_enabled: bool,
    pub storm_watch_polled_at: f64,
    pub show_alerts: bool,
    /// NWS watch polygons are a separate map layer: watches are broad,
    /// long-fused boxes and many people run with them hidden. On by default;
    /// the watch-fill slider sets their shading (default 5% fill).
    pub show_watches: bool,
    /// Last `show_watches` value this app mirrored from the primary. Lets a
    /// secondary pane's own Map Controls change the app-wide watch layer
    /// without the per-frame sync immediately overwriting it.
    pub synced_show_watches: bool,
    /// Watch box fill opacity (0 = outline only). Defaults to 5% (95%
    /// transparent); the pointer still clears the fill locally.
    pub watch_fill: f32,
    /// Alerts browser visibility and which tab is showing.
    pub alerts_popup_open: bool,
    pub alerts_tab: AlertsTab,
    /// Search box contents for the alerts browser.
    pub alerts_filter: String,
    /// Alert id under the pointer in the alerts browser: the map glows that
    /// polygon so a list row can be matched to the warning on screen.
    pub alerts_hover: Option<String>,
    /// How opaque warning polygon fills are drawn: 1.0 is the shipped look
    /// (a light wash that lets the radar through), 0.0 leaves just the
    /// outlines. The Settings menu carries the slider.
    pub alerts_fill: f32,
    /// Warnings under the pointer *on the map*, most clickable first: the
    /// polygon whose outline is nearest the pointer, then the containing
    /// polygons smallest first (see `ui::alerts::warning_stack_at`). Every one
    /// of them glows and is named — the first at full strength, because that
    /// is what a click opens — so pointing at a warning shows what it is
    /// without opening anything.
    pub alerts_map_stack: Vec<String>,
    /// SPC risk category (`DN`) under the map pointer, for the outline
    /// emphasis and the "what does this level mean" tooltip.
    pub outlook_hover: Option<u16>,
    /// Which product `outlook_hover` came from. The same DN appears in every
    /// product's band set, so the emphasis and tooltip need the product too —
    /// otherwise ALL mode highlights the wrong outline (or none).
    pub outlook_hover_ty: Option<radar_core::outlooks::OutlookType>,
    /// Placed outline labels from the last painted frame, so the text itself
    /// is a click/hover target and not just decoration.
    pub outlook_label_hits: Vec<OutlookLabelHit>,
    /// egui time the current outlook hover began (tooltip dwell).
    pub outlook_hover_at: f64,
    /// egui time when the current map hover began, for the tooltip's
    /// dwell delay (a passing pointer should not pop text).
    pub alerts_map_hover_at: f64,
    /// Alert id the browser last jumped to, and when (egui time, seconds):
    /// the map flashes it, then settles into a steady highlight.
    pub alerts_focus: Option<String>,
    pub alerts_focus_at: f64,
    /// Alert id whose NOAA detail popup is open (set by the browser's
    /// Details button or by clicking a warning polygon on the map).
    pub alert_detail: Option<String>,

    // Storm reports (Preliminary Local Storm Reports) and Mesoscale
    // Discussions: both polled every five minutes by the coordinator.
    /// Newest-first list of reports (12 h window, capped) with coordinates.
    pub lsrs: Vec<radar_data::lsrs::Lsr>,
    pub show_lsrs: bool,
    /// Report id under the pointer / whose detail popup is open.
    pub lsr_hover: Option<String>,
    pub lsr_hover_at: f64,
    pub lsr_detail: Option<String>,
    /// Active SPC mesoscale discussions by number.
    pub mcds: Vec<radar_data::mcds::Mcd>,
    pub show_mcds: bool,
    /// Opacity of the mesoscale-discussion area fill (0 = outline only).
    /// Defaults to 5% fill, i.e. 95% transparent.
    pub mcd_fill: f32,
    /// Discussion number under the pointer / whose detail popup is open.
    pub mcd_hover: Option<u32>,
    pub mcd_hover_at: f64,
    pub mcd_detail: Option<u32>,

    // Device location (Android). The first fix selects the nearest radar
    // and points the forecast at the user; the map chip can ask for a fresh
    // one at any time.
    pub gps_fix: Option<(f64, f64)>,
    /// egui-clock time of the last JNI poll (throttles to once every couple
    /// of seconds while a fix is outstanding).
    pub gps_polled_at: f64,
    /// The first fix has been applied (polling can stop).
    pub gps_applied: bool,
    /// A locate request is in flight (drives the chip's busy state).
    pub gps_waiting: bool,
    /// Soft-keyboard height in points (Android IME inset), polled while the
    /// AI windows are open so the chat box can stay above the keyboard.
    pub ime_inset_pt: f32,
    pub ime_polled_at: f64,

    // NWS forecast (station by default, or a point picked on the map).
    pub forecast: Option<radar_core::forecast::Forecast>,
    /// Current conditions from the nearest reporting station (same point as
    /// the forecast above).
    pub observation: Option<radar_core::forecast::Observation>,
    pub forecast_open: bool,
    /// The forecast window's top tab: forecast details or weather videos.
    pub forecast_videos_tab: bool,
    /// Armed by the window's "select on map" control: the next map click
    /// becomes the forecast point.
    pub forecast_pick_mode: bool,
    /// The window was minimized to let a map pick happen; reopen it as soon
    /// as the point lands.
    pub forecast_reopen_after_pick: bool,
    /// Manually picked forecast point; `None` = follow the selected station.
    pub forecast_point: Option<(f64, f64)>,
    /// The current point came from the device's GPS fix (not a manual pin),
    /// so a fresh fix may move it.
    pub forecast_point_gps: bool,
    /// Station id the request/result corresponds to, so the window can tell
    /// when a site switch needs a refetch.
    pub forecast_site: String,
    /// Coordinates already requested (dedupes sends while one is in flight).
    pub forecast_requested: Option<(f64, f64)>,
    // Synoptic (Mesowest) stations — the free, broad-coverage network that
    // aggregates NWS + state mesonets + personal weather stations (including
    // Ambient Weather) behind a single token.
    pub synoptic_token: String,
    pub synoptic_remember_token: bool,
    pub synoptic_show_token: bool,
    pub synoptic_open: bool,
    /// The Settings → "Synoptic settings…" popup.
    pub synoptic_settings_open: bool,
    pub synoptic_selected: Option<String>,
    pub synoptic_stations: Vec<radar_data::synoptic::SynopticStation>,
    pub synoptic_last_fetch: Option<std::time::Instant>,
    pub synoptic_last_attempt: Option<std::time::Instant>,
    /// Last map centre the Synoptic fetch was made for (lat, lon, zoom).
    pub synoptic_last_view: Option<(f64, f64, f64)>,
    pub synoptic_error: Option<String>,
    pub synoptic_pending: bool,
    pub show_synoptic: bool,
    /// Free METAR airport observations, merged into the same station layer.
    pub show_metar: bool,
    pub metar_last_fetch: Option<std::time::Instant>,
    pub metar_last_attempt: Option<std::time::Instant>,
    pub metar_error: Option<String>,
    pub metar_pending: bool,
    /// Recent reports for the METAR station whose popup is open.
    pub metar_history: Option<std::sync::Arc<radar_data::MetarHistory>>,
    pub metar_history_requested: Option<String>,
    pub metar_history_pending: bool,
    pub metar_history_error: Option<String>,
    // Ambient Weather — the user's own personal weather station, which
    // Synoptic's free feed does not include.
    pub ambient_api_key: String,
    pub ambient_app_key: String,
    pub ambient_remember_keys: bool,
    pub ambient_show_keys: bool,
    pub ambient_open: bool,
    /// The Settings → "Ambient station settings…" popup.
    pub ambient_settings_open: bool,
    pub ambient_selected: Option<String>,
    pub ambient_stations: Vec<radar_data::ambient::AmbientStation>,
    pub ambient_last_fetch: Option<std::time::Instant>,
    pub ambient_last_attempt: Option<std::time::Instant>,
    pub ambient_error: Option<String>,
    pub ambient_pending: bool,
    pub show_ambient: bool,
    pub ambient_hover: Option<String>,
    pub ambient_hover_at: f64,
    // Curated weather YouTube feed. The window always shows at most the
    // three newest uploads from each channel in `radar_data::youtube::CHANNELS`.
    pub youtube_open: bool,
    pub youtube_videos: Vec<std::sync::Arc<radar_data::YouTubeVideo>>,
    pub youtube_pending: bool,
    pub youtube_fetched_at: Option<std::time::Instant>,
    pub youtube_last_attempt: Option<std::time::Instant>,
    pub youtube_error: Option<String>,
    /// The video open in the in-app full-screen player.
    pub youtube_player: Option<YouTubePlayer>,
    /// The embedded player (or Android WebView) failed to open.
    pub youtube_player_error: Option<String>,
    /// Station currently hovered on the map, and when that hover began (for
    /// the one-second tooltip delay).
    pub synoptic_hover: Option<String>,
    pub synoptic_hover_at: f64,
    /// Radar site under the map pointer. Its name is shown only while hovered.
    pub radar_site_hover: Option<String>,
    /// Radar site whose name was pinned by a tap/click, and when it expires.
    pub radar_site_label: Option<(String, f64)>,
    /// When the forecast/observation currently on screen was fetched, for the
    /// auto-refresh cadence.
    pub forecast_fetched_at: Option<std::time::Instant>,
    /// Last time a surface observation actually landed (the forecast stamp
    /// only marks the first response of a pair). The AI uses this to decide
    /// whether a second question should wait for a refresh.
    pub observation_fetched_at: Option<std::time::Instant>,
    /// Current UV index for the forecast point (Open-Meteo).
    pub uv_index: Option<f32>,
    // Rain/snow totals (NWS observation series around the selected site).
    pub totals_open: bool,
    pub totals: Vec<radar_data::StationTotals>,
    /// Target the loaded totals belong to (lat, lon).
    pub totals_target: Option<(f64, f64)>,
    /// In-flight request: (lat, lon, when sent) — dedupes the 30 s repaint
    /// probe and bounds retries after a failure to once a minute.
    pub totals_requested: Option<(f64, f64, std::time::Instant)>,
    pub totals_fetched_at: Option<std::time::Instant>,
    /// The map overlay: station dot under the pointer (station id) and when.
    pub show_totals: bool,
    pub totals_hover: Option<String>,
    pub totals_hover_at: f64,

    // QPE-vs-gauge verification window.
    pub verification_open: bool,
    pub verification_hours: u16,
    pub verification: Option<std::sync::Arc<radar_data::QpeVerification>>,
    pub verification_pending: bool,
    pub verification_requested: Option<(f64, f64, u16)>,
    pub verification_fetched_at: Option<std::time::Instant>,
    pub verification_error: Option<String>,

    // Sounding window.
    pub sounding_open: bool,
    pub sounding_pick_mode: bool,
    pub sounding_reopen_after_pick: bool,
    pub sounding_point: Option<(f64, f64)>,
    pub sounding_point_gps: bool,
    pub sounding_site: String,
    pub sounding_requested: Option<(f64, f64)>,
    pub sounding_fetched_at: Option<std::time::Instant>,
    pub sounding: Option<radar_core::sounding::Sounding>,
    pub sounding_error: Option<String>,
    /// Which profile the sounding window shows: Open-Meteo, RAP or an
    /// observed RAOB.
    pub sounding_kind: SoundingKind,
    pub rap_sounding: Option<radar_core::sounding::Sounding>,
    pub rap_sounding_requested: Option<(f64, f64)>,
    pub rap_sounding_fetched_at: Option<std::time::Instant>,
    pub rap_sounding_error: Option<String>,
    pub observed_sounding: Option<radar_core::sounding::Sounding>,
    pub observed_sounding_station: Option<String>,
    pub observed_sounding_requested: Option<(f64, f64)>,
    pub observed_sounding_fetched_at: Option<std::time::Instant>,
    pub observed_sounding_error: Option<String>,

    // Phase 2 analysis: VAD, rotation signatures, hail cores.
    pub vad_open: bool,
    pub show_rotation: bool,
    pub show_hail_cores: bool,
    /// Display-level reflectivity QC / calibration.
    pub qc_clutter: bool,
    pub qc_attenuation: bool,
    pub qc_bias_db: f32,
    pub qc_blockage: bool,
    pub qc_terrain: Option<std::sync::Arc<radar_core::terrain::TerrainGrid>>,
    pub qc_terrain_pending: bool,
    pub qc_terrain_error: Option<String>,
    pub qc_terrain_site: String,

    // Phase 5: HRRR point forecast / time-height.
    pub hrrr_open: bool,
    pub model_compare_open: bool,
    pub model_compare_hrrr_hour: usize,
    pub model_compare_include_observed: bool,
    pub hrrr: Option<radar_data::SoundingSeries>,
    pub hrrr_requested: Option<(f64, f64)>,
    pub hrrr_fetched_at: Option<std::time::Instant>,
    pub hrrr_error: Option<String>,
    pub hrrr_hour: usize,
    /// 0 = temperature, 1 = RH, 2 = wind speed.
    pub hrrr_field: u8,

    // GEFS ensemble plume.
    pub ensemble_open: bool,
    pub ensemble_field: radar_data::EnsembleField,
    pub ensemble: Option<std::sync::Arc<radar_data::EnsembleSeries>>,
    pub ensemble_pending: bool,
    pub ensemble_requested: Option<(f64, f64, radar_data::EnsembleField)>,
    pub ensemble_fetched_at: Option<std::time::Instant>,
    pub ensemble_error: Option<String>,

    // HRRR 500 mb mid-level wind overlay.
    pub midlevel_open: bool,
    pub show_midlevel: bool,
    pub midlevel: Option<std::sync::Arc<radar_data::MidLevelRun>>,
    pub midlevel_pending: bool,
    pub midlevel_requested_at: Option<std::time::Instant>,
    pub midlevel_error: Option<String>,
    pub midlevel_opacity: f32,
    pub midlevel_frame: usize,
    pub midlevel_playing: bool,
    pub midlevel_last_step: f64,
    /// Cached grid-space contour segments for the displayed frame.
    pub midlevel_contours: Option<(usize, Vec<(i16, Vec<[(f32, f32); 2]>)>)>,

    // 3D volume pane — split view beside the 2D map.
    /// Whether the 3D pane is shown beside the map. `STORMSCOPE_3D_OPEN=1`
    /// in the environment opens it at launch (scripted screenshots).
    pub view3d_open: bool,
    /// Which pane fills the central area (`None` = side-by-side split).
    pub pane_max: PaneMax,
    /// Fraction of the central width the map keeps while split.
    pub pane_split: f32,
    /// Orbit camera for the 3D pane. `view3d_dist_km < 1` means "auto-fit".
    pub view3d_yaw: f32,
    pub view3d_pitch: f32,
    pub view3d_dist_km: f32,
    /// Orbit center offset from the site (km, ENU) — moved by panning the
    /// 3D pane (right/middle drag); "Fit" recenters it.
    pub view3d_target_x_km: f32,
    pub view3d_target_y_km: f32,
    pub view3d_target_z_km: f32,
    /// Vertical exaggeration of the volume (height multiplier).
    pub view3d_ve: f32,
    /// Opacity of the volume surfaces.
    pub view3d_alpha: f32,
    /// Echo display threshold, in the current moment's units.
    pub view3d_threshold: f32,
    /// Product shown in the 3D pane, independent of the 2D map's selection.
    pub view3d_moment: Moment,
    /// Mesh density of the 3D pane.
    pub view3d_detail: radar_render::MeshDetail,
    /// Elevation cuts to include, degrees; `None` = unbounded. The 3D
    /// "tilt" control — all cuts render at once unless narrowed.
    pub view3d_tilt_lo: Option<f32>,
    pub view3d_tilt_hi: Option<f32>,
    /// Altitude slab shown, feet (0 = ground, 65k = no ceiling). The shader
    /// discards fragments outside, so moving these never rebuilds geometry.
    pub view3d_alt_lo_ft: f32,
    pub view3d_alt_hi_ft: f32,
    /// Cross-section curtain: whether it is drawn, and the azimuth it cuts
    /// along (degrees clockwise from north).
    pub view3d_section: bool,
    pub view3d_section_az: f32,
    /// Isosurface shells to draw, in dBZ (30 / 50 / 65); only meaningful for
    /// reflectivity-like products.
    pub view3d_iso: [bool; 3],
    /// What the three shell checkboxes mean: convective 30/50/65 dBZ, or the
    /// winter set (snow tops out near 20-25 dBZ, so 30/50/65 draws almost
    /// nothing).
    pub view3d_shell_preset: ShellPreset,
    /// The hover data probe (first + strongest echo under the cursor).
    pub view3d_probe: bool,
    /// The 2D map's hover probe: the value of the displayed product at the
    /// pointer, with its beam height and distance from the radar.
    pub map_probe: bool,
    /// Android-only touch crosshair for reading dBZ without a finger tooltip.
    pub dbz_crosshair: bool,
    pub dbz_crosshair_pos: Option<(f64, f64)>,
    /// Draw the 0 °C level overlay: isohypses of the melting-layer product
    /// (the CC bright band) every 2 kft. Off by default; one tap in the
    /// layers menu when the rain/snow line matters.
    pub show_melting_layer: bool,
    /// Draw the MRMS multi-radar composite under the radar layer.
    pub show_mrms: bool,
    /// Wash strength of the MRMS layer (1 = the table's own colors).
    pub mrms_opacity: f32,
    /// The newest mosaics (CONUS-wide first, the radar window last) and when
    /// they were received (refresh policy).
    pub mrms: Option<(
        Vec<std::sync::Arc<radar_data::mrms::Mosaic>>,
        std::time::Instant,
    )>,
    /// When the in-flight MRMS fetch was requested (rate limit + retry).
    pub mrms_requested_at: Option<std::time::Instant>,
    /// MRMS QPE accumulation layer.
    pub show_qpe: bool,
    pub qpe_opacity: f32,
    pub qpe_product: radar_data::mrms::MrmsProduct,
    pub qpe: Option<(
        Vec<std::sync::Arc<radar_data::mrms::Mosaic>>,
        std::time::Instant,
    )>,
    pub qpe_requested_at: Option<std::time::Instant>,
    /// HRRR 2D model field overlay.
    pub show_model_field: bool,
    pub model_field_model: radar_data::FieldModel,
    pub model_field_kind: radar_data::HrrrFieldKind,
    pub model_field_hour: u16,
    pub model_field_opacity: f32,
    pub model_field: Option<(std::sync::Arc<radar_data::HrrrField>, std::time::Instant)>,
    pub model_field_requested_at: Option<std::time::Instant>,
    /// Draw GOES GLM lightning flashes (official NOAA), last 20 minutes.
    pub show_lightning: bool,
    /// Aggregate GLM flashes into a density field instead of individual
    /// strikes.
    pub lightning_density: bool,
    pub lightning: Vec<radar_data::glm::GlmStrike>,
    pub lightning_pending: bool,
    pub lightning_requested_at: Option<std::time::Instant>,
    pub lightning_last_key: Option<String>,
    pub lightning_satellite: Option<String>,
    /// Per-minute flash counts for the last 60 minutes (minute start UTC).
    pub lightning_bins: std::collections::VecDeque<(chrono::DateTime<chrono::Utc>, usize)>,
    /// Draw the GOES satellite overlay (NASA GIBS) under the radar.
    pub show_goes: bool,
    /// Wash strength of the satellite layer.
    pub goes_opacity: f32,
    /// Which satellite product: clean infrared or GeoColor.
    pub goes_layer: radar_data::goes::GoesLayer,
    /// The latest frames (CONUS-wide first, the radar window last) and when
    /// they were received.
    pub goes: Option<(
        Vec<std::sync::Arc<radar_data::goes::GoesImage>>,
        std::time::Instant,
    )>,
    /// The (layer, satellite) request in flight, and when it was sent.
    pub goes_pending: Option<(radar_data::goes::GoesLayer, bool)>,
    pub goes_requested_at: Option<std::time::Instant>,
    /// Official Level III N0Q composite (Iowa Environmental Mesonet WMS).
    pub show_level3: bool,
    pub level3_opacity: f32,
    pub level3: Option<(
        std::sync::Arc<radar_data::level3::Level3Image>,
        std::time::Instant,
    )>,
    pub level3_pending: bool,
    pub level3_requested_at: Option<std::time::Instant>,
    pub level3_site: String,
    pub level3_error: Option<String>,
    /// Draw the HRRR FutureCast layer: simulated composite reflectivity for
    /// the next hours. This is a model forecast, not observed radar.
    pub show_futurecast: bool,
    pub futurecast_opacity: f32,
    pub futurecast: Option<FuturecastState>,
    pub futurecast_pending: bool,
    pub futurecast_requested_at: Option<std::time::Instant>,
    /// Site whose box the in-flight/loaded run belongs to; a change means
    /// the old request must not be allowed to repaint the new radar.
    pub futurecast_site: String,
    /// True = the 48-hour extended HRRR cycle; false = latest 18-hour run.
    pub futurecast_extended: bool,
    /// Colour FutureCast by HRRR's categorical precipitation type (snow
    /// blue, ice purple, freezing rain magenta) instead of pure reflectivity.
    pub futurecast_precip_type: bool,
    /// Auto-loop through the forecast frames while the layer is active.
    pub futurecast_playing: bool,
    /// Last frame advance time (egui's input time, seconds).
    pub futurecast_last_step: f64,
    /// NWS warning polygons draped on the 3D ground. Its own switch and its
    /// own wash strength, so the 3D scene can keep the warnings even when the
    /// 2D map's alert layer is off (and vice versa). The fill reads like the
    /// map's slider: 0 = outlines only, 1 = the shipped wash.
    pub view3d_alerts: bool,
    pub view3d_alerts_fill: f32,
    /// Height the warning polygons are extruded to (k ft above the ground):
    /// the polygons wrap the storm instead of lying flat on it. 0 = flat.
    pub view3d_alerts_top_kft: f32,
    /// Storm-relative motion the SRM product subtracts: direction storms
    /// move *toward* (degrees clockwise from north) and speed in knots.
    pub srm_dir_deg: f32,
    pub srm_speed_kt: f32,
    /// SRM display volume, keyed by (frame, motion): derived on the data
    /// thread and swapped in whole, because it is motion-dependent and
    /// therefore cannot ride along at decode like VIL/TOPS/MEHS do.
    pub srm_cache: Option<(u64, Arc<Volume>)>,
    /// Key of the SRM derivation in flight (one at a time; the newest
    /// request is sent when it lands).
    pub srm_pending: Option<u64>,
    /// Key of the SRM volume currently displayed (telemetry/debug).
    pub srm_shown_key: Option<u64>,
    /// Derived storm tracks overlay (cell motion arrows + nowcast lines).
    pub show_tracks: bool,
    /// County (and therefore state) outlines, painted under the radar return
    /// so echoes stay crisp but the basemap keeps its geographic context.
    pub show_county_borders: bool,
    /// Storm-history window and the cached multi-scan trajectories.
    pub storm_trends_open: bool,
    pub storm_trends: Option<Vec<radar_render::StormHistory>>,
    pub storm_trends_pending: bool,
    pub storm_trends_requested: Option<u64>,
    pub storm_trends_key: Option<u64>,
    pub storm_trends_error: Option<String>,
    pub storm_trends_selected: usize,

    // SPC convective outlook overlay. The map draws every product loaded for
    // the selected day (categorical + tornado/wind/hail probabilities);
    // `outlook` is the selected one used by the legend and discussion popup.
    pub outlook: Option<radar_core::outlooks::Outlook>,
    pub outlooks: Vec<radar_core::outlooks::Outlook>,
    pub show_outlook: bool,
    pub outlook_day: u8,
    /// Which outlook product the legend/discussion follows.
    pub outlook_type: radar_core::outlooks::OutlookType,
    /// Draw all four products together (the selector's ALL, the default).
    pub outlook_all_types: bool,
    /// Fill opacity of the outlook polygons (0..=1).
    pub outlook_opacity: f32,
    /// Open state of the SPC discussion popup, which risk area was clicked
    /// (its `DN`), and the fetched discussion text per day.
    pub outlook_detail_open: bool,
    pub outlook_detail_dn: Option<u16>,
    pub outlook_discussion: Option<(u8, String)>,
    /// Day whose discussion is already requested (dedupes sends).
    pub outlook_discussion_requested: Option<u8>,

    // WPC Winter Storm Severity Index (WSSI) winter outlook. Separate from
    // the convective products: impact-based snow/ice guidance, updated every
    // two hours by WPC.
    pub show_wpc: bool,
    pub synced_show_wpc: bool,
    pub wpc_layers: Vec<radar_core::wssi::WssiLayer>,
    /// Draw every WSSI component for the selected period. Android starts with
    /// only the Overall Impact summary when the layer is enabled; desktop
    /// starts with all five components. The layer itself now starts off.
    pub wpc_all_components: bool,
    pub synced_wpc_all_components: bool,
    pub wpc_component: radar_core::wssi::WssiComponent,
    pub synced_wpc_component: radar_core::wssi::WssiComponent,
    pub wpc_period: radar_core::wssi::WssiPeriod,
    pub synced_wpc_period: radar_core::wssi::WssiPeriod,
    /// Fill opacity of the WSSI polygons (0..=1).
    pub wpc_opacity: f32,
    pub synced_wpc_opacity: f32,
    pub wpc_pending: bool,
    /// WSSI feature under the pointer: (layer index, feature index). The
    /// impact outlines are the clickable/hoverable target, not the fills.
    pub wpc_hover: Option<(usize, usize)>,
    pub wpc_hover_at: f64,
    /// WSSI feature whose detail popup is open.
    pub wpc_detail: Option<(usize, usize)>,

    // WPC Probabilistic Winter Precipitation Forecasts (PWPF): the amount /
    // probability complement to WSSI's impact index.
    pub show_pwpf: bool,
    pub synced_show_pwpf: bool,
    pub pwpf_product: radar_core::pwpf::PwpfProduct,
    pub synced_pwpf_product: radar_core::pwpf::PwpfProduct,
    pub pwpf_day: radar_core::pwpf::PwpfDay,
    pub synced_pwpf_day: radar_core::pwpf::PwpfDay,
    pub pwpf_layer: Option<radar_core::pwpf::PwpfLayer>,
    pub pwpf_pending: bool,
    pub pwpf_opacity: f32,
    pub synced_pwpf_opacity: f32,
    /// PWPF band or ice raster under the pointer; the tooltip resolves the
    /// exact band. `Feature` indexes the vector band list.
    pub pwpf_hover: Option<PwpfHit>,
    pub pwpf_hover_at: f64,
    /// PWPF area whose detail popup is open.
    pub pwpf_detail: Option<PwpfHit>,
    /// Raster ice overlays are decoded once and turned into a texture lazily.
    pub pwpf_image: Option<std::sync::Arc<egui::ColorImage>>,
    pub pwpf_tex: Option<egui::TextureHandle>,

    // Status surfaced in the status bar (filled by the coordinator).
    pub status_text: String,
    /// Archive window position (from `DataMsg::ArchiveInfo`): `total` scans in
    /// the day, `[archive_start, archive_start+archive_len)` loaded.
    pub archive_total: usize,
    pub archive_start: usize,
    pub archive_len: usize,
    /// On-disk cache sizes in bytes (from `DataMsg::CacheInfo`, refreshed
    /// about once a second by the coordinator) — shown in the Settings menu.
    /// `None` until first reported.
    pub cache_radar_bytes: Option<u64>,
    pub cache_tile_bytes: Option<u64>,

    // Cached radar volumes for the selected site (the timeline's disk strip).
    pub cached_scans: Vec<CachedScan>,
    pub cached_scans_site: String,
    pub cached_scans_at: Option<std::time::Instant>,
    /// Cached days for the selected site, shown by the Downloaded browser.
    pub cached_days: Vec<CachedDay>,
    pub cached_days_site: String,
    pub cached_days_at: Option<std::time::Instant>,
    pub downloads_open: bool,
    /// Day awaiting a second click before its cached scans are deleted.
    pub downloads_confirm: Option<chrono::NaiveDate>,

    // User-placed map markers.
    pub markers: Vec<MapMarker>,
    /// Last marker list mirrored from pane 1 into a secondary pane, so
    /// edits/additions made in a secondary pane propagate back to pane 1.
    pub synced_markers: Vec<MapMarker>,
    /// Index of a marker whose label popup is open, if any.
    pub pending_marker: Option<usize>,
    /// Draft text for the open label popup. MUST persist across frames —
    /// egui's TextEdit is immediate-mode: cloning the stored label each frame
    /// would erase every keystroke on the next repaint.
    pub pending_marker_label: String,
    /// A new pin was just dropped, so the name popup should take text focus
    /// (once). Requesting it every frame makes the Android IME flicker.
    pub marker_focus_pending: bool,
    /// Chrome-free fullscreen: only the radar map is drawn (no status bar,
    /// timeline, chips, badges or windows). Toggled by a long press.
    pub fullscreen: bool,
    /// Long-press edge tracking: one fullscreen toggle per press, re-armed on
    /// release (kept across frames).
    pub fullscreen_press_handled: bool,
    /// Any text field had focus this frame. On Android this also means the
    /// IME bridge mirrors `text_focus_text` into Gboard's editor.
    pub text_focus: bool,
    /// Android: the focused field's current value, mirrored every frame so
    /// the IME bridge can seed Gboard's editor state (marker label / AI
    /// composer do this; other fields start Gboard from an empty buffer).
    pub text_focus_text: String,
    /// Android IME bridge: whether a widget held focus last frame.
    pub ime_was_focused: bool,
    /// Android IME bridge: the editor text the IME reported last frame.
    pub ime_last_text: Option<String>,
    /// When true the next map click drops a new marker (the "＋ Place"
    /// toggle; Shift+click works regardless).
    pub add_marker_mode: bool,
    /// Manual UI scale multiplier for buttons/chips and the bottom timeline
    /// bar, on top of the automatic HiDPI scale (persisted in site.json).
    pub ui_scale: f32,
    /// Keep the controls sidebar open instead of auto-hiding it.
    /// Unpinned (default) the sidebar slides away and reappears when the
    /// pointer touches the left edge.
    pub sidebar_pinned: bool,
    /// Set by the sidebar's Close button on touch: suppress the hover/wide-zone
    /// reopen until the finger leaves the panel (otherwise the tap that closes
    /// it also counts as a pointer still inside the panel).
    pub sidebar_dismissed: bool,

    // Measure tool (RadarScope-style distance line + blue bubble).
    /// When true, map drags draw a measurement instead of panning.
    pub measure_mode: bool,
    /// Endpoints as (lon, lat). `b` fills in on the first drag/click.
    pub measure_a: Option<(f64, f64)>,
    pub measure_b: Option<(f64, f64)>,
    /// What a drag in progress is moving (endpoint or the bubble itself).
    pub measure_drag: Option<MeasureDrag>,
    /// Bubble offset in screen px from the A–B midpoint (`None` = default
    /// perch above the line). Set by dragging the bubble.
    pub measure_label_offset: Option<(f32, f32)>,
    /// Bubble tapped open: shows km + bearing under the miles readout.
    pub measure_expanded: bool,
    /// Last frame's bubble rect (screen coords) for hit-testing drags and
    /// expand taps. Rewritten every frame the bubble draws.
    pub measure_bubble_rect: Option<egui::Rect>,

    // AI meteorologist. Optional and off until configured: the report window
    // sends one compact JSON snapshot to an OpenAI-compatible endpoint (default
    // OpenCode Go, `deepseek-v4.1-flash`) and shows the model's short brief.
    pub ai_open: bool,
    /// Shrink the report to a small bar so the map the model moved stays visible.
    pub ai_compact: bool,
    /// Which tab the report window is showing.
    pub ai_tab: AiTab,
    /// Automatic scan-by-scan analysis (Live AI Tracking).
    pub live_ai_enabled: bool,
    /// Speak a short alert when a new storm crosses an arrival threshold.
    pub live_ai_speak: bool,
    /// The user has seen and accepted the live-tracking privacy/cost notice.
    pub live_ai_consent: bool,
    /// The consent modal is open (first enable only).
    pub live_ai_consent_open: bool,
    /// The Settings → "AI meteorologist…" popup (endpoint/model/key).
    pub ai_settings_open: bool,
    pub ai_base_url: String,
    pub ai_model: String,
    pub ai_api_key: String,
    /// Reveal the key field instead of drawing dots.
    pub ai_show_key: bool,
    /// Persist the key in `ai.json` (0600). Off by default.
    pub ai_remember_key: bool,
    /// A request is in flight (one at a time).
    pub ai_pending: bool,
    pub ai_error: Option<String>,
    pub ai_report: Option<String>,
    /// The spotter's question the current answer belongs to (`None` = the
    /// automatic marker brief).
    pub ai_last_question: Option<String>,
    /// Draft of the "Ask the meteorologist" box (persists across frames).
    pub ai_question: String,
    /// The whole conversation shown in the window (kept for the session).
    pub ai_messages: Vec<AiChatMessage>,
    /// The AI window is size-managed by the app (egui's own vertical resize
    /// subtracts the title bar on the first drag frame, which made the bottom
    /// jump). `ai_resize_drag` = (mask, start pointer, start size).
    pub ai_window_size: egui::Vec2,
    pub ai_resize_drag: Option<(u8, egui::Pos2, egui::Vec2)>,

    /// The question the current request chain is answering (survives the
    /// LOOK round-trip).
    pub ai_question_ctx: Option<String>,
    /// 0 = no look yet; 1 = the follow-up snapshot after a LOOK request.
    pub ai_look_depth: u8,
    /// Places the model asked to sample before answering ("Wichita").
    pub ai_looking_at: Option<String>,
    /// A LOOK waiting for the nearest radar's volume: (label, lat, lon, radius).
    pub ai_pending_look: Option<Vec<(String, f64, f64, f64)>>,
    /// Site being loaded for that look, and when the switch began.
    pub ai_pending_site: Option<String>,
    pub ai_pending_site_at: Option<std::time::Instant>,
    /// Volumes received from that site since the switch (two are needed for
    /// scan-to-scan motion).
    pub ai_pending_site_volumes: u8,
    /// 0 = no data fetch yet; 1 = the follow-up after a DATA request.
    pub ai_data_depth: u8,
    /// Layers/data the current DATA round is waiting for.
    pub ai_pending_data: Vec<String>,
    pub ai_pending_data_at: Option<std::time::Instant>,
    /// The last LOOK areas, so a DATA re-ask keeps its `requested_samples`.
    pub ai_last_look: Vec<(String, f64, f64, f64)>,
    /// What the current report was built from ("KTWX 12:04Z · 3 markers").
    pub ai_snapshot: Option<String>,
    pub ai_generated_at: Option<std::time::Instant>,
    pub ai_test_pending: bool,
    pub ai_test_status: Option<String>,
    /// Android self-update: latest release, modal state and transfer status.
    pub update_available: Option<radar_data::update::UpdateInfo>,
    pub update_dialog_open: bool,
    pub update_check_pending: bool,
    pub update_download_pending: bool,
    pub update_downloaded: Option<std::path::PathBuf>,
    pub update_status: Option<String>,
    pub update_checked_at: Option<std::time::Instant>,
    /// What the model changed on the map ("VEL · 3D split · slice 90°"), if the
    /// last answer carried a `MAP:` directive.
    pub ai_actions: Option<String>,
    /// The view from before that manoeuvre, restored automatically after an
    /// hour (there is no manual Restore button any more).
    pub ai_view_before: Option<AiViewSaved>,
    /// When an AI map manoeuvre should be undone automatically (60 minutes).
    pub ai_view_restore_at: Option<std::time::Instant>,
    /// Marks the model placed on the 2D and 3D maps (a suspected tornado, a
    /// hail core, an updraft top…). Replaced by each answer that marks.
    pub ai_annotations: Vec<AiAnnotation>,

    // Gemini Live voice conversation (Android): a native speech-to-speech
    // session carries the same full weather snapshot the typed AI gets.
    /// Gemini Live API key (Google AI Studio), separate from the text key.
    pub gemini_api_key: String,
    /// Reveal the Gemini key field instead of drawing dots.
    pub gemini_show_key: bool,
    /// Persist the Gemini key in `ai.json` (0600).
    pub gemini_remember_key: bool,
    /// Live model name (`gemini-3.8-live-extended-thinking` by default).
    pub gemini_model: String,
    /// Prebuilt voice name (Aoede, Kore, Puck, …).
    pub gemini_voice: String,

    /// A Gemini Live conversation is running (tap Talk / End).
    pub voice_convo: bool,
    /// The session is set up and the microphone is streaming.
    pub voice_listening: bool,
    /// Live transcript while the user talks.
    pub voice_partial: String,
    /// Model audio is playing.
    pub voice_speaking: bool,
    /// What the voice footer shows ("Connecting…", "Listening…", an error).
    pub voice_status: Option<String>,
    /// Input level 0..1 for the little equalizer.
    pub voice_level: f32,
    /// Last time the Java audio bridge was polled (throttles the JNI call).
    pub voice_polled_at: Option<std::time::Instant>,
    /// Current turn's user transcript, pushed to the chat on turn complete.
    pub voice_user_text: String,
    /// Current turn's spoken reply transcript, pushed on turn complete.
    pub voice_reply_text: String,
    /// Last time either side said anything; a listening session with no
    /// activity for 60 seconds ends so the mic and Live session do not stay
    /// open indefinitely.
    pub voice_last_activity: Option<std::time::Instant>,
    /// Talk was tapped and the fresh forecast/observation fetch is in flight.
    pub voice_pending_start: bool,
    /// When that fetch began (used for the fallback timeout).
    pub voice_pending_at: Option<std::time::Instant>,
    /// A rain/snow totals fetch is part of the pre-session wait.
    pub voice_totals_wanted: bool,

    /// Playhead advance accumulator for LoopState::Playing.
    _acc: f32,
}

impl Default for AppState {
    fn default() -> Self {
        // Scripted screenshots: `STORMSCOPE_LAYERS=mrms,goes` opens the data
        // overlays at launch, the same spirit as `STORMSCOPE_3D_OPEN`.
        let layers = std::env::var("STORMSCOPE_LAYERS").unwrap_or_default();
        // Phones are small: default the national outlook layers to the
        // headline hazard only. Every product stays one tap away in Map
        // Controls; desktop keeps the full default set.
        let small_screen = cfg!(target_os = "android");
        // AI endpoint: the Settings popup's saved values, seeded by the
        // environment. The base URL and model default to OpenCode Go
        // (`deepseek-v4.1-flash`); the key is left for the user to paste.
        let ai = load_ai_prefs();
        let synoptic = load_synoptic_prefs();
        let ambient = load_ambient_prefs();
        let ai_base_url = std::env::var("STORMSCOPE_AI_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or(ai.base_url.clone())
            .unwrap_or_else(|| radar_data::ai::OPENCODE_GO_BASE.to_string());
        let ai_model = std::env::var("STORMSCOPE_AI_MODEL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or(ai.model.clone())
            .unwrap_or_else(|| radar_data::ai::OPENCODE_GO_MODEL.to_string());
        let provider_key_env = if ai_base_url.to_ascii_lowercase().contains("anthropic.com") {
            "ANTHROPIC_API_KEY"
        } else {
            radar_data::ai::OPENCODE_GO_KEY_ENV
        };
        let ai_api_key = std::env::var(provider_key_env)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("STORMSCOPE_AI_KEY")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .or(ai.api_key.clone())
            .unwrap_or_default();
        let gemini_api_key = std::env::var("GEMINI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or(ai.gemini_api_key.clone())
            .unwrap_or_default();
        let gemini_model = std::env::var("STORMSCOPE_GEMINI_MODEL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            // The old saved default predates the extended-thinking model; treat
            // it as "not chosen" so existing configs pick up the new default.
            .or_else(|| {
                ai.gemini_model
                    .clone()
                    .filter(|model| model.trim() != "gemini-3.8-live")
            })
            .unwrap_or_else(|| "gemini-3.8-live-extended-thinking".to_string());
        let gemini_voice = ai
            .gemini_voice
            .clone()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "Aoede".to_string());
        let voice = load_voice_alert_prefs();
        let site_prefs = load_site_prefs();
        let saved_default = site_prefs
            .default_site
            .clone()
            .filter(|id| radar_core::sites::site(id).is_some());
        let site = saved_default
            .as_deref()
            .and_then(radar_core::sites::site)
            .or_else(|| radar_core::sites::site(radar_core::DEFAULT_SITE))
            .unwrap_or_else(|| radar_core::sites::SITES.first().expect("site catalog"));
        let saved_product = site_prefs
            .panes
            .first()
            .and_then(|pane| pane.product.as_deref())
            .and_then(moment_from_label)
            .unwrap_or(Moment::Reflectivity);
        let saved_radar_sweep_animation = site_prefs.radar_sweep_animation.unwrap_or(true);
        let saved_ui_scale = sanitize_ui_scale(site_prefs.ui_scale.unwrap_or(1.0));
        let saved_pane_count = site_prefs.pane_count.clamp(1, max_radar_panes());
        let mut secondary_radar_panes: Vec<RadarPane> =
            (0..3).map(|_| RadarPane::default()).collect();
        for (slot, pane_prefs) in site_prefs.panes.iter().skip(1).take(3).enumerate() {
            let Some(site_id) = pane_prefs
                .site
                .as_deref()
                .filter(|id| radar_core::sites::site(id).is_some())
            else {
                continue;
            };
            let pane = &mut secondary_radar_panes[slot];
            pane.site_id = site_id.to_string();
            pane.product = pane_prefs.product.as_deref().and_then(moment_from_label);
            pane.view = view_for_site(site_id);
        }
        Self {
            mode: Mode::Live,
            archive_date: chrono::Utc::now()
                .with_timezone(crate::timefmt::central())
                .date_naive(),
            archive_popup_open: false,
            product_help_open: false,
            archive_crawl: None,
            archive_warnings: Vec::new(),
            archive_warning_view: Vec::new(),
            archive_warnings_date: None,
            archive_warnings_requested: None,
            archive_jump: None,
            load_progress: None,
            window_requested_at: None,
            resume_catchup: None,
            startup_radar_visible: false,
            site_mismatch_logged: None,
            archive_detail: None,
            archive_texts: std::collections::HashMap::new(),
            archive_text_requested: std::collections::HashSet::new(),
            archive_hover: None,
            archive_hover_at: 0.0,
            archive_focus: None,
            map_controls_open: std::env::var_os("STORMSCOPE_MAP_CONTROLS").is_some(),
            map_controls_tab: MapControlsTab::Display,
            view3d_controls_open: false,
            archive_minute: {
                use chrono::Timelike;
                let now = chrono::Utc::now().with_timezone(crate::timefmt::central());
                now.hour() * 60 + now.minute()
            },
            loop_state: LoopState::Paused,
            radar_sweep_animation: saved_radar_sweep_animation,
            persist_product_override: None,
            resume_loop_after_drag: false,
            timeline_scrubbing: false,
            timeline_scrub_last_touch: None,
            timeline_scrub_pointer_down: false,
            confirm_last_two_hours: false,
            fps: if cfg!(target_os = "android") {
                4.0
            } else {
                8.0
            },
            site_id: site.id.to_string(),
            default_site: saved_default,
            moment: saved_product,
            tilt_deg: 0.5,
            opacity: 1.0,
            // Suppresses the clear-air clutter/haze that reads as a green
            // Snow lives at 10-25 dBZ: a 30 dBZ floor (the convective
            // setting) hid everything but the heaviest winter cores, so the
            // default sits at 10. Raise it from the map's Controls window
            // when summer clutter needs thinning.
            min_dbz: 20.0,
            view: MapView {
                center_lat: site.latitude,
                center_lon: site.longitude,
                zoom: 7.5,
                width_px: 1280.0,
                height_px: 800.0,
            },
            radar_panes: saved_pane_count,
            maximized_pane: None,
            secondary_radar_panes,
            futurecast_pane_restore: None,
            ring: VecDeque::with_capacity(RING_CAPACITY),
            playhead: 0,
            ring_bytes: 0,
            ring_budget_bytes: RING_BUDGET_BYTES,
            alerts: Vec::new(),
            alerts_slow: Vec::new(),
            alerts_fast: Vec::new(),
            all_alerts: Vec::new(),
            show_alerts: true,
            show_watches: true,
            synced_show_watches: true,
            watch_fill: 0.05,
            alerts_popup_open: false,
            alerts_tab: AlertsTab::Station,
            alerts_filter: String::new(),
            voice_alerts: voice.enabled,
            voice_tornado: voice.tornado,
            voice_severe_thunderstorm: voice.severe_thunderstorm,
            voice_watches: voice.watches,
            voice_other_warnings: voice.other_warnings,
            voice_model: voice.model,
            storm_watch_enabled: false,
            storm_watch_polled_at: f64::NEG_INFINITY,
            alerts_hover: None,
            alerts_map_stack: Vec::new(),
            alerts_fill: 0.20,
            outlook_hover: None,
            outlook_hover_ty: None,
            outlook_label_hits: Vec::new(),
            outlook_hover_at: 0.0,
            alerts_map_hover_at: 0.0,
            alerts_focus: None,
            alerts_focus_at: 0.0,
            alert_detail: None,
            forecast: None,
            observation: None,
            lsrs: Vec::new(),
            show_lsrs: true,
            lsr_hover: None,
            lsr_hover_at: 0.0,
            lsr_detail: None,
            mcds: Vec::new(),
            show_mcds: true,
            mcd_fill: 0.05,
            mcd_hover: None,
            mcd_hover_at: 0.0,
            mcd_detail: None,
            forecast_open: false,
            forecast_videos_tab: false,
            forecast_pick_mode: false,
            forecast_reopen_after_pick: false,
            forecast_point: None,
            forecast_point_gps: false,
            forecast_site: String::new(),
            forecast_requested: None,
            forecast_fetched_at: None,
            observation_fetched_at: None,
            synoptic_token: std::env::var("STORMSCOPE_SYNOPTIC_TOKEN")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or(synoptic.token.clone())
                .unwrap_or_default(),
            synoptic_remember_token: synoptic.remember_token.unwrap_or(synoptic.token.is_some()),
            synoptic_show_token: false,
            synoptic_open: false,
            synoptic_settings_open: false,
            synoptic_selected: None,
            synoptic_stations: Vec::new(),
            synoptic_last_fetch: None,
            synoptic_last_attempt: None,
            synoptic_last_view: None,
            synoptic_error: None,
            synoptic_pending: false,
            show_synoptic: synoptic.show.unwrap_or(false),
            show_metar: false,
            metar_last_fetch: None,
            metar_last_attempt: None,
            metar_error: None,
            metar_pending: false,
            metar_history: None,
            metar_history_requested: None,
            metar_history_pending: false,
            metar_history_error: None,
            ambient_api_key: std::env::var("STORMSCOPE_AMBIENT_API_KEY")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or(ambient.api_key.clone())
                .unwrap_or_default(),
            ambient_app_key: std::env::var("STORMSCOPE_AMBIENT_APP_KEY")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or(ambient.app_key.clone())
                .unwrap_or_default(),
            ambient_remember_keys: ambient.remember_keys.unwrap_or(ambient.api_key.is_some()),
            ambient_show_keys: false,
            ambient_open: false,
            ambient_settings_open: false,
            ambient_selected: None,
            ambient_stations: Vec::new(),
            ambient_last_fetch: None,
            ambient_last_attempt: None,
            ambient_error: None,
            ambient_pending: false,
            show_ambient: ambient.show.unwrap_or(true),
            ambient_hover: None,
            ambient_hover_at: 0.0,
            youtube_open: std::env::var_os("STORMSCOPE_YOUTUBE_OPEN").is_some(),
            youtube_videos: Vec::new(),
            youtube_pending: false,
            youtube_fetched_at: None,
            youtube_last_attempt: None,
            youtube_error: None,
            youtube_player: None,
            youtube_player_error: None,
            synoptic_hover: None,
            synoptic_hover_at: 0.0,
            radar_site_hover: None,
            radar_site_label: None,
            uv_index: None,
            gps_fix: None,
            gps_polled_at: f64::NEG_INFINITY,
            gps_applied: false,
            gps_waiting: false,
            ime_inset_pt: 0.0,
            ime_polled_at: f64::NEG_INFINITY,
            totals_open: false,
            totals: Vec::new(),
            totals_target: None,
            totals_requested: None,
            totals_fetched_at: None,
            show_totals: true,
            totals_hover: None,
            totals_hover_at: 0.0,
            verification_open: false,
            verification_hours: 1,
            verification: None,
            verification_pending: false,
            verification_requested: None,
            verification_fetched_at: None,
            verification_error: None,
            sounding_open: false,
            sounding_pick_mode: false,
            sounding_reopen_after_pick: false,
            sounding_point: None,
            sounding_point_gps: false,
            sounding_site: String::new(),
            sounding_requested: None,
            sounding_fetched_at: None,
            sounding: None,
            sounding_error: None,
            sounding_kind: SoundingKind::Model,
            rap_sounding: None,
            rap_sounding_requested: None,
            rap_sounding_fetched_at: None,
            rap_sounding_error: None,
            observed_sounding: None,
            observed_sounding_station: None,
            observed_sounding_requested: None,
            observed_sounding_fetched_at: None,
            observed_sounding_error: None,
            vad_open: false,
            show_rotation: false,
            show_hail_cores: true,
            qc_clutter: true,
            qc_attenuation: true,
            qc_bias_db: 0.0,
            qc_blockage: false,
            qc_terrain: None,
            qc_terrain_pending: false,
            qc_terrain_error: None,
            qc_terrain_site: String::new(),
            hrrr_open: std::env::var_os("STORMSCOPE_HRRR_OPEN").is_some(),
            model_compare_open: std::env::var_os("STORMSCOPE_MODEL_COMPARE_OPEN").is_some(),
            model_compare_hrrr_hour: 0,
            model_compare_include_observed: false,
            hrrr: None,
            hrrr_requested: None,
            hrrr_fetched_at: None,
            hrrr_error: None,
            hrrr_hour: 0,
            hrrr_field: 2,
            ensemble_open: false,
            ensemble_field: radar_data::EnsembleField::Temperature,
            ensemble: None,
            ensemble_pending: false,
            ensemble_requested: None,
            ensemble_fetched_at: None,
            ensemble_error: None,
            midlevel_open: std::env::var_os("STORMSCOPE_MIDLEVEL_OPEN").is_some(),
            show_midlevel: layers.contains("midlevel"),
            midlevel: None,
            midlevel_pending: false,
            midlevel_requested_at: None,
            midlevel_error: None,
            midlevel_opacity: 0.55,
            midlevel_frame: 0,
            midlevel_playing: true,
            midlevel_last_step: 0.0,
            midlevel_contours: None,
            view3d_open: std::env::var_os("STORMSCOPE_3D_OPEN").is_some(),
            pane_max: if std::env::var_os("STORMSCOPE_3D_OPEN").is_some_and(|v| v == "max") {
                PaneMax::View3d
            } else {
                PaneMax::None
            },
            pane_split: 0.5,
            view3d_yaw: 0.0,
            view3d_pitch: 38.0,
            view3d_dist_km: 0.0,
            view3d_target_x_km: 0.0,
            view3d_target_y_km: 0.0,
            view3d_target_z_km: 0.0,
            // Real storms are ~13-15 km tall over a 300 km-wide scan. A
            // gentle default (×6) keeps the ground scale near the 2D map's
            // while still lifting the structure; the slider goes to ×20 for
            // when the vertical is the story.
            view3d_ve: 6.0,
            view3d_alpha: 1.0,
            view3d_threshold: 5.0,
            view3d_moment: Moment::Reflectivity,
            view3d_detail: radar_render::MeshDetail::Fine,
            view3d_tilt_lo: None,
            view3d_tilt_hi: None,
            view3d_alt_lo_ft: 0.0,
            view3d_alt_hi_ft: 65_000.0,
            view3d_section: false,
            view3d_section_az: 90.0,
            view3d_iso: [false, false, false],
            view3d_shell_preset: ShellPreset::Convective,
            view3d_probe: true,
            map_probe: true,
            dbz_crosshair: false,
            dbz_crosshair_pos: None,
            show_melting_layer: false,
            show_mrms: layers.contains("mrms"),
            mrms_opacity: 0.55,
            mrms: None,
            mrms_requested_at: None,
            show_qpe: layers.contains("qpe"),
            qpe_opacity: 0.60,
            qpe_product: radar_data::mrms::MrmsProduct::MultiSensorQpe01h,
            qpe: None,
            qpe_requested_at: None,
            show_model_field: layers.contains("field"),
            model_field_model: radar_data::FieldModel::Hrrr,
            model_field_kind: radar_data::HrrrFieldKind::Cape,
            model_field_hour: 1,
            model_field_opacity: 0.55,
            model_field: None,
            model_field_requested_at: None,
            // Lightning is on by default; STORMSCOPE_LAYERS still acts as an
            // explicit layer whitelist when set.
            show_lightning: layers.is_empty() || layers.contains("lightning"),
            lightning_density: false,
            lightning: Vec::new(),
            lightning_pending: false,
            lightning_requested_at: None,
            lightning_last_key: None,
            lightning_satellite: None,
            lightning_bins: std::collections::VecDeque::new(),
            show_goes: layers.contains("goes"),
            goes_opacity: 0.55,
            goes_layer: radar_data::goes::GoesLayer::Infrared,
            goes: None,
            goes_pending: None,
            goes_requested_at: None,
            show_level3: layers.contains("level3"),
            level3_opacity: 0.55,
            level3: None,
            level3_pending: false,
            level3_requested_at: None,
            level3_site: String::new(),
            level3_error: None,
            show_futurecast: layers.contains("futurecast"),
            futurecast_opacity: 0.8,
            futurecast: None,
            futurecast_pending: false,
            futurecast_requested_at: None,
            futurecast_site: String::new(),
            futurecast_extended: std::env::var_os("STORMSCOPE_FUTURECAST_48").is_some(),
            futurecast_precip_type: true,
            futurecast_playing: layers.contains("futurecast"),
            futurecast_last_step: 0.0,
            view3d_alerts: true,
            view3d_alerts_fill: 0.20,
            view3d_alerts_top_kft: 30.0,
            // A typical central-US supercell motion: east/southeast at 30 kt.
            srm_dir_deg: 275.0,
            srm_speed_kt: 30.0,
            srm_cache: None,
            srm_pending: None,
            srm_shown_key: None,
            show_tracks: true,
            show_county_borders: true,
            storm_trends_open: std::env::var_os("STORMSCOPE_STORM_TRENDS_OPEN").is_some(),
            storm_trends: None,
            storm_trends_pending: false,
            storm_trends_requested: None,
            storm_trends_key: None,
            storm_trends_error: None,
            storm_trends_selected: 0,
            outlook: None,
            outlooks: Vec::new(),
            // On by default with the outline-only look (fill 0.0): the risk
            // boundaries show over the radar without tinting the echoes.
            show_outlook: true,
            outlook_day: 1,
            outlook_type: if small_screen {
                radar_core::outlooks::OutlookType::Tornado
            } else {
                radar_core::outlooks::OutlookType::Categorical
            },
            outlook_all_types: !small_screen,
            outlook_opacity: 0.0,
            outlook_detail_open: false,
            outlook_detail_dn: None,
            outlook_discussion: None,
            outlook_discussion_requested: None,
            show_wpc: false,
            synced_show_wpc: false,
            wpc_layers: Vec::new(),
            wpc_all_components: !small_screen,
            synced_wpc_all_components: !small_screen,
            wpc_component: radar_core::wssi::WssiComponent::Overall,
            synced_wpc_component: radar_core::wssi::WssiComponent::Overall,
            wpc_period: radar_core::wssi::WssiPeriod::Days1to3,
            synced_wpc_period: radar_core::wssi::WssiPeriod::Days1to3,
            wpc_opacity: 0.0,
            synced_wpc_opacity: 0.0,
            wpc_pending: false,
            wpc_hover: None,
            wpc_hover_at: 0.0,
            wpc_detail: None,
            show_pwpf: !small_screen,
            synced_show_pwpf: !small_screen,
            pwpf_product: radar_core::pwpf::PwpfProduct::SnowAmount50,
            synced_pwpf_product: radar_core::pwpf::PwpfProduct::SnowAmount50,
            pwpf_day: radar_core::pwpf::PwpfDay::Day1,
            synced_pwpf_day: radar_core::pwpf::PwpfDay::Day1,
            pwpf_layer: None,
            pwpf_pending: false,
            pwpf_opacity: 0.05,
            synced_pwpf_opacity: 0.05,
            pwpf_hover: None,
            pwpf_hover_at: 0.0,
            pwpf_detail: None,
            pwpf_image: None,
            pwpf_tex: None,
            status_text: "starting…".to_string(),
            archive_total: 0,
            archive_start: 0,
            archive_len: 0,
            cache_radar_bytes: None,
            cache_tile_bytes: None,
            cached_scans: Vec::new(),
            cached_scans_site: String::new(),
            cached_scans_at: None,
            cached_days: Vec::new(),
            cached_days_site: String::new(),
            cached_days_at: None,
            downloads_open: false,
            downloads_confirm: None,
            markers: load_markers(),
            synced_markers: Vec::new(),
            pending_marker: None,
            pending_marker_label: String::new(),
            fullscreen: false,
            fullscreen_press_handled: false,
            marker_focus_pending: false,
            text_focus: false,
            text_focus_text: String::new(),
            ime_was_focused: false,
            ime_last_text: None,
            add_marker_mode: false,
            ui_scale: saved_ui_scale,
            sidebar_pinned: false,
            sidebar_dismissed: false,
            measure_mode: false,
            measure_a: None,
            measure_b: None,
            measure_drag: None,
            measure_label_offset: None,
            measure_expanded: false,
            measure_bubble_rect: None,
            ai_open: false,
            ai_compact: false,
            ai_tab: AiTab::Chat,
            live_ai_enabled: ai.live_ai_enabled.unwrap_or(false)
                && ai.live_ai_consent.unwrap_or(false),
            live_ai_speak: ai.live_ai_speak.unwrap_or(true),
            live_ai_consent: ai.live_ai_consent.unwrap_or(false),
            live_ai_consent_open: false,
            ai_settings_open: false,
            ai_base_url,
            ai_model,
            ai_api_key,
            ai_show_key: false,
            ai_remember_key: ai.remember_key.unwrap_or(ai.api_key.is_some()),
            ai_pending: false,
            ai_error: None,
            ai_report: None,
            ai_last_question: None,
            ai_question: String::new(),
            ai_messages: load_ai_chat(),
            ai_window_size: egui::Vec2::ZERO,
            ai_resize_drag: None,
            ai_question_ctx: None,
            ai_look_depth: 0,
            ai_looking_at: None,
            ai_pending_look: None,
            ai_pending_site: None,
            ai_pending_site_at: None,
            ai_pending_site_volumes: 0,
            ai_data_depth: 0,
            ai_pending_data: Vec::new(),
            ai_pending_data_at: None,
            ai_last_look: Vec::new(),
            ai_snapshot: None,
            ai_generated_at: None,
            ai_test_pending: false,
            ai_test_status: None,
            update_available: None,
            update_dialog_open: false,
            update_check_pending: false,
            update_download_pending: false,
            update_downloaded: None,
            update_status: None,
            update_checked_at: None,
            ai_actions: None,
            ai_view_before: None,
            ai_view_restore_at: None,
            ai_annotations: Vec::new(),
            gemini_api_key,
            gemini_show_key: false,
            gemini_remember_key: ai
                .gemini_remember_key
                .unwrap_or(ai.gemini_api_key.is_some()),
            gemini_model,
            gemini_voice,
            voice_convo: false,
            voice_listening: false,
            voice_partial: String::new(),
            voice_speaking: false,
            voice_status: None,
            voice_level: 0.0,
            voice_polled_at: None,
            voice_user_text: String::new(),
            voice_reply_text: String::new(),
            voice_last_activity: None,
            voice_pending_start: false,
            voice_pending_at: None,
            voice_totals_wanted: false,
            _acc: 0.0,
        }
    }
}

/// `~/.config/stormscope` on Unix, `%APPDATA%\stormscope` on Windows, where
/// the app's own small JSON files live.
fn config_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        if let Some(base) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return std::path::PathBuf::from(base).join("stormscope");
        }
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
                .join(".config")
        });
    base.join("stormscope")
}

/// Atomically write a config file via a unique sibling temp file and rename.
/// When `private` is true, enforces mode 0600 on Unix even if the target
/// previously existed with broader permissions.
fn write_config_atomic(path: &std::path::Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Read and parse a JSON config file. If the file exists but cannot be parsed,
/// log a warning and keep a `.corrupt` backup so subsequent saves do not
/// silently destroy recoverable user settings.
fn load_json_or_default<T>(path: &std::path::Path) -> T
where
    T: Default + serde::de::DeserializeOwned,
{
    let Ok(text) = std::fs::read_to_string(path) else {
        return T::default();
    };
    match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(e) => {
            log::warn!("corrupt config {}: {e}", path.display());
            let backup = path.with_extension("json.corrupt");
            if !backup.exists() {
                let _ = std::fs::copy(path, &backup);
            }
            T::default()
        }
    }
}

/// Publish the observation the forecast panel is showing so the Android
/// Storm Watch notification can read the exact same reading instead of
/// racing the NWS API on its own refresh.
pub(crate) fn persist_current_conditions(
    observation: &radar_core::forecast::Observation,
    latitude: f64,
    longitude: f64,
) {
    let payload = serde_json::json!({
        "latitude": latitude,
        "longitude": longitude,
        "station_id": &observation.station_id,
        "station_name": &observation.station_name,
        "timestamp": observation.timestamp.map(|t| t.to_rfc3339()),
        "text": &observation.text,
        "is_day": observation.is_day,
        "temperature_c": observation.temperature_c,
        "wind_speed_kmh": observation.wind_speed_kmh,
        "wind_direction_deg": observation.wind_direction_deg,
        "written_at": Utc::now().timestamp(),
    });
    let path = config_dir().join("current-conditions.json");
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    if let Err(e) = write_config_atomic(&path, &bytes, true) {
        log::warn!("could not persist current conditions: {e}");
    }
}

/// `~/.config/stormscope/markers.json`, where user pins are persisted.
fn markers_path() -> std::path::PathBuf {
    config_dir().join("markers.json")
}

/// `~/.config/stormscope/voice-alerts.json`: the master switch plus one
/// switch per alert family. The previous single-switch `voice-alerts` file is
/// still read once for migration.
fn voice_alerts_path() -> std::path::PathBuf {
    config_dir().join("voice-alerts.json")
}

fn legacy_voice_alerts_path() -> std::path::PathBuf {
    config_dir().join("voice-alerts")
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct VoiceAlertPrefs {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_true")]
    tornado: bool,
    #[serde(default = "default_true")]
    severe_thunderstorm: bool,
    #[serde(default = "default_true")]
    watches: bool,
    #[serde(default = "default_true")]
    other_warnings: bool,
    /// Piper voice id; `None` follows the best installed voice.
    #[serde(default)]
    model: Option<String>,
}

impl Default for VoiceAlertPrefs {
    fn default() -> Self {
        Self {
            enabled: true,
            tornado: true,
            severe_thunderstorm: true,
            watches: true,
            other_warnings: true,
            model: None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn load_voice_alert_prefs() -> VoiceAlertPrefs {
    if let Ok(text) = std::fs::read_to_string(voice_alerts_path())
        && let Ok(prefs) = serde_json::from_str(&text)
    {
        return prefs;
    }
    // Migrate the old plain on/off file, if the user had used it.
    let enabled = std::fs::read_to_string(legacy_voice_alerts_path())
        .map(|text| !matches!(text.trim(), "off" | "false" | "0"))
        .unwrap_or(true);
    VoiceAlertPrefs {
        enabled,
        ..Default::default()
    }
}

/// `~/.config/stormscope/ai.json`: endpoint, model and (only with the
/// "remember" box ticked) the API key.
fn ai_path() -> std::path::PathBuf {
    config_dir().join("ai.json")
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct AiPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remember_key: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gemini_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gemini_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gemini_voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gemini_remember_key: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    live_ai_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    live_ai_speak: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    live_ai_consent: Option<bool>,
}

/// `~/.config/stormscope/ai-chat.json`: the last conversation, capped, so a
/// restart does not lose what was said and answered.
fn ai_chat_path() -> std::path::PathBuf {
    config_dir().join("ai-chat.json")
}

fn load_ai_chat() -> Vec<AiChatMessage> {
    let mut messages: Vec<AiChatMessage> = load_json_or_default(&ai_chat_path());
    if messages.len() > 60 {
        let cut = messages.len() - 60;
        messages.drain(..cut);
    }
    messages
}

fn load_ai_prefs() -> AiPrefs {
    load_json_or_default(&ai_path())
}

fn ambient_path() -> std::path::PathBuf {
    config_dir().join("ambient.json")
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct AmbientPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remember_keys: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    show: Option<bool>,
}

fn load_ambient_prefs() -> AmbientPrefs {
    load_json_or_default(&ambient_path())
}

fn synoptic_path() -> std::path::PathBuf {
    config_dir().join("synoptic.json")
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct SynopticPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remember_token: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    show: Option<bool>,
}

fn load_synoptic_prefs() -> SynopticPrefs {
    load_json_or_default(&synoptic_path())
}

fn site_default_path() -> std::path::PathBuf {
    config_dir().join("site.json")
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct PanePrefs {
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    product: Option<String>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct SitePrefs {
    #[serde(default)]
    default_site: Option<String>,
    /// Saved pane count and per-pane site/product defaults.
    #[serde(default)]
    pane_count: usize,
    #[serde(default)]
    panes: Vec<PanePrefs>,
    /// Continuous radar loop on/off. Shared by Linux, Windows and Android.
    #[serde(default)]
    radar_sweep_animation: Option<bool>,
    /// Manual UI scale multiplier (buttons, chips, bottom timeline bar).
    #[serde(default)]
    ui_scale: Option<f32>,
}

/// Bounds for the Settings → UI scale slider.
pub const UI_SCALE_MIN: f32 = 0.5;
pub const UI_SCALE_MAX: f32 = 2.0;
pub const UI_SCALE_STEP: f32 = 0.05;

pub fn sanitize_ui_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
    } else {
        1.0
    }
}

fn load_site_prefs() -> SitePrefs {
    load_json_or_default(&site_default_path())
}

fn load_default_site() -> Option<String> {
    load_site_prefs()
        .default_site
        .filter(|s| !s.trim().is_empty())
}

fn load_markers() -> Vec<MapMarker> {
    load_json_or_default(&markers_path())
}

impl AppState {
    /// Age of the loaded surface observation in seconds (None if never one).
    pub fn observation_age_secs(&self) -> Option<f64> {
        self.observation_fetched_at
            .map(|t| t.elapsed().as_secs_f64())
    }

    /// Persist the spoken-alert switches (best-effort).
    pub fn persist_voice_alerts(&self) {
        let prefs = VoiceAlertPrefs {
            enabled: self.voice_alerts,
            tornado: self.voice_tornado,
            severe_thunderstorm: self.voice_severe_thunderstorm,
            watches: self.voice_watches,
            other_warnings: self.voice_other_warnings,
            model: self.voice_model.clone(),
        };
        let Ok(text) = serde_json::to_string_pretty(&prefs) else {
            log::warn!("voice alerts serialize failed");
            return;
        };
        if let Err(e) = write_config_atomic(&voice_alerts_path(), text.as_bytes(), false) {
            log::warn!("voice alerts write: {e}");
        }
    }

    /// Write markers to disk (best-effort; a failed write is logged, not
    /// fatal — losing pins shouldn't lose the session).
    pub fn persist_markers(&self) {
        match serde_json::to_string_pretty(&self.markers) {
            Ok(json) => {
                if let Err(e) = write_config_atomic(&markers_path(), json.as_bytes(), false) {
                    log::warn!("markers write: {e}");
                }
            }
            Err(e) => log::warn!("markers serialize: {e}"),
        }
    }

    /// Write the conversation to disk (0600), capped. Best-effort: a failed
    /// write must never lose the session.
    pub fn persist_ai_chat(&self) {
        let Ok(json) = serde_json::to_string_pretty(&self.ai_messages) else {
            return;
        };
        if let Err(e) = write_config_atomic(&ai_chat_path(), json.as_bytes(), true) {
            log::warn!("AI chat write: {e}");
        }
    }

    /// Write the AI endpoint configuration. The key is only written when the
    /// user ticked "remember"; the file is created 0600 either way.
    pub fn persist_ai(&self) {
        let prefs = AiPrefs {
            base_url: Some(self.ai_base_url.clone()),
            model: Some(self.ai_model.clone()),
            api_key: self.ai_remember_key.then(|| self.ai_api_key.clone()),
            remember_key: Some(self.ai_remember_key),
            gemini_api_key: self
                .gemini_remember_key
                .then(|| self.gemini_api_key.clone()),
            gemini_model: Some(self.gemini_model.clone()),
            gemini_voice: Some(self.gemini_voice.clone()),
            gemini_remember_key: Some(self.gemini_remember_key),
            live_ai_enabled: Some(self.live_ai_enabled),
            live_ai_speak: Some(self.live_ai_speak),
            live_ai_consent: Some(self.live_ai_consent),
        };
        let Ok(json) = serde_json::to_string_pretty(&prefs) else {
            return;
        };
        if let Err(e) = write_config_atomic(&ai_path(), json.as_bytes(), true) {
            log::warn!("AI settings write: {e}");
        }
    }

    /// Write the Synoptic configuration (best-effort, 0600).
    pub fn persist_synoptic(&self) {
        let prefs = SynopticPrefs {
            token: self
                .synoptic_remember_token
                .then(|| self.synoptic_token.clone()),
            remember_token: Some(self.synoptic_remember_token),
            show: Some(self.show_synoptic),
        };
        let Ok(json) = serde_json::to_string_pretty(&prefs) else {
            return;
        };
        if let Err(e) = write_config_atomic(&synoptic_path(), json.as_bytes(), true) {
            log::warn!("synoptic settings write: {e}");
        }
    }

    /// Remember the selected site as the explicit startup default (best-effort, 0600).
    pub fn persist_default_site(&self) {
        self.persist_pane_defaults();
    }

    /// Persist the pane count and every pane's site/product, including the
    /// primary pane. Called when any of those selections changes.
    pub fn persist_pane_defaults(&self) {
        let mut panes = Vec::new();
        panes.push(PanePrefs {
            site: Some(self.site_id.clone()),
            product: Some(
                self.persist_product_override
                    .unwrap_or(self.moment)
                    .label()
                    .to_string(),
            ),
        });
        for pane in &self.secondary_radar_panes {
            panes.push(PanePrefs {
                site: (!pane.site_id.is_empty()).then(|| pane.site_id.clone()),
                product: pane.product.map(|moment| moment.label().to_string()),
            });
        }
        let prefs = SitePrefs {
            default_site: self.default_site.clone(),
            // While FutureCast temporarily collapses the layout, keep the
            // pre-FutureCast count so reopening the app restores both panes.
            pane_count: self.futurecast_pane_restore.unwrap_or(self.radar_panes),
            panes,
            radar_sweep_animation: Some(self.radar_sweep_animation),
            ui_scale: Some(sanitize_ui_scale(self.ui_scale)),
        };
        let Ok(json) = serde_json::to_string_pretty(&prefs) else {
            return;
        };
        if let Err(e) = write_config_atomic(&site_default_path(), json.as_bytes(), true) {
            log::warn!("site settings write: {e}");
        }
    }

    /// Write the Ambient Weather configuration (best-effort, 0600).
    pub fn persist_ambient(&self) {
        let prefs = AmbientPrefs {
            api_key: self
                .ambient_remember_keys
                .then(|| self.ambient_api_key.clone()),
            app_key: self
                .ambient_remember_keys
                .then(|| self.ambient_app_key.clone()),
            remember_keys: Some(self.ambient_remember_keys),
            show: Some(self.show_ambient),
        };
        let Ok(json) = serde_json::to_string_pretty(&prefs) else {
            return;
        };
        if let Err(e) = write_config_atomic(&ambient_path(), json.as_bytes(), true) {
            log::warn!("ambient settings write: {e}");
        }
    }

    /// The RadioSite-independent AI config the background worker needs.
    pub fn ai_config(&self) -> radar_data::ai::AiConfig {
        radar_data::ai::AiConfig {
            base_url: self.ai_base_url.clone(),
            model: self.ai_model.clone(),
            api_key: self.ai_api_key.clone(),
            ..Default::default()
        }
    }

    /// Current frame at the playhead, if any volume is loaded.
    pub fn current(&self) -> Option<&Frame> {
        self.ring.get(self.playhead)
    }

    /// The volume the display paths (map raster, 3D pane, probe) read for
    /// the selected product.
    ///
    /// Derived column products (VIL / Echo Tops / MEHS) ride inside the
    /// frame's volume — attached on the decode thread — so this is simply
    /// the frame. Storm-relative velocity cannot: it depends on the motion
    /// setting, so it comes from the motion-keyed cache, and while a new
    /// derivation is still building the last one stays on screen (one
    /// derivation behind is far better than a blank pane).
    pub fn display_volume(&self) -> Option<Arc<Volume>> {
        self.display_volume_for(self.moment)
    }

    /// The volume for a specific display product: the frame volume, or the
    /// motion-keyed SRM cache when that product is requested. This lets the
    /// 3D pane show a different moment from the 2D map.
    pub fn display_volume_for(&self, moment: Moment) -> Option<Arc<Volume>> {
        let frame = self.current()?;
        if moment == Moment::StormRelativeVelocity {
            return self
                .srm_cache
                .as_ref()
                .filter(|(_, v)| v.meta.site_id == self.site_id || v.meta.site_id == "UNKNOWN")
                .map(|(_, v)| Arc::clone(v));
        }
        Some(Arc::clone(&frame.volume))
    }

    /// Key of the SRM derivation the current frame + motion setting needs.
    pub fn srm_key(&self) -> Option<u64> {
        let frame = self.current()?;
        Some(srm_key_of(
            &frame.volume,
            self.srm_dir_deg,
            self.srm_speed_kt,
        ))
    }

    /// Whether the selected product is one of the derived ones.
    pub fn derived_product_selected(&self) -> bool {
        matches!(
            self.moment,
            Moment::Vil | Moment::EchoTops | Moment::Mesh | Moment::StormRelativeVelocity
        )
    }

    /// Whether the radar is scanning in precip or clear-air mode: VCP table
    /// first, else the median scan-to-scan cadence in the ring (precip
    /// volumes arrive every ~4-6 min, clear-air every ~9-12 min).
    pub fn scan_mode(&self) -> radar_core::vcp::ScanMode {
        let vcp = self.current().and_then(|f| f.volume.meta.vcp);
        let mut dts: Vec<f64> = (1..self.ring.len())
            .map(|i| {
                (self.ring[i].volume_start - self.ring[i - 1].volume_start).num_seconds() as f64
                    / 60.0
            })
            .filter(|d| (0.0..120.0).contains(d))
            .collect();
        dts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median = if dts.is_empty() {
            None
        } else {
            Some(dts[dts.len() / 2])
        };
        radar_core::vcp::ScanMode::detect(vcp, median)
    }

    /// Push a newly decoded volume into the ring, keeping it ordered oldest
    /// -> newest and evicting the oldest when full.
    ///
    /// Volumes are inserted at their time position rather than blindly
    /// appended: delivery order isn't guaranteed (a backfill of scans already
    /// already have on disk races the live poller), so a late or stale scan
    /// must neither be silently dropped nor clobber the playhead. In Live
    /// mode the playhead follows the newest frame; otherwise it stays on the
    /// frame being viewed.
    pub fn push_volume(&mut self, volume: Arc<Volume>) -> bool {
        // Frames are georeferenced to the selected station — another
        // station's sweeps would draw in the wrong place. "UNKNOWN" is
        // tolerated because a headerless stream can omit the site id.
        if volume.meta.site_id != self.site_id && volume.meta.site_id != "UNKNOWN" {
            // Dropping silently is how a UI/stream desync reads in the
            // field: the map stays empty while the decoder hums along.
            // One warn per distinct mismatched site, so it is visible.
            if self.site_mismatch_logged.as_deref() != Some(volume.meta.site_id.as_str()) {
                log::warn!(
                    "dropping {} volumes: the app is watching {} — pick {} in the site selector to resync",
                    volume.meta.site_id,
                    self.site_id,
                    volume.meta.site_id
                );
                self.site_mismatch_logged = Some(volume.meta.site_id.clone());
            }
            return false;
        }
        self.site_mismatch_logged = None;
        let start = volume.meta.volume_start;
        if self.ring.iter().any(|f| f.volume_start == start) {
            return false; // duplicate
        }
        // A live scrub hold (or active loop playback) pins the frame the user
        // is viewing just like archive mode does. Without this, the next poll's
        // scan would snap them back to the newest frame mid-loop or before the
        // idle timer expires.
        let holding_live = self.mode == Mode::Live
            && (self.timeline_scrub_last_touch.is_some() || self.loop_state == LoopState::Playing);
        let pos = self.ring.partition_point(|f| f.volume_start < start);
        let bytes = volume_bytes(&volume);
        if (self.mode != Mode::Live || holding_live)
            && !self.ring.is_empty()
            && pos <= self.playhead
        {
            // Older scans landing before the current frame must not move the
            // view off it.
            self.playhead += 1;
        }
        self.ring.insert(
            pos,
            Frame {
                volume_start: start,
                bytes,
                volume,
            },
        );
        self.ring_bytes += bytes;
        // Trim: the count cap AND the memory budget. The budget is what
        // actually binds on precip VCPs (150-200 MB/volume), and it is the
        // difference between a 5 GB overnight footprint and a ~3 GB one —
        // which matters because this app shares RAM (and, on this Intel GPU,
        // GEM/VRAM) with whatever else the desktop runs.
        let mut evicted_new = false;
        while self.ring.len() > RING_CAPACITY
            || (self.ring.len() > MIN_RING_FRAMES && self.ring_bytes > self.ring_budget_bytes)
        {
            let Some(old) = self.ring.pop_front() else {
                break;
            };
            if old.volume_start == start {
                evicted_new = true;
            }
            self.ring_bytes = self.ring_bytes.saturating_sub(old.bytes);
            self.playhead = self.playhead.saturating_sub(1);
        }
        if self.mode == Mode::Live && !holding_live {
            self.playhead = self.ring.len().saturating_sub(1);
        } else {
            self.playhead = self.playhead.min(self.ring.len().saturating_sub(1));
        }
        !evicted_new
    }

    /// A long background spell ended: start the resume catch-up strip,
    /// anchored to the newest scan currently on screen.
    pub fn begin_resume_catchup(&mut self) {
        self.resume_catchup = Some(ResumeCatchup {
            from: self.newest_start(),
            since: std::time::Instant::now(),
        });
    }

    /// The catch-up finished (or the app is no longer in a state where the
    /// strip makes sense): drop it.
    pub fn end_resume_catchup(&mut self) {
        self.resume_catchup = None;
    }

    /// A volume landed: keep the strip only until a scan newer than the one
    /// that was on screen at resume arrives. Older backfill must not clear it.
    pub fn note_resume_volume(&mut self, start: DateTime<Utc>) {
        if self
            .resume_catchup
            .is_some_and(|catchup| catchup.from.is_none_or(|from| start > from))
        {
            self.resume_catchup = None;
        }
    }

    /// Fill empty secondary-pane slots with the nearest distinct radar sites
    /// and clamp the requested pane count to this platform's limit.
    pub fn ensure_radar_panes(&mut self) {
        self.radar_panes = self.radar_panes.clamp(1, max_radar_panes());
        if self
            .maximized_pane
            .is_some_and(|pane| pane >= self.radar_panes)
        {
            self.maximized_pane = None;
        }
        let anchor = radar_core::sites::site(&self.site_id)
            .or_else(|| radar_core::sites::site(radar_core::DEFAULT_SITE));
        let Some(anchor) = anchor else {
            return;
        };
        let mut used: std::collections::HashSet<String> = self
            .secondary_radar_panes
            .iter()
            .map(|pane| pane.site_id.clone())
            .filter(|id| !id.is_empty())
            .collect();
        used.insert(self.site_id.clone());
        for slot in 0..self.radar_panes.saturating_sub(1) {
            let Some(pane) = self.secondary_radar_panes.get_mut(slot) else {
                continue;
            };
            if !pane.site_id.is_empty() {
                continue;
            }
            let next = radar_core::sites::SITES
                .iter()
                .filter(|site| !used.contains(site.id))
                .min_by(|a, b| {
                    let da = radar_render::surface_distance_m(
                        anchor.longitude,
                        anchor.latitude,
                        a.longitude,
                        a.latitude,
                    );
                    let db = radar_render::surface_distance_m(
                        anchor.longitude,
                        anchor.latitude,
                        b.longitude,
                        b.latitude,
                    );
                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                });
            let Some(site) = next else {
                continue;
            };
            pane.site_id = site.id.to_string();
            pane.view = view_for_site(site.id);
            used.insert(site.id.to_string());
        }
    }

    /// Select a site for one secondary pane and invalidate its loaded scan.
    pub fn set_secondary_site(&mut self, slot: usize, site_id: &str) {
        let Some(pane) = self.secondary_radar_panes.get_mut(slot) else {
            return;
        };
        if pane.site_id == site_id {
            return;
        }
        pane.site_id = site_id.to_string();
        pane.view = view_for_site(site_id);
        pane.volume = None;
        pane.fetched_at = None;
        pane.requested_at = None;
        pane.error = None;
    }

    pub fn newest_start(&self) -> Option<DateTime<Utc>> {
        self.ring.back().map(|f| f.volume_start)
    }

    /// Latency of the newest frame vs now, for the status bar.
    pub fn latency(&self) -> Option<chrono::Duration> {
        self.newest_start().map(|t| Utc::now() - t)
    }

    pub fn step_forward(&mut self) {
        if self.playhead + 1 < self.ring.len() {
            self.playhead += 1;
        }
    }

    pub fn step_back(&mut self) {
        self.playhead = self.playhead.saturating_sub(1);
    }

    /// Index of the frame closest to `at`, used to keep every pane on the
    /// app-level timeline's selected scan. Frame *indices* are not comparable
    /// across panes (different sites and cadences), but timestamps are.
    pub fn frame_nearest(&self, at: DateTime<Utc>) -> Option<usize> {
        self.ring
            .iter()
            .enumerate()
            .min_by_key(|(_, frame)| (frame.volume_start - at).num_milliseconds().abs())
            .map(|(index, _)| index)
    }

    /// Select a radar frame from the bottom timeline. In Live mode, picking
    /// an older frame starts a hold so newly arriving scans do not immediately
    /// replace it. Playback is paused for a historical selection so the loop
    /// cannot advance away from the frame the user is inspecting.
    pub fn scrub_timeline_to(&mut self, index: usize) {
        if self.ring.is_empty() {
            return;
        }
        let index = index.min(self.ring.len() - 1);
        self.playhead = index;
        if self.mode != Mode::Live {
            self.timeline_scrub_last_touch = None;
            return;
        }
        let newest = self.ring.len() - 1;
        if index < newest {
            self.timeline_scrub_last_touch = Some(std::time::Instant::now());
            if self.loop_state == LoopState::Playing {
                self.loop_state = LoopState::Paused;
            }
        } else {
            // Touching the newest frame means "follow live" again.
            self.timeline_scrub_last_touch = None;
        }
    }

    /// Renew the live scrub hold while the pointer remains on the strip,
    /// including a stationary finger held down between drag events.
    pub fn keep_timeline_scrub_active(&mut self) {
        if self.timeline_scrub_last_touch.is_some() {
            self.timeline_scrub_last_touch = Some(std::time::Instant::now());
        }
    }

    /// Time left before an active live scrub hold snaps back. `None` means no
    /// hold is active.
    pub fn timeline_hold_remaining(&self) -> Option<std::time::Duration> {
        self.timeline_scrub_last_touch.map(|at| {
            std::time::Duration::from_secs(TIMELINE_HOLD_SECS).saturating_sub(at.elapsed())
        })
    }

    /// End a live scrub hold and, when still in Live mode, return the playhead
    /// to the newest frame. Safe to call when no hold is active.
    pub fn end_timeline_hold(&mut self) {
        self.timeline_scrub_last_touch = None;
        self.timeline_scrub_pointer_down = false;
        if self.mode == Mode::Live {
            self.playhead = self.ring.len().saturating_sub(1);
        }
    }

    fn expire_timeline_hold(&mut self) {
        if self.mode != Mode::Live {
            self.timeline_scrub_last_touch = None;
            return;
        }
        if self.timeline_scrub_pointer_down {
            return;
        }
        if self
            .timeline_scrub_last_touch
            .is_some_and(|at| at.elapsed().as_secs() >= TIMELINE_HOLD_SECS)
        {
            self.end_timeline_hold();
        }
    }

    /// Step the FutureCast scrubber by `delta` frames, clamping at the ends.
    /// A manual step pauses playback so the arrow key result is not
    /// immediately overwritten by the auto-loop.
    pub fn futurecast_step(&mut self, delta: isize) {
        let Some(fc) = self.futurecast.as_mut() else {
            return;
        };
        if fc.plan.is_empty() {
            return;
        }
        let last = fc.plan.len() - 1;
        let next = (fc.selected as isize + delta).clamp(0, last as isize) as usize;
        if next != fc.selected {
            fc.selected = next;
            self.futurecast_playing = false;
            self.futurecast_last_step = 0.0;
        }
    }

    /// Advance the playhead on a timer when playing. Called each frame with
    /// the elapsed time since last tick.
    pub fn tick(&mut self, dt: std::time::Duration) {
        self.expire_timeline_hold();
        if self.loop_state != LoopState::Playing || self.ring.len() < 2 {
            return;
        }
        self._acc += dt.as_secs_f32();
        let frame_time = 1.0 / self.fps.max(0.1);
        while self._acc >= frame_time {
            self._acc -= frame_time;
            if self.playhead + 1 < self.ring.len() {
                self.playhead += 1;
            } else {
                self.playhead = 0; // loop around
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The outlook layer starts on the product everyone reads by default.
    #[test]
    fn default_outlook_type_is_categorical() {
        assert_eq!(
            AppState::default().outlook_type,
            radar_core::outlooks::OutlookType::Categorical
        );
    }

    #[test]
    fn default_mcd_fill_is_five_percent() {
        assert!((AppState::default().mcd_fill - 0.05).abs() < 1e-6);
    }

    #[test]
    fn ui_scale_sanitizes_and_persists_in_site_prefs() {
        assert_eq!(sanitize_ui_scale(f32::NAN), 1.0);
        assert_eq!(sanitize_ui_scale(0.1), UI_SCALE_MIN);
        assert_eq!(sanitize_ui_scale(9.0), UI_SCALE_MAX);

        let prefs = SitePrefs {
            ui_scale: Some(1.35),
            ..Default::default()
        };
        let json = serde_json::to_string(&prefs).unwrap();
        let back: SitePrefs = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ui_scale, Some(1.35));
        // Existing site.json files without the field still load at 100%.
        let legacy: SitePrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.ui_scale, None);
    }
    use radar_core::VolumeMeta;

    fn at(minute: u32) -> DateTime<Utc> {
        chrono::NaiveDate::from_ymd_opt(2026, 10, 13)
            .unwrap()
            .and_hms_opt(12, minute, 0)
            .unwrap()
            .and_utc()
    }

    fn vol(site: &str, start: DateTime<Utc>) -> Arc<Volume> {
        Arc::new(Volume {
            meta: VolumeMeta {
                site_id: site.to_string(),
                volume_start: start,
                vcp: None,
                sequence_number: None,
                sweep_count: 0,
                moments: vec![],
            },
            sweeps: Vec::new(),
        })
    }

    fn state() -> AppState {
        let mut s = AppState::default();
        s.site_id = "KTWX".into();
        s
    }

    fn order(s: &AppState) -> Vec<DateTime<Utc>> {
        s.ring.iter().map(|f| f.volume_start).collect()
    }

    /// Out-of-order arrivals must still land in time order: a backfill of
    /// cached scans races the live poller, and dropping a late frame would
    /// lose data the app already paid to decode.
    #[test]
    fn push_volume_inserts_by_time_not_arrival_order() {
        let mut s = state();
        s.push_volume(vol("KTWX", at(50)));
        s.push_volume(vol("KTWX", at(10))); // stale / late arrival
        assert_eq!(order(&s), vec![at(10), at(50)]);
        // Live mode still shows the newest frame.
        assert_eq!(s.playhead, 1);
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(50)));
    }

    #[test]
    fn push_volume_ignores_duplicates_and_other_sites() {
        let mut s = state();
        s.push_volume(vol("KTWX", at(10)));
        s.push_volume(vol("KTWX", at(10))); // duplicate
        s.push_volume(vol("KTLX", at(20))); // georeferenced elsewhere
        assert_eq!(s.ring.len(), 1, "dup + foreign site dropped");
        // A stream that can't tell us the site must not be thrown away.
        s.push_volume(vol("UNKNOWN", at(30)));
        assert_eq!(s.ring.len(), 2);
        assert_eq!(s.newest_start(), Some(at(30)));
    }

    /// The resume strip is anchored to the scan that was on screen: backfill
    /// of older scans must not make it vanish, only the new scan does.
    #[test]
    fn resume_catchup_waits_for_a_newer_scan() {
        let mut s = state();
        s.push_volume(vol("KTWX", at(10)));
        s.begin_resume_catchup();
        assert!(s.resume_catchup.is_some());
        s.note_resume_volume(at(10)); // duplicate / already on screen
        assert!(s.resume_catchup.is_some(), "same scan is not progress");
        s.note_resume_volume(at(5)); // older backfill
        assert!(s.resume_catchup.is_some(), "older backfill is not progress");
        s.note_resume_volume(at(20));
        assert!(s.resume_catchup.is_none());
    }

    /// A quiet catch-up (nothing new to fetch) ends the strip explicitly,
    /// so it cannot sit on the map claiming a download that is not running.
    #[test]
    fn resume_catchup_ends_without_a_new_scan() {
        let mut s = state();
        s.begin_resume_catchup();
        s.end_resume_catchup();
        assert!(s.resume_catchup.is_none());
    }

    /// The app-level scrub bar follows a timestamp, not an index: panes have
    /// different sites and ring lengths, so the nearest frame is the one that
    /// makes every pane show the same scan time.
    #[test]
    fn frame_nearest_follows_time_not_index() {
        let mut s = state();
        s.push_volume(vol("KTWX", at(10)));
        s.push_volume(vol("KTWX", at(20)));
        s.push_volume(vol("KTWX", at(40)));
        assert_eq!(s.frame_nearest(at(18)), Some(1), "20 is closer than 10");
        assert_eq!(s.frame_nearest(at(39)), Some(2), "40 is closer than 20");
        assert_eq!(s.frame_nearest(at(5)), Some(0));
        assert_eq!(s.frame_nearest(at(59)), Some(2));
    }

    /// The display volume follows the product: derived column products ride
    /// in the frame, SRM comes from the motion-keyed cache (its absence is
    /// what the panes show as "deriving…"), and the key changes whenever the
    /// frame or the motion setting does.
    #[test]
    fn display_volume_tracks_the_selected_product() {
        let mut s = state();
        s.push_volume(vol("KTWX", at(10)));
        let frame_vol = Arc::clone(&s.ring[0].volume);
        // Any base or column product reads the frame's volume, including the
        // Arc identity the raster/3D signatures key on.
        assert_eq!(
            Arc::as_ptr(&s.display_volume().expect("frame volume")),
            Arc::as_ptr(&frame_vol)
        );
        s.moment = radar_core::Moment::StormRelativeVelocity;
        assert!(s.display_volume().is_none(), "no SRM derived yet");

        let key = s.srm_key().expect("key for the current frame");
        let srm = Arc::new(Volume {
            meta: VolumeMeta {
                site_id: "KTWX".into(),
                volume_start: at(10),
                vcp: None,
                sequence_number: None,
                sweep_count: 0,
                moments: vec![radar_core::Moment::StormRelativeVelocity],
            },
            sweeps: Vec::new(),
        });
        s.srm_cache = Some((key, Arc::clone(&srm)));
        assert_eq!(
            Arc::as_ptr(&s.display_volume().expect("cached SRM")),
            Arc::as_ptr(&srm)
        );
        // Motion changes make a new key: the pane re-derives, and until it
        // lands the previous volume keeps drawing.
        let mut other = state();
        other.push_volume(vol("KTWX", at(10)));
        other.srm_dir_deg = s.srm_dir_deg + 10.0;
        assert_ne!(s.srm_key(), other.srm_key());
        assert!(s.derived_product_selected());
    }

    /// The station sets are merged for display: the sweep set keeps its
    /// order, and fast-lane alerts the sweep has not caught up with yet are
    /// appended once (never duplicated when both have them).
    #[test]
    fn merged_alerts_dedupe_by_id() {
        let alert = |id: &str, event: &str| radar_core::warnings::Warning {
            id: id.into(),
            event: event.into(),
            severity: "Severe".into(),
            urgency: "Expected".into(),
            expires: Utc::now(),
            office: "OUN".into(),
            headline: String::new(),
            description: String::new(),
            instruction: String::new(),
            area: String::new(),
            polygon: None,
            zone_urls: Vec::new(),
            zone_only: false,
        };
        let slow = vec![alert("a", "Tornado Watch"), alert("b", "Flood Warning")];
        let fast = vec![
            alert("b", "Flood Warning"),   // also in the sweep: deduped
            alert("c", "Tornado Warning"), // new, just issued
        ];
        let merged = merge_alerts(&slow, &fast);
        let ids: Vec<&str> = merged.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
    }

    /// The national merge carries watches *and* advisories onto the shared
    /// watch/advisory map layer, and prefers the shaded copy when the live
    /// alert arrived without geometry. Warnings stay station-local.
    #[test]
    fn watch_layer_merge_includes_advisories_and_keeps_plain_warnings_local() {
        let alert = |id: &str, event: &str, polygon: Option<Vec<Vec<(f64, f64)>>>| {
            radar_core::warnings::Warning {
                id: id.into(),
                event: event.into(),
                severity: "Moderate".into(),
                urgency: "Expected".into(),
                expires: Utc::now(),
                office: "TOP".into(),
                headline: String::new(),
                description: String::new(),
                instruction: String::new(),
                area: String::new(),
                polygon,
                zone_urls: Vec::new(),
                zone_only: true,
            }
        };
        let square = Some(vec![vec![
            (-96.0, 39.0),
            (-95.0, 39.0),
            (-95.0, 40.0),
            (-96.0, 40.0),
            (-96.0, 39.0),
        ]]);
        let live = vec![alert("wwa", "Winter Weather Advisory", None)];
        let all = vec![
            alert("wwa", "Winter Weather Advisory", square.clone()),
            alert("ws", "Winter Storm Watch", square.clone()),
            alert("wsw", "Winter Storm Warning", square.clone()),
            alert("sc", "Small Craft Advisory", square),
        ];
        let merged = merge_watch_layer(live, &all);
        let ids: Vec<&str> = merged.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, vec!["wwa", "ws"]);
        assert!(
            merged[0].polygon.is_some(),
            "live advisory upgraded to its shaded nationwide copy"
        );
        assert!(
            !merged.iter().any(|w| w.is_marine()),
            "marine-zone advisories stay in the browser, off the land map"
        );
        assert!(merged.iter().all(|w| !w.is_tornado()));
    }

    /// Scrubbing back in Archive mode must not be yanked forward when an older
    /// scan backfills in ahead of the playhead.
    #[test]
    fn archive_mode_keeps_the_selected_frame_when_backfilling() {
        let mut s = state();
        s.mode = Mode::Archive;
        s.push_volume(vol("KTWX", at(50)));
        s.push_volume(vol("KTWX", at(40)));
        s.push_volume(vol("KTWX", at(30)));
        s.playhead = 0; // user scrubs to the oldest frame (minute 30)
        s.push_volume(vol("KTWX", at(10))); // older scan backfills in
        assert_eq!(s.ring.len(), 4);
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(30)));
    }

    /// A live scrub hold must survive new scans and backfills, then snap to
    /// the newest frame once the idle timeout expires.
    #[test]
    fn live_scrub_hold_survives_scans_then_snaps_after_idle() {
        use std::time::{Duration, Instant};

        let mut s = state();
        s.push_volume(vol("KTWX", at(10)));
        s.push_volume(vol("KTWX", at(20)));
        s.push_volume(vol("KTWX", at(30)));
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(30)));

        s.loop_state = LoopState::Playing;
        s.scrub_timeline_to(0);
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(10)));
        assert_eq!(s.loop_state, LoopState::Paused);
        assert!(s.timeline_scrub_last_touch.is_some());

        // A newer scan and an older backfill both arrive before the idle
        // timeout: the user's frame must not move.
        s.push_volume(vol("KTWX", at(40)));
        s.push_volume(vol("KTWX", at(5)));
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(10)));

        s.timeline_scrub_last_touch = Some(Instant::now() - Duration::from_secs(31));
        s.tick(Duration::ZERO);
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(40)));
        assert!(s.timeline_scrub_last_touch.is_none());
    }

    /// Archive scrubbing is intentional and must never be snapped forward.
    #[test]
    fn archive_scrubbing_is_never_timed_out() {
        let mut s = state();
        s.mode = Mode::Archive;
        s.push_volume(vol("KTWX", at(10)));
        s.push_volume(vol("KTWX", at(20)));
        s.push_volume(vol("KTWX", at(30)));
        s.scrub_timeline_to(0);
        s.push_volume(vol("KTWX", at(40)));
        s.tick(std::time::Duration::from_secs(120));
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(10)));
        assert!(s.timeline_scrub_last_touch.is_none());
    }

    /// Returning to the newest frame (or leaving the app) clears the hold, so
    /// subsequent live scans follow again.
    #[test]
    fn ending_a_live_scrub_hold_returns_to_the_newest_frame() {
        let mut s = state();
        s.push_volume(vol("KTWX", at(10)));
        s.push_volume(vol("KTWX", at(20)));
        s.push_volume(vol("KTWX", at(30)));
        s.scrub_timeline_to(0);
        s.end_timeline_hold();
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(30)));
        s.push_volume(vol("KTWX", at(40)));
        assert_eq!(s.current().map(|f| f.volume_start), Some(at(40)));
    }

    /// The ring must respect the memory budget: with a tiny budget the oldest
    /// frames are evicted (but never below MIN_RING_FRAMES), and the
    /// accounting tracks what is resident.
    #[test]
    fn observation_age_tracks_freshness() {
        use std::time::Duration;
        let mut state = AppState::default();
        assert!(state.observation_age_secs().is_none());
        state.observation_fetched_at = Some(std::time::Instant::now());
        assert!(state.observation_age_secs().unwrap() < 1.0);
        state.observation_fetched_at = Some(std::time::Instant::now() - Duration::from_secs(180));
        assert!(state.observation_age_secs().unwrap() > 120.0);
    }

    #[test]
    fn ring_evicts_by_memory_budget() {
        let mut s = state();
        // ~1 MB per volume.
        let big = Arc::new(Volume {
            meta: VolumeMeta {
                site_id: "KTWX".into(),
                volume_start: at(0),
                vcp: None,
                sequence_number: None,
                sweep_count: 1,
                moments: vec![],
            },
            sweeps: vec![radar_core::Sweep {
                elevation_deg: 0.5,
                elevation_measured_deg: 0.5,
                azimuth_width_deg: 0.5,
                azimuths_deg: vec![0.0; 10],
                moments: vec![radar_core::MomentData {
                    kind: radar_core::Moment::Reflectivity,
                    calibration: radar_core::MomentCalibration::default(),
                    range_start_m: 0.0,
                    gate_size_m: 250.0,
                    gate_count: 500_000,
                    ray_count: 1,
                    data: vec![0i16; 500_000],
                }],
            }],
        });
        let per_frame = volume_bytes(&big);
        assert!(
            per_frame >= 1_000_000,
            "fixture should be ~1 MB, got {per_frame}"
        );

        // Budget for ~4 frames, with a floor of MIN_RING_FRAMES and a five-
        // frame capacity (whichever binds first).
        s.ring_budget_bytes = per_frame * 4;
        for m in 0..30u32 {
            let mut v = (*big).clone();
            v.meta.volume_start = at(m % 59);
            s.push_volume(Arc::new(v));
        }
        // Floor wins over the budget until the frame count exceeds it.
        assert_eq!(s.ring.len(), MIN_RING_FRAMES);
        assert!(s.ring_bytes <= per_frame * MIN_RING_FRAMES + per_frame);
        assert!(s.ring.len() <= RING_CAPACITY);
        assert_eq!(s.ring_bytes, s.ring.iter().map(|f| f.bytes).sum::<usize>());
        // The newest frame is what Live mode shows.
        assert_eq!(s.playhead, s.ring.len() - 1);
    }
}

/// Isosurface threshold presets: the convective set, and a winter set for the
/// 10-30 dBZ world snow lives in.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ShellPreset {
    #[default]
    Convective,
    Winter,
}

impl ShellPreset {
    pub fn dbz(self) -> [f32; 3] {
        match self {
            ShellPreset::Convective => [30.0, 50.0, 65.0],
            ShellPreset::Winter => [10.0, 20.0, 30.0],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ShellPreset::Convective => "Convective",
            ShellPreset::Winter => "Winter",
        }
    }

    pub const ALL: [ShellPreset; 2] = [ShellPreset::Convective, ShellPreset::Winter];
}
