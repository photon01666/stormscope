//! Bundled geographic context for the map: US county outlines and the NWS
//! zone geometry that zone-based alerts are shaded with.
//!
//! Both live in compact binaries under `assets/`, built by
//! `scripts/build_geo_assets.py` (counties, from public-domain Census county
//! geometry) and `scripts/build_nws_zones.py` (public forecast, fire, marine
//! and offshore zones, from public-domain NWS WSOM shapefiles). They are
//! parsed once, lazily, on first use; rings carry a precomputed bounding box
//! for culling.
//!
//! NWS zone-based alerts (winter storm warnings, winter weather advisories,
//! watches, wind/heat advisories, fire weather, marine) have no storm polygon;
//! their `affectedZones` URLs point at county, forecast or fire zones. The
//! bundled geometry lets the map shade every one of them without one API
//! request per zone.

use std::collections::HashMap;
use std::sync::LazyLock;

/// One closed polygon ring in `(lon, lat)` degrees with a precomputed bound.
pub struct CountyRing {
    pub points: Vec<[f32; 2]>,
    pub min_lon: f32,
    pub max_lon: f32,
    pub min_lat: f32,
    pub max_lat: f32,
}

/// One county and its NWS county-zone code (e.g. `OKC003`).
pub struct County {
    pub zone: [u8; 6],
    pub rings: Vec<CountyRing>,
}

/// Bundled forecast/fire role of a zone, matching the NWS zone URL family.
pub const ZONE_KIND_FORECAST: u8 = 0;
pub const ZONE_KIND_FIRE: u8 = 1;

/// One NWS forecast/marine (`forecast`) or fire (`fire`) zone.
pub struct Zone {
    pub kind: u8,
    pub code: [u8; 6],
    pub rings: Vec<CountyRing>,
}

pub static COUNTIES: LazyLock<Vec<County>> =
    LazyLock::new(|| parse_counties(include_bytes!("../assets/counties.bin")));

static COUNTY_INDEX: LazyLock<HashMap<[u8; 6], usize>> = LazyLock::new(|| {
    COUNTIES
        .iter()
        .enumerate()
        .map(|(index, county)| (county.zone, index))
        .collect()
});

pub static ZONES: LazyLock<Vec<Zone>> =
    LazyLock::new(|| parse_zones(include_bytes!("../assets/zones.bin")));

static ZONE_INDEX: LazyLock<HashMap<(u8, [u8; 6]), usize>> = LazyLock::new(|| {
    ZONES
        .iter()
        .enumerate()
        .map(|(index, zone)| ((zone.kind, zone.code), index))
        .collect()
});

fn code_bytes(code: &str) -> Option<[u8; 6]> {
    if code.len() != 6 || !code.is_ascii() {
        return None;
    }
    let mut key = [0u8; 6];
    key.copy_from_slice(code.as_bytes());
    Some(key)
}

fn ring_pairs(rings: &[CountyRing]) -> Vec<Vec<(f64, f64)>> {
    rings
        .iter()
        .map(|ring| {
            ring.points
                .iter()
                .map(|&[lon, lat]| (lon as f64, lat as f64))
                .collect()
        })
        .collect()
}

/// Geometry for an NWS zone URL such as
/// `https://api.weather.gov/zones/county/OKC003`,
/// `https://api.weather.gov/zones/forecast/KSZ032` (public forecast or
/// marine zones) or `https://api.weather.gov/zones/fire/TXZ230`. Returns
/// `None` for a code the bundled set does not cover.
pub fn rings_for_zone_url(url: &str) -> Option<Vec<Vec<(f64, f64)>>> {
    let mut parts = url.trim_end_matches('/').rsplit('/');
    let code = parts.next()?;
    let family = parts.next()?;
    let key = code_bytes(code)?;
    let rings = match family {
        "county" => {
            let county = COUNTIES.get(*COUNTY_INDEX.get(&key)?)?;
            ring_pairs(&county.rings)
        }
        // The API serves public, marine and offshore zones under the
        // `forecast` URL family (and some responses use a role-specific
        // path); the bundled forecast table merges those non-colliding code
        // sets.
        "forecast" | "public" | "marine" | "coastal" | "offshore" => {
            let zone = ZONES.get(*ZONE_INDEX.get(&(ZONE_KIND_FORECAST, key))?)?;
            ring_pairs(&zone.rings)
        }
        "fire" => {
            let zone = ZONES.get(*ZONE_INDEX.get(&(ZONE_KIND_FIRE, key))?)?;
            ring_pairs(&zone.rings)
        }
        _ => return None,
    };
    if rings.is_empty() { None } else { Some(rings) }
}

