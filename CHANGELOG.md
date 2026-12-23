# Changelog

## v2.0.2 — 2026-12-22

_Linux release (AppImage); source version bumped for all platforms._

**Alerts, map shading & performance**
- **Zone alert shading:** bundled NWS public forecast, marine and fire zone geometry (`assets/zones.bin`, built by `scripts/build_nws_zones.py`) so winter storm warnings, winter weather advisories, watches and other zone-based products shade every affected county/zone on the map. Previously only county-zone URLs resolved, so forecast-zone alerts (including all winter storm warnings and advisories) were unshaded except the single zone containing the radar site.
- **Advisories on the watch layer:** advisories are now merged nationwide with watches (not only `*Watch` products), and the station-radius sweep enriches zone geometry before the centroid filter so zone warnings near the site appear.
- **Warning fill default:** warning polygons now default to **20%** fill (watch/advisory fill remains 5%).
- **Marine alerts off the land map:** Small Craft Advisory, Gale/Storm Watch, etc. stay in the Alerts browser but are no longer drawn as offshore zone grids over the map.
- **Stray white lines fixed:** map polygon outlines no longer use `egui::Shape::closed_line`, whose unclipped miter joins turned sharp/duplicate vertices into huge spikes across the map; closed outlines are drawn as seam-hidden open polylines with safe corner handling.
- **Zoomed-out performance:** alert polygons are decimated by screen size and watch/advisory fills are skipped below zoom 7.5; static fill passes (SPC/WPC/PWPF) skip triangulation while the view is moving; antimeridian-crossing zone rings are unwrapped at build time.
- **Memory:** decoded animation ring capped at 5 frames / 768 MiB desktop (was 24 frames / 3 GiB); cached-day and recent-loop windows sized to the guaranteed 4-frame floor; secondary panes share the cap.
- **Basemap tiles:** decoded tile texture cache raised from 192 to 512 tiles, fixing continuous LRU eviction/flicker in 4K viewports (~300 visible tiles).
- **Watch vs. warning colors:** watches now use a dimmed version of their family color instead of matching the warning polygon exactly — e.g. a Severe Thunderstorm Watch is distinguishable from a Severe Thunderstorm Warning on the map, in 3D, in the Alerts browser, and in the flashing badge. Watches also remain dimmer than neutral warnings.

**UI**
- **UI scale slider:** added Settings → UI scale (50%–200%) at the very bottom of the slide-out. It scales buttons, map chips, the top badge buttons (scan mode, age, alerts, Forecast, FutureCast) and the bottom timeline bar, on top of the automatic HiDPI scale.
- The selected UI scale is saved to `site.json` and restored on every launch.

## v2.0.1 — 2026-12-21

_All platforms: Linux, Windows and Android._

**Watch and advisory layer controls**
- Moved NWS advisories, including Winter Weather Advisories, onto the shared watch layer so they have a visibility switch and an opacity slider. Map controls → Display → Alerts now has **Show watches & advisories** and **Watch/advisory fill**, defaulting to 5% (0% leaves outlines only).
- The Alerts browser tab now lists watches and advisories together, clicking one enables the layer, and the 3D pane uses the same switch and fill.
- Kept the WPC Winter Storm Severity Index (WSSI) off by default when winter mode engages; enabling it remains an explicit checkbox choice.
- Tripled Android pinch-to-zoom responsiveness (per-frame gain 0.16 → 0.45, with a wider per-frame clamp).

## v1.10.0 — 2026-12-14

_Android-only release. Linux and Windows builds remain at v1.9.8._

**Storm Watch notifications**
- Fixed the stop path so a Stop request delivered to a freshly created `:watch` service promotes before teardown, avoiding `ForegroundServiceDidNotStartInTimeException`/`RemoteServiceException`.
- Reduced persistent-notification churn with signature dedup and active-notification checks, added branded status icons, public lock-screen visibility, and explicit silencing of the low-importance watcher channel.
- Tagged alert notifications with unique action/data URIs so warnings cannot replace the persistent notification or alias another alert's tap target; expired warnings are cancelled after successful polls and severe alerts are ordered before the notification cap.
- Added the notification-permission denial Toast and stale-weather fallback to “Current weather unavailable.”

## v1.9.9 — 2026-12-13

_Android-only release. Linux and Windows builds remain at v1.9.8._

