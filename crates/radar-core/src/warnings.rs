//! NWS active-alert model (subset of the api.weather.gov CAP/GeoJSON
//! properties the app renders).

use chrono::{DateTime, Utc};

/// NWS watch products (Tornado Watch, Severe Thunderstorm Watch, Flood
/// Watch, Winter Storm Watch, …).
pub fn is_watch_event(event: &str) -> bool {
    event.contains("Watch")
}

/// NWS advisory products (Winter Weather Advisory, Wind Advisory, Heat
/// Advisory, …).
pub fn is_advisory_event(event: &str) -> bool {
    event.contains("Advisory")
}

/// Products that share the broad watch/advisory map layer. Watches and
/// advisories are both zone-based, longer-fused areas rather than
/// storm-based warning polygons, so they get the same light wash, fill
/// slider and visibility switch.
pub fn is_watch_layer_event(event: &str) -> bool {
    is_watch_event(event) || is_advisory_event(event)
}

/// Marine forecast-zone code prefixes used by NWS (e.g. `PKZ036`, `GMZ430`,
/// `AMZ711`). Land forecast zones start with a two-letter state code plus `Z`.
pub fn is_marine_zone_url(url: &str) -> bool {
    let code = url.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if code.len() != 6 {
        return false;
    }
    matches!(
        &code[..3],
        "AMZ"
            | "ANZ"
            | "GMZ"
            | "LCZ"
            | "LEZ"
            | "LHZ"
            | "LMZ"
            | "LOZ"
            | "LSZ"
            | "PHZ"
            | "PKZ"
            | "PMZ"
            | "PSZ"
            | "PZZ"
            | "SLZ"
    )
}

/// One active NWS alert with an optional polygon geometry.
#[derive(Clone, Debug)]
pub struct Warning {
    /// NWS alert ID (unique per event instance).
    pub id: String,
    /// Event name, e.g. "Tornado Warning", "Severe Thunderstorm Warning",
    /// "Flash Flood Warning", "Special Weather Statement".
    pub event: String,
    /// "Extreme" | "Severe" | "Moderate" | "Minor" | "Unknown".
    pub severity: String,
    /// "Expected" | "Immediate" | "Future" | "Past" | "Unknown".
    pub urgency: String,
    /// Expiration time (UTC).
    pub expires: DateTime<Utc>,
    /// Issuing WFO, e.g. "OUN".
    pub office: String,
    /// Short headline text for tooltips/list.
    pub headline: String,
    /// Full NOAA/CAP description text (multi-paragraph, `\n` separated).
    pub description: String,
    /// Public-safety instruction from NOAA ("TAKE COVER NOW…"), often empty.
    pub instruction: String,
    /// Affected counties/areas as reported, e.g. "Cleveland, OK; McClain, OK".
    pub area: String,
    /// Polygon rings as (lon, lat) pairs; None for zone-based alerts.
    /// First ring is the exterior; typically only one ring from LSR/FFW
    /// polygons. For zone-based alerts this may be filled from the NWS zone
    /// geometry for map shading; `zone_only` remains true.
    pub polygon: Option<Vec<Vec<(f64, f64)>>>,
    /// NWS zone/county URLs (`affectedZones`) for a zone-based alert.
    pub zone_urls: Vec<String>,
    /// True when NWS supplied no storm polygon and the alert is zone/county
    /// based. `polygon` may be filled later from zone geometry.
    pub zone_only: bool,
}

impl Warning {
    /// Mean position of the polygon, if the alert has one. Multi-ring
    /// alerts (a zone watch issued as a set of counties, or a MultiPolygon
    /// storm warning) average each ring's mean equally, so the focus lands
    /// in the middle of the county set rather than inside whichever county
    /// happens to be listed first.
    pub fn centroid(&self) -> Option<(f64, f64)> {
        let rings = self.polygon.as_ref()?;
        let mut sum_lon = 0.0f64;
        let mut sum_lat = 0.0f64;
        let mut used = 0u32;
        for ring in rings {
            if ring.is_empty() {
                continue;
            }
            let n = ring.len() as f64;
            let (rlon, rlat) = ring.iter().fold((0.0f64, 0.0f64), |(sl, sa), (lon, lat)| {
                (sl + lon, sa + lat)
            });
            sum_lon += rlon / n;
            sum_lat += rlat / n;
            used += 1;
        }
        (used > 0).then(|| (sum_lat / used as f64, sum_lon / used as f64))
    }