/// Fill zone-only alerts with bundled county/forecast/fire geometry.
///
/// Each zone keeps its own ring group, so the map draws every county/zone cell
/// the NWS graphic shows (the county grid) instead of one dissolved blob.
pub fn enrich_zone_warnings(warnings: &mut [radar_core::warnings::Warning]) {
    for warning in warnings {
        if !warning.zone_only || warning.polygon.is_some() || warning.zone_urls.is_empty() {
            continue;
        }
        let mut rings = Vec::new();
        for url in &warning.zone_urls {
            if let Some(mut found) = rings_for_zone_url(url) {
                rings.append(&mut found);
            }
        }
        if !rings.is_empty() {
            warning.polygon = Some(rings);
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(*self.take(1)?.first()?)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    /// Unsigned LEB128 varint used by the delta-encoded zone coordinates.
    fn varint(&mut self) -> Option<u32> {
        let mut out = 0u32;
        let mut shift = 0u32;
        loop {
            let byte = self.u8()? as u32;
            out |= (byte & 0x7F).checked_shl(shift)?;
            if byte & 0x80 == 0 {
                return Some(out);
            }
            shift += 7;
            if shift >= 32 {
                return None;
            }
        }
    }
}

fn zigzag_decode(value: u32) -> i32 {
    ((value >> 1) as i32) ^ -((value & 1) as i32)
}

fn parse_counties(bytes: &'static [u8]) -> Vec<County> {
    let mut rd = Reader::new(bytes);
    if rd.take(4) != Some(b"SSCY") || rd.u32() != Some(3) {
        log::warn!("counties.bin: bad header");
        return Vec::new();
    }
    let count = rd.u32().unwrap_or(0) as usize;
    let mut counties = Vec::with_capacity(count);
    for _ in 0..count {
        let Some(zone) = rd.take(6) else {
            break;
        };
        let mut key = [0u8; 6];
        key.copy_from_slice(zone);
        let Some(ring_count) = rd.u32().map(|n| n as usize) else {
            break;
        };
        let mut rings = Vec::with_capacity(ring_count);
        let mut ok = true;
        for _ in 0..ring_count {
            let Some(point_count) = rd.u32().map(|n| n as usize) else {
                ok = false;
                break;
            };
            // A corrupt length must not make a multi-gigabyte allocation.
            if point_count == 0 || point_count > 1_000_000 {
                ok = false;
                break;
            }
            let mut points = Vec::with_capacity(point_count);
            let mut min_lon = f32::INFINITY;
            let mut max_lon = f32::NEG_INFINITY;
            let mut min_lat = f32::INFINITY;
            let mut max_lat = f32::NEG_INFINITY;
            for _ in 0..point_count {
                let (Some(lon), Some(lat)) = (rd.f32(), rd.f32()) else {
                    ok = false;
                    break;
                };
                min_lon = min_lon.min(lon);
                max_lon = max_lon.max(lon);
                min_lat = min_lat.min(lat);
                max_lat = max_lat.max(lat);
                points.push([lon, lat]);
            }
            if !ok {
                break;
            }
            rings.push(CountyRing {
                points,
                min_lon,
                max_lon,
                min_lat,
                max_lat,
            });
        }
        if !ok {
            break;
        }
        counties.push(County { zone: key, rings });
    }
    counties
}

/// Parse the delta/varint encoded NWS zone asset (see
/// `scripts/build_nws_zones.py`).
fn parse_zones(bytes: &'static [u8]) -> Vec<Zone> {
    let mut rd = Reader::new(bytes);
    if rd.take(4) != Some(b"SSZN") || rd.u32() != Some(1) {
        log::warn!("zones.bin: bad header");
        return Vec::new();
    }
    let count = rd.u32().unwrap_or(0) as usize;
    let mut zones = Vec::with_capacity(count.min(16_384));
    for _ in 0..count {
        let Some(kind) = rd.u8() else { break };
        let Some(code) = rd.take(6) else { break };
        let mut key = [0u8; 6];
        key.copy_from_slice(code);
        let Some(ring_count) = rd.u32() else { break };
        if ring_count > 100_000 {
            log::warn!("zones.bin: corrupt ring count");
            break;
        }
        let mut rings = Vec::with_capacity(ring_count as usize);
        let mut ok = true;
        for _ in 0..ring_count {
            let Some(point_count) = rd.u32().map(|n| n as usize) else {
                ok = false;
                break;
            };
            if point_count < 3 || point_count > 1_000_000 {
                ok = false;
                break;
            }
            let mut points = Vec::with_capacity(point_count);
            let mut min_lon = f32::INFINITY;
            let mut max_lon = f32::NEG_INFINITY;
            let mut min_lat = f32::INFINITY;
            let mut max_lat = f32::NEG_INFINITY;
            let (mut lon, mut lat) = (0i32, 0i32);
            for _ in 0..point_count {
                let (Some(dlon), Some(dlat)) = (rd.varint(), rd.varint()) else {
                    ok = false;
                    break;
                };
                let Some(next_lon) = lon.checked_add(zigzag_decode(dlon)) else {
                    ok = false;
                    break;
                };
                let Some(next_lat) = lat.checked_add(zigzag_decode(dlat)) else {
                    ok = false;
                    break;
                };
                lon = next_lon;
                lat = next_lat;
                let x = lon as f32 / 100_000.0;
                let y = lat as f32 / 100_000.0;
                if !x.is_finite() || !y.is_finite() {
                    ok = false;
                    break;
                }
                min_lon = min_lon.min(x);
                max_lon = max_lon.max(x);
                min_lat = min_lat.min(y);
                max_lat = max_lat.max(y);
                points.push([x, y]);
            }
            if !ok {
                break;
            }
            rings.push(CountyRing {
                points,
                min_lon,
                max_lon,
                min_lat,
                max_lat,
            });
        }
        if !ok {
            log::warn!("zones.bin: truncated zone table");
            break;
        }
        if !rings.is_empty() {
            zones.push(Zone {
                kind,
                code: key,
                rings,
            });
        }
    }
    zones
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_counties_parse_and_are_plausible() {
        let counties = &*COUNTIES;
        assert!(
            counties.len() > 3000,
            "expected every US county: {}",
            counties.len()
        );
        assert!(counties.iter().all(|c| !c.rings.is_empty()));
        let (min_lon, max_lon) = counties
            .iter()
            .flat_map(|c| &c.rings)
            .fold((f32::MAX, f32::MIN), |(lo, hi), r| {
                (lo.min(r.min_lon), hi.max(r.max_lon))
            });
        assert!(min_lon < -150.0 && max_lon > -70.0, "CONUS+AK/HI span");
        let (min_lat, max_lat) = counties
            .iter()
            .flat_map(|c| &c.rings)
            .fold((f32::MAX, f32::MIN), |(lo, hi), r| {
                (lo.min(r.min_lat), hi.max(r.max_lat))
            });
        assert!(min_lat < 20.0 && max_lat > 45.0, "CONUS+AK/HI span");
    }

    #[test]
    fn bundled_zones_parse_and_are_plausible() {
        let zones = &*ZONES;
        assert!(
            zones.len() > 8000,
            "expected NWS forecast/fire/marine zones: {}",
            zones.len()
        );
        assert!(zones.iter().any(|z| z.kind == ZONE_KIND_FORECAST));
        assert!(zones.iter().any(|z| z.kind == ZONE_KIND_FIRE));
        assert!(zones.iter().all(|z| !z.rings.is_empty()));
        let (min_lon, max_lon) = zones
            .iter()
            .flat_map(|z| &z.rings)
            .fold((f32::MAX, f32::MIN), |(lo, hi), r| {
                (lo.min(r.min_lon), hi.max(r.max_lon))
            });
        assert!(min_lon < -160.0 && max_lon > -65.0, "US zones span");
    }

    #[test]
    fn nws_zone_urls_resolve_to_rings() {
        let county = rings_for_zone_url("https://api.weather.gov/zones/county/OKC003")
            .expect("Alfalfa County, OK is in the bundled county set");
        assert!(!county.is_empty());
        assert!(county[0].len() >= 3);

        // Forecast zones (winter warnings/advisories, wind advisories, …)
        // are a separate NWS zone family from counties.
        let forecast = rings_for_zone_url("https://api.weather.gov/zones/forecast/KSZ032")
            .expect("Russell County forecast zone is bundled");
        assert!(!forecast.is_empty());
        let (min_lon, max_lon) = forecast[0]
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &(lon, _)| {
                (lo.min(lon), hi.max(lon))
            });
        assert!(min_lon > -99.1 && max_lon < -98.4, "KSZ032 is in Kansas");
        assert!(
            rings_for_zone_url("https://api.weather.gov/zones/forecast/OKZ001").is_some(),
            "OK forecast zone resolves too"
        );

        // Fire weather zones reuse the same six-character code shape but are
        // a distinct URL family.
        assert!(
            rings_for_zone_url("https://api.weather.gov/zones/fire/TXZ230").is_some(),
            "fire zone resolves"
        );
        // Marine zones are served under the forecast family by the API.
        assert!(
            rings_for_zone_url("https://api.weather.gov/zones/forecast/PKZ036").is_some(),
            "marine forecast zone resolves"
        );
        assert!(
            rings_for_zone_url("https://api.weather.gov/zones/county/ZZC999").is_none(),
            "unknown zone stays unshaded"
        );
    }

    #[test]
    fn zone_enrichment_keeps_one_ring_group_per_county() {
        let mut warning = radar_core::warnings::Warning {
            id: "test".into(),
            event: "Tornado Watch".into(),
            severity: "Moderate".into(),
            urgency: "Expected".into(),
            expires: chrono::Utc::now(),
            office: "OUN".into(),
            headline: String::new(),
            description: String::new(),
            instruction: String::new(),
            area: String::new(),
            polygon: None,
            zone_urls: vec![
                "https://api.weather.gov/zones/county/OKC003".into(),
                "https://api.weather.gov/zones/county/OKC009".into(),
            ],
            zone_only: true,
        };
        enrich_zone_warnings(std::slice::from_mut(&mut warning));
        assert_eq!(
            warning.polygon.as_ref().map(Vec::len),
            Some(2),
            "two counties stay two rings"
        );
    }

    #[test]
    fn zone_enrichment_shades_forecast_zone_winter_advisory() {
        let mut warning = radar_core::warnings::Warning {
            id: "wwa".into(),
            event: "Winter Weather Advisory".into(),
            severity: "Moderate".into(),
            urgency: "Expected".into(),
            expires: chrono::Utc::now(),
            office: "TOP".into(),
            headline: String::new(),
            description: String::new(),
            instruction: String::new(),
            area: "Jackson; Morris; Wabaunsee".into(),
            polygon: None,
            zone_urls: vec![
                "https://api.weather.gov/zones/forecast/KSZ024".into(),
                "https://api.weather.gov/zones/forecast/KSZ037".into(),
                "https://api.weather.gov/zones/forecast/KSZ038".into(),
            ],
            zone_only: true,
        };
        enrich_zone_warnings(std::slice::from_mut(&mut warning));
        assert_eq!(
            warning.polygon.as_ref().map(Vec::len),
            Some(3),
            "one ring group per forecast zone"
        );
        let (lat, lon) = warning.centroid().expect("centroid after enrichment");
        assert!((37.5..40.5).contains(&lat) && (-98.0..-95.0).contains(&lon));
    }
}
