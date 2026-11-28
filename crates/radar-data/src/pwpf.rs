//! WPC Probabilistic Winter Precipitation Forecasts (PWPF) fetch/parse.
//!
//! Each product/day is a KMZ zip containing one KML file. Snow products are
//! vector polygons; ice products are raster GroundOverlays. The files are
//! public and small (~20–60 kB), so a single request per selection is cheap.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use anyhow::{Context, Result, bail};
use radar_core::pwpf::{PwpfDay, PwpfFeature, PwpfGeometry, PwpfLayer, PwpfProduct, PwpfRaster};

const BASE: &str = "https://www.wpc.ncep.noaa.gov/pwpf/latest_kml_GE";
const WPC_ROOT: &str = "https://www.wpc.ncep.noaa.gov";

#[derive(Clone)]
pub struct PwpfSource {
    client: reqwest::blocking::Client,
}

impl PwpfSource {
    pub fn new(user_agent: &str) -> Result<Self> {
        let ua = user_agent.trim();
        if ua.len() < 8 {
            bail!("WPC requests need a descriptive User-Agent; got {user_agent:?}");
        }
        let client = reqwest::blocking::Client::builder()
            .user_agent(ua)
            .timeout(std::time::Duration::from_secs(25))
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()?;
        Ok(Self { client })
    }

    pub fn fetch(&self, product: PwpfProduct, day: PwpfDay) -> Result<PwpfLayer> {
        let url = format!(
            "{BASE}/{}_f{:03}_latest_GE.kmz",
            product.prefix(),
            day.forecast_hour()
        );
        let resp = self
            .client
            .get(&url)
            .send()
            .with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("WPC PWPF returned HTTP {status}");
        }
        let bytes = resp.bytes().context("reading WPC PWPF KMZ")?;
        let kml = kmz_kml(&bytes)?;
        let (issue, valid) = metadata(&kml);

        let styles = parse_styles(&kml);
        let features = parse_features(&kml, &styles);
        if !features.is_empty() {
            return Ok(PwpfLayer {
                product,
                day,
                issue,
                valid,
                geometry: PwpfGeometry::Vector(features),
            });
        }

        let Some((href, bounds)) = ground_overlay(&kml) else {
            bail!("WPC PWPF has neither polygons nor a usable overlay");
        };
        let png = if !href.starts_with("http://") && !href.starts_with("https://") {
            if let Some(local) = kmz_entry(&bytes, &href) {
                local
            } else {
                let png_url = if href.starts_with('/') {
                    format!("{WPC_ROOT}{href}")
                } else {
                    format!("{BASE}/{href}")
                };
                self.client
                    .get(&png_url)
                    .send()
                    .with_context(|| format!("GET {png_url}"))?
                    .error_for_status()
                    .with_context(|| format!("GET {png_url}"))?
                    .bytes()
                    .context("reading WPC PWPF overlay")?
                    .to_vec()
            }
        } else {
            self.client
                .get(&href)
                .send()
                .with_context(|| format!("GET {href}"))?
                .error_for_status()
                .with_context(|| format!("GET {href}"))?
                .bytes()
                .context("reading WPC PWPF overlay")?
                .to_vec()
        };
        let image = image::load_from_memory(&png)
            .context("decoding WPC PWPF overlay")?
            .to_rgba8();
        Ok(PwpfLayer {
            product,
            day,
            issue,
            valid,
            geometry: PwpfGeometry::Raster(PwpfRaster {
                width: image.width() as usize,
                height: image.height() as usize,
                rgba: image.into_raw(),
                bounds,
            }),
        })
    }
}

fn kmz_kml(bytes: &[u8]) -> Result<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("opening WPC PWPF KMZ")?;
    let mut name = None;
    for entry in archive.file_names() {
        let entry = entry.context("reading WPC PWPF KMZ entry name")?;
        if entry.ends_with(".kml") {
            name = Some(entry.into_owned());
            break;
        }
    }
    let name = name.context("WPC PWPF KMZ has no KML file")?;
    let mut file = archive.by_name(&name)?;
    let mut kml = String::new();
    file.read_to_string(&mut kml)?;
    Ok(kml)
}