    /// Convenience: is this a high-priority warning (tornado/severe T-storm
    /// with tornado tag/flash flood)? Used for UI coloring priority.
    pub fn is_tornado(&self) -> bool {
        self.event.contains("Tornado")
    }
    pub fn is_severe_thunderstorm(&self) -> bool {
        self.event.contains("Severe Thunderstorm")
    }
    pub fn is_flash_flood(&self) -> bool {
        self.event.contains("Flash Flood")
    }
    pub fn is_watch(&self) -> bool {
        is_watch_event(&self.event)
    }
    pub fn is_advisory(&self) -> bool {
        is_advisory_event(&self.event)
    }
    /// Whether this product belongs on the shared watch/advisory map layer
    /// (`Show watches & advisories`, `Watch/advisory fill`).
    pub fn is_watch_layer(&self) -> bool {
        is_watch_layer_event(&self.event)
    }

    /// Whether this alert is for NOAA marine/offshore waters rather than
    /// land. Small Craft Advisories, Gale/Storm Watches and marine warnings
    /// use marine forecast zones (`AMZ…`, `GMZ…`, `PZZ…`, …) whose outlines
    /// cover huge offshore grids; drawing them on the land radar map is
    /// visual noise (long white lines over the ocean). They remain in the
    /// Alerts browser but are kept off the map layers.
    pub fn is_marine(&self) -> bool {
        let zones_say_marine =
            !self.zone_urls.is_empty() && self.zone_urls.iter().all(|url| is_marine_zone_url(url));
        if zones_say_marine {
            return true;
        }
        // Polygon-only marine products have no zone URLs (or a MultiPolygon
        // storm warning); recognise them by their exact NWS event names.
        // Never use substrings here: "Winter Storm Warning" contains "Storm
        // Warning" and "Winter Storm Watch" contains "Storm Watch", but both
        // are land products.
        matches!(
            self.event.as_str(),
            "Small Craft Advisory"
                | "Gale Watch"
                | "Gale Warning"
                | "Storm Watch"
                | "Storm Warning"
                | "Brisk Wind Advisory"
                | "Special Marine Warning"
                | "Marine Weather Statement"
        ) || self.event.contains("Freezing Spray")
    }

    /// The short-fused, storm-based winter products (the ones the radar can
    /// actually see: snow squalls, blizzards, ice storms). Freeze/frost
    /// products are excluded on purpose — they are not storms, and treating
    /// them like warnings would make the alerts badge cry wolf all winter.
    pub fn is_winter_storm(&self) -> bool {
        !self.event.contains("Advisory")
            && [
                "Winter Storm",
                "Ice Storm",
                "Blizzard",
                "Snow Squall",
                "Lake Effect Snow",
                "Heavy Snow",
            ]
            .iter()
            .any(|family| self.event.contains(family))
    }

    /// Winter-weather advisories and similar lower-urgency winter products
    /// (Winter Weather, Lake Effect Snow, Freezing Rain, Wind Chill, Frost).
    /// They get the winter color at advisory weight — visible on the map as
    /// winter — but they never pulse the alerts badge: an advisory is not a
    /// storm.
    pub fn is_winter_advisory(&self) -> bool {
        self.event.contains("Advisory")
            && [
                "Winter",
                "Snow",
                "Ice",
                "Freez",
                "Frost",
                "Wind Chill",
                "Lake Effect",
            ]
            .iter()
            .any(|family| self.event.contains(family))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn alert(event: &str, zones: &[&str]) -> Warning {
        Warning {
            id: event.into(),
            event: event.into(),
            severity: "Moderate".into(),
            urgency: "Expected".into(),
            expires: Utc::now(),
            office: "TOP".into(),
            headline: String::new(),
            description: String::new(),
            instruction: String::new(),
            area: String::new(),
            polygon: None,
            zone_urls: zones
                .iter()
                .map(|z| format!("https://api.weather.gov/zones/forecast/{z}"))
                .collect(),
            zone_only: true,
        }
    }

    #[test]
    fn marine_products_are_separate_from_land_winter_products() {
        assert!(alert("Small Craft Advisory", &["AMZ711"]).is_marine());
        assert!(alert("Gale Watch", &["ANZ450"]).is_marine());
        assert!(alert("Dense Fog Advisory", &["GMZ430"]).is_marine());
        // Exact event names / zone prefixes only: Winter Storm Warning and
        // Winter Storm Watch are land products despite containing "Storm
        // Warning"/"Storm Watch".
        assert!(!alert("Winter Storm Warning", &["KSZ038"]).is_marine());
        assert!(!alert("Winter Storm Watch", &["KSZ038"]).is_marine());
        assert!(!alert("Dense Fog Advisory", &["KSZ038"]).is_marine());
        assert!(!alert("Wind Advisory", &["SDZ003"]).is_marine());
        assert!(
            alert(
                "Tornado Watch",
                &[
                    "https://api.weather.gov/zones/county/KSC001",
                    "https://api.weather.gov/zones/forecast/GMZ430"
                ]
            )
            .zone_urls
            .iter()
            .any(|u| is_marine_zone_url(u)),
            "marine URL helper recognises GMZ"
        );
    }
}