**Android stability**
- Fixed the Storm Watch ANR on activity destroy. The service now runs in its own `:watch` process and the UI process exits cleanly instead of deadlocking in `GameActivity.terminateNativeCode()` (winit's Android backend never exits the native event loop on destroy). The watcher keeps polling and alerting while the app is closed, and swiping the app away no longer freezes it. Background Storm Watch alerts use the system TTS voice; the Gemini voice remains available for in-app speech.

## v1.9.8 — 2026-11-28

**Radar accuracy, decoding & derived products**
- Fixed `Volume::sweep_near` tilt selection (`abs()` on elevation delta) and split-cut VCP deduplication so vertical sampling and VIL keep the long-range surveillance sweep instead of truncating at Doppler range.
- Mapped WSR-88D range-folded gates (DN 1) to no-data so folded returns no longer render as extreme velocity or correlation-coefficient spikes; fixed SNR threshold scaling (`1/8 dB`) and unwrapped 360° PHI jumps in KDP derivation.
- Fixed beam-blockage terrain lookup azimuth conversion and resampled terrain DEM tiles from Web Mercator to uniform latitude spacing.
- Corrected sounding severe/tornado LCL/LFC heights to AGL, included partial first-buoyant-layer crossings in CAPE/CIN, updated SRH to Davies-Jones et al. (1990), added `cos(elev)` projection and wider headroom to SRM/dealiased velocity, and upgraded VAD to a full 3-parameter Browning–Wexler fit.

**Data feeds, overlays & 3D rendering**
- Fixed MRMS GRIB2 sign-magnitude decoding for negative coordinates and scale factors, GOES GLM NetCDF packed timestamp decoding and concurrent scratch files, Lambert wind rotation for HRRR 500 mb and RAP soundings, RAP subterranean level filtering, HRRR/RAP run-total APCP selection with NaN hole filling, SPC 8-digit MCD longitudes west of 100°W, PWPF embedded KMZ imagery and hole handling, METAR deduplication and fractional visibilities, RAOB missing-wind interpolation, NWS observation unit conversions, and warning-archive caching/parsing.
- Fixed 3D offscreen supersampling texture-size clamping, vertical-exaggeration normal transforms, exact radial ground fade, echo-edge normals, isosurface triangle winding, dark-mode basemap pure-black ink lift, and antimeridian ground-tile bounds.

**UI, map, multi-pane, AI & voice**
- Fixed pinch-zoom scaling, post-pan zoom, stale radar scaling across resizes, out-of-range and SRM `0 °C` melting-layer probes, touch measurement dragging, ETA rounding, raster PWPF opacity, probability-outlook hover/detail cards, multi-polygon 3D warnings, 3D WASD ground directions, and panel state/target resets across forecast, sounding, HRRR, model compare, trends, midlevel, alerts, and totals views.
- Fixed multi-pane window ID collisions and bidirectional WPC/PWPF/marker sync; switched config saves to atomic writes with `0600` secret permissions and `.corrupt` backups; tightened the animation ring budget to 512 MB; fixed background worker stale-reply races, DST day windows, archive paging direction, and live-poller auto-recovery.
- Fixed AI directive parsing, polygon-hole SPC checks, Piper CLI detection/validation, and proximity-before-seen alert filtering so approaching storms still trigger voice alerts.

**Android & Windows installer**
- Separated Android alert audio from active Gemini Live sessions so spoken warnings do not interrupt live voice conversations, added WebSocket/tool timeouts, fixed UTF-8 IME diffing, cleared stale GPS fixes synchronously, and fixed Storm Watch JSON `null` handling, 8 km station cache invalidation, and service survival on activity destroy.
- Hardened the Windows installer (terminating running instances on reinstall, uninstall confirmation ordering, safe install-dir passing, and PowerShell exit checks) and enforced HTTPS/trusted-host checks and semver prerelease ordering in the self-updater.

## v1.9.7.1 — 2026-11-16

**Storm Watch matches the forecast exactly**
- The persistent notification now reads the current observation the NWS
  forecast window is displaying, including its station, temperature, wind and
  day/night glyph. The two can no longer drift apart while both are open.
- If the app is closed or watching another point, the notification falls back
  to the nearest NWS station first, and only then Open-Meteo. A slow
  Open-Meteo request can no longer replace the notification with "Current
  weather unavailable".
- Current conditions refresh every five minutes instead of fifteen, so a
  station's newest report reaches both the window and the notification
  promptly.

**Winter mode, station totals, and current conditions**
- Automatic winter mode now watches the selected radar, GPS fix, forecast
  point and saved markers: it enters at 35°F or wintry conditions, and exits
  only after every watched point stays above 45°F for 45 minutes. Manual
  Winter mode remains an override; AUTO ON/OFF and a warm-hold countdown show
  what automation is doing. The temporary winter preset no longer overwrites
  the saved startup product.
- SnowRate now masks rain, heavy rain, mixed precipitation, hail/graupel and
  clutter using hydrometeor classification with a melting-layer fallback, and
  the hover probe shows the source dBZ.
- WPC PWPF snow/ice layers are interactive with in-app detail cards; their
  legend only lists bands near the selected radar. WSSI stays off by default.
- Clicking a rain/snow totals station opens its table without switching the
  radar. Custom markers now paint above every station, report, totals and GPS
  label.
- Current conditions shows a larger compact dew point, humidity, wind,
  altimeter, visibility, precipitation and feels-like summary while Details is
  collapsed.
- The current UV index loads again after its request URL was fixed.
- The radar sweep animation toggle.
- Environmental potential severe, tornado and winter
  scores were recalibrated around cold, saturated winter columns.
- Android Storm Watch restarts after reboot or an app update and requests the
  battery-optimization exemption it needs to keep polling.

## v1.9.6 — 2026-11-13

**Forecast loads immediately**
- Opening the NWS forecast — from the forecast badge or the Storm Watch
  notification — now fetches on a dedicated high-priority worker instead of
  waiting behind radar archive/backfill frame loading. The window populates
  while scans keep streaming, rather than hanging until the radar load ends.

## v1.9.5 — 2026-11-10

**PWPF labels, station switches**
- Fixed WPC PWPF snow amount labels: the 1" polygon has the 2"+ area cut out as a KML hole, so nested bands are now parsed with their holes and each number is placed in its own band instead of inside the next threshold's area.
- Switching radar sites clears the old station's frames and radar texture immediately, so the map cannot show the previous radar georeferenced to the new site while the clear command is in flight.

## v1.9.4 — 2026-11-03

**WPC winter products, smoother dragging, and platform defaults**
- Added WPC Winter Storm Severity Index (WSSI) with Overall, Snow Amount, Snow Load, Ice Accumulation, and Blowing Snow components across Day 1/2/3 and Days 1-3, with official impact colors, hover tooltips, and a click detail card (same layout as SPC).
- Added WPC Probabilistic Winter Precipitation Forecast (PWPF) with snow/ice amounts (50th percentile, inches) and probabilities (≥4"/8"/12"/≥0.25", %), Day 1-3, including vector bands and raster ice overlays. Amount/probability labels stay visible and anchored to full-resolution geometry while dragging.
- Winter weather geometry now draws at full resolution with no shape simplification during drag or zoom. County borders only draw at zoom ≥ 7.5 to keep wide views smooth; state basemap boundaries remain.
- Radar rendering now keeps the layer visible throughout pan/zoom by rasterizing at low resolution during gestures (with full resolution ~100 ms after), eliminating blank areas and sudden pop-ins.
- Platform defaults: on Android, SPC defaults to Tornado only, WSSI defaults to Overall only, PWPF defaults off; desktop keeps all on by default.
- QC defaults: Hail cores (MEHS), Clutter filter (CC), and Attenuation correction (KDP) on by default; beam blockage remains off.

## v1.9.3 — 2026-11-02

**WPC winter outlook and phone-first defaults**
- Added WPC's Winter Storm Severity Index (WSSI) beside the SPC outlook:
  Overall Impact, snow amount, snow load, ice accumulation, and blowing snow,
  with Day 1/2/3/Days 1-3 selection and WPC's official impact colors. The
  WSSI fill defaults to 5%, matching the watch layer.
- Linux and Windows start with every WSSI component; Android starts with the
  Overall Impact summary (the maximum across components) to keep a phone map
  uncluttered. The other components and ALL remain one tap away in Map
  Controls.
- Android SPC outlook now starts with Tornado only; Categorical, Wind, Hail
  and ALL remain selectable. Desktop SPC defaults are unchanged.
- WSSI fills render under the radar and their impact outlines above it,
  following the same two-pass treatment as the SPC outlook. Hover a WSSI
  outline for a one-second tooltip and click it for the same kind of detail
  card the SPC outlooks use, including the WPC impact definition and a note
  that WSSI is impact-based rather than an inches forecast.

## v1.9.2 — 2026-11-01

**Watches are back on the map**
- Nationwide watches now take their county geometry from the bundled county
  set, so the map draws the county-grid watch areas even when a watch is
  outside the station-radius alert list. Previously only station alerts were
  enriched, leaving the browser's nationwide watches with no polygon and no
  map rendering.
- A zone URL such as `OKC003` resolves directly to its county rings, so
  drawing a multi-county watch costs no API request per county.

## v1.9.1 — 2026-10-31

**County context, county-grid watches, and multi-pane fixes**
- Added a county-border overlay drawn under the radar return, with a "County
  borders" toggle in Map Controls. County and city names stay with the
  basemap, whose labels are now brighter and easier to read on the dark map.
- Zone-based watches render as the NWS county grid again: every affected
  county is filled and outlined individually instead of being dissolved into
  one outer boundary.
- Fixed concave warning and watch fills rendering as gray/white triangular
  fans; the fills are now triangulated correctly.
- Clicking any station marker (synoptic, Ambient Weather, rain/snow totals)
  now switches to the radar that covers it, matching radar-site clicks.
- Each pane shows its radar site beside the Max/Restore chip, Map Controls
  titles include the site, and site changes persist across restarts.
- Fixed secondary panes drifting out of sync on alerts, watches and SPC
  outlooks; passive panes no longer fetch nationwide alerts or outlooks.
- Alert-detail windows use the full available height and get a per-pane window
  id, so they no longer leave a dead band or clip text mid-line.
- Added the per-pane Max/Restore button, watch-fill slider, and the remaining
  multi-pane polish from the v1.9.0 follow-up work.

## v1.9.0 — 2026-10-30

**Multi-pane radar, stable SPC outlook labels, and tablet polish**
- Radar now supports up to two independent panes on Android and up to four on
  Linux/Windows. Each pane has its own site, product, tilt, layers, map view,
  and full Map Controls; the layout and per-pane defaults are persisted.
- Every pane runs the complete radar app — warnings, storm tracks, markers,
  storm reports, SPC outlooks, archive timeline, and FutureCast — instead of a
  simplified second view.
- SPC outlook areas now label their own borders in SPC's colors: categorical
  bands (`MRGL`, `SLGT`, `ENH`, …) and probability/CIG bands (`10% TOR`,
  `15% WIND`, `CIG1 HAIL`). Labels sit on a dark plate that breaks the outline,
  are clickable and hoverable like the border, and are anchored to fixed
  points on the polygon so they no longer jump while panning or zooming.
- Fixed outlook hover and click using the wrong product when all four SPC
  products are loaded, and fixed conditional-intensity (CIG) labels rendering
  as black boxes.
- Android: returning after a long spell in the background now shows a
  prominent "Downloading the latest radar frame…" strip at the top of the map
  while the newest scan is fetched. The strip is reserved for long resumes;
  normal in-app downloads stay quiet, and it never covers the middle of the
  radar.
- Tablet and phone UI: Map Controls and Settings use a tighter content scale
  on tablets, Map Controls open centered and size to their content, and the
  Android controls card is fixed while the desktop window stays draggable.
- Moved QC/calibration, rotation/TVS, hail cores/swath, and local weather
  stations from Map Controls into Settings. Flash density, QC, rotation, and
  hail are off by default.
- Station totals (rain/snow) is now an app-wide layer: turning off "Station
  totals on map" in Settings hides the diamonds in every pane, not only pane 1.
- The bottom scrub bar and Play/Pause now drive every pane: each pane follows
  the selected scan *time* (not a frame index), and the scrub/play state is
  shared so secondary maps repaint at the same cadence instead of lagging
  behind. "Last 2hr" loads its window for every pane, anchored to the same
  newest scan, and a pane created while pane 1 already has a long history
  seeds the same window automatically.
- The primary map now paints the newest cached scan immediately while the S3
  listing runs, so a slow or throttled listing no longer leaves it stuck
  behind the loading card.
- Android full-pane analysis windows (model comparison, storm trends, forecast
  videos) now fill the pane instead of being offset off-screen.
- Live radar polls the S3 chunk feed every 30 seconds instead of every 5,
  reducing throttling while still catching new scans promptly.