fn metadata(kml: &str) -> (String, String) {
    let valid = tag_text(kml, "snippet")
        .unwrap_or_default()
        .trim()
        .trim_start_matches("Valid ")
        .to_string();
    let issue = kml
        .find("Issued:")
        .map(|start| {
            let after = &kml[start + "Issued:".len()..];
            let end = after
                .find(|c: char| c == '<' || c == '\n')
                .unwrap_or(after.len());
            after[..end].trim().to_string()
        })
        .unwrap_or_default();
    (issue, valid)
}

fn kmz_entry(bytes: &[u8], href: &str) -> Option<Vec<u8>> {
    let wanted = href.trim().trim_start_matches("./").trim_start_matches('/');
    if wanted.is_empty() {
        return None;
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut match_name = None;
    for entry in archive.file_names() {
        let Ok(entry) = entry else {
            continue;
        };
        let norm = entry.trim_start_matches("./").trim_start_matches('/');
        if norm == wanted || norm.ends_with(&format!("/{wanted}")) {
            match_name = Some(entry.into_owned());
            break;
        }
    }
    let mut file = archive.by_name(&match_name?).ok()?;
    let mut out = Vec::new();
    file.read_to_end(&mut out).ok()?;
    Some(out)
}

fn unescape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        let (value, consumed) = if tail.starts_with("&amp;") {
            ("&", 5)
        } else if tail.starts_with("&lt;") {
            ("<", 4)
        } else if tail.starts_with("&gt;") {
            (">", 4)
        } else if tail.starts_with("&quot;") {
            ("\"", 6)
        } else if tail.starts_with("&#39;") {
            ("'", 5)
        } else if tail.starts_with("&apos;") {
            ("'", 6)
        } else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        out.push_str(value);
        rest = &tail[consumed..];
    }
    out.push_str(rest);
    out
}

/// Find `<tag>` or `<tag ...>` (without matching `<tagOther>`), returning the
/// byte offset immediately after the closing `>`.
fn find_open_tag_end(xml: &str, tag: &str) -> Option<usize> {
    let prefix = format!("<{tag}");
    let mut offset = 0;
    while let Some(rel) = xml[offset..].find(&prefix) {
        let pos = offset + rel;
        let after_name = pos + prefix.len();
        let next = xml.as_bytes().get(after_name).copied();
        if matches!(next, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n')) {
            let gt = xml[after_name..].find('>')?;
            return Some(after_name + gt + 1);
        }
        offset = after_name;
    }
    None
}

fn parse_styles(kml: &str) -> HashMap<String, [u8; 3]> {
    let mut styles = HashMap::new();
    let mut rest = kml;
    while let Some(start) = rest.find("<Style id=\"") {
        let after = &rest[start + "<Style id=\"".len()..];
        let Some(quote) = after.find('"') else {
            break;
        };
        let id = &after[..quote];
        let block_end = after.find("</Style>").unwrap_or(after.len());
        let block = &after[..block_end];
        if let Some(poly_start) = find_open_tag_end(block, "PolyStyle") {
            let poly = &block[poly_start..];
            if let Some(hex) = tag_text(poly, "color")
                && let Some(rgb) = kml_rgb(&hex)
            {
                styles.insert(id.to_string(), rgb);
            }
        }
        rest = &after[block_end..];
    }
    styles
}

fn parse_features(kml: &str, styles: &HashMap<String, [u8; 3]>) -> Vec<PwpfFeature> {
    let mut features = Vec::new();
    let mut rest = kml;
    while let Some(body_start) = find_open_tag_end(rest, "Placemark") {
        let after = &rest[body_start..];
        let end = after.find("</Placemark>").unwrap_or(after.len());
        let block = &after[..end];
        let label = tag_text(block, "name")
            .map(|s| unescape_xml(s.trim()))
            .unwrap_or_default();
        let style = tag_text(block, "styleUrl")
            .unwrap_or_default()
            .trim()
            .trim_start_matches('#')
            .to_string();
        let color = styles.get(&style).copied().unwrap_or([205, 205, 205]);
        let polygons = placemark_polygons(block);
        if !polygons.is_empty() {
            features.push(PwpfFeature {
                label,
                color,
                polygons,
            });
        }
        rest = &after[end..];
    }
    features
}

fn placemark_polygons(block: &str) -> Vec<Vec<Vec<(f64, f64)>>> {
    let mut out = Vec::new();
    let mut rest = block;
    while let Some(body_start) = find_open_tag_end(rest, "Polygon") {
        let after = &rest[body_start..];
        let end = after.find("</Polygon>").unwrap_or(after.len());
        let polygon = &after[..end];
        let mut rings = Vec::new();
        if let Some(outer_start) = find_open_tag_end(polygon, "outerBoundaryIs") {
            let outer_after = &polygon[outer_start..];
            let outer_end = outer_after
                .find("</outerBoundaryIs>")
                .unwrap_or(outer_after.len());
            if let Some(coords) = tag_text(&outer_after[..outer_end], "coordinates") {
                let points = parse_coordinates(&coords);
                if points.len() >= 3 {
                    rings.push(points);
                }
            }
        }
        // Only keep inner holes when the exterior ring itself is valid; never
        // promote an inner boundary hole to the exterior ring.
        if !rings.is_empty() {
            // PWPF nests its amount bands: the 1" polygon has the 2"+ area cut
            // out as an inner boundary. Keep those rings so the fill leaves the
            // hole open (and the label can avoid it) instead of shading the next
            // band as if it were part of this one.
            let mut inner_rest = polygon;
            while let Some(inner_body) = find_open_tag_end(inner_rest, "innerBoundaryIs") {
                let inner_after = &inner_rest[inner_body..];
                let inner_end = inner_after
                    .find("</innerBoundaryIs>")
                    .unwrap_or(inner_after.len());
                if let Some(coords) = tag_text(&inner_after[..inner_end], "coordinates") {
                    let points = parse_coordinates(&coords);
                    if points.len() >= 3 {
                        rings.push(points);
                    }
                }
                inner_rest = &inner_after[inner_end..];
            }
            out.push(rings);
        }
        rest = &after[end..];
    }
    out
}

fn parse_coordinates(text: &str) -> Vec<(f64, f64)> {
    text.split_whitespace()
        .filter_map(|pos| {
            let mut parts = pos.split(',');
            let lon = parts.next()?.parse::<f64>().ok()?;
            let lat = parts.next()?.parse::<f64>().ok()?;
            (lon.is_finite() && lat.is_finite()).then_some((lon, lat))
        })
        .collect()
}

fn ground_overlay(kml: &str) -> Option<(String, [f64; 4])> {
    let mut rest = kml;
    while let Some(body_start) = find_open_tag_end(rest, "GroundOverlay") {
        let after = &rest[body_start..];
        let end = after.find("</GroundOverlay>").unwrap_or(after.len());
        let block = &after[..end];
        rest = &after[end..];
        if tag_text(block, "name")
            .is_some_and(|name| name.trim().eq_ignore_ascii_case("Product Legend"))
        {
            continue;
        }
        let Some(href) = tag_text(block, "href").map(|s| unescape_xml(s.trim())) else {
            continue;
        };
        if href.is_empty() {
            continue;
        }
        let Some(south) = tag_text(block, "south").and_then(|s| s.trim().parse::<f64>().ok())
        else {
            continue;
        };
        let Some(west) = tag_text(block, "west").and_then(|s| s.trim().parse::<f64>().ok()) else {
            continue;
        };
        let Some(north) = tag_text(block, "north").and_then(|s| s.trim().parse::<f64>().ok())
        else {
            continue;
        };
        let Some(east) = tag_text(block, "east").and_then(|s| s.trim().parse::<f64>().ok()) else {
            continue;
        };
        if !(south.is_finite()
            && west.is_finite()
            && north.is_finite()
            && east.is_finite()
            && north > south
            && east > west)
        {
            continue;
        }
        return Some((href, [south, west, north, east]));
    }
    None
}

fn tag_text(xml: &str, tag: &str) -> Option<String> {
    let start = find_open_tag_end(xml, tag)?;
    let close = format!("</{tag}>");
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].to_string())
}

/// KML colors are `aabbggrr`; keep the RGB part.
fn kml_rgb(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.trim();
    if hex.len() != 8 || !hex.is_ascii() {
        return None;
    }
    let red = u8::from_str_radix(&hex[6..8], 16).ok()?;
    let green = u8::from_str_radix(&hex[4..6], 16).ok()?;
    let blue = u8::from_str_radix(&hex[2..4], 16).ok()?;
    Some([red, green, blue])
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn reads_kml_from_kmz() {
        let mut data = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut data);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.start_file("doc.kml", options).unwrap();
            zip.write_all(b"<kml/>").unwrap();
            zip.finish().unwrap();
        }
        assert_eq!(kmz_kml(data.get_ref()).unwrap(), "<kml/>");
    }

    #[test]
    fn parses_vector_bands_and_colors() {
        let kml = r#"<kml><Document>
            <snippet>Valid 00Z 11/03/2026 - 00Z 11/04/2026</snippet>
            <description>Issued: 0157Z TUE NOV 03, 2026</description>
            <Style id="poly_1"><PolyStyle><color>7f80e579</color></PolyStyle></Style>
            <Placemark>
              <name>1-2"</name><styleUrl>#poly_1</styleUrl>
              <MultiGeometry><Polygon><outerBoundaryIs><LinearRing><coordinates>
                -100,35,0 -99,35,0 -99,36,0 -100,36,0 -100,35,0
              </coordinates></LinearRing></outerBoundaryIs></Polygon></MultiGeometry>
            </Placemark>
        </Document></kml>"#;
        let styles = parse_styles(kml);
        let features = parse_features(kml, &styles);
        assert_eq!(features.len(), 1);
        assert_eq!(features[0].label, "1-2\"");
        assert_eq!(features[0].color, [0x79, 0xe5, 0x80]);
        assert_eq!(features[0].polygons[0][0].len(), 5);
        let (issue, valid) = metadata(kml);
        assert!(issue.starts_with("0157Z"));
        assert!(valid.starts_with("00Z"));
    }

    #[test]
    fn parses_inner_boundaries_as_holes() {
        let kml = r#"<kml><Document>
            <Style id="poly_1"><PolyStyle><color>7f80e579</color></PolyStyle></Style>
            <Placemark>
              <name>1"</name><styleUrl>#poly_1</styleUrl>
              <MultiGeometry><Polygon>
                <outerBoundaryIs><LinearRing><coordinates>
                  -100,35,0 -99,35,0 -99,36,0 -100,36,0 -100,35,0
                </coordinates></LinearRing></outerBoundaryIs>
                <innerBoundaryIs><LinearRing><coordinates>
                  -99.8,35.2,1000 -99.2,35.2,1000 -99.2,35.8,1000 -99.8,35.8,1000 -99.8,35.2,1000
                </coordinates></LinearRing></innerBoundaryIs>
              </Polygon></MultiGeometry>
            </Placemark>
        </Document></kml>"#;
        let styles = parse_styles(kml);
        let features = parse_features(kml, &styles);
        assert_eq!(features.len(), 1);
        let polygon = &features[0].polygons[0];
        assert_eq!(polygon.len(), 2, "outer ring plus one hole");
        assert_eq!(polygon[0].len(), 5);
        assert_eq!(polygon[1].len(), 5);
        // The hole is the 2"+ area, not part of the 1" band.
        assert_eq!(polygon[1][0], (-99.8, 35.2));
    }

    #[test]
    fn kml_color_is_abgr() {
        assert_eq!(kml_rgb("7f80e579"), Some([0x79, 0xe5, 0x80]));
        assert_eq!(kml_rgb("ffffffff"), Some([255, 255, 255]));
    }
}
