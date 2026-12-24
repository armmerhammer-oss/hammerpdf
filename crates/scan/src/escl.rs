//! Network eSCL (Mopria / Apple AirScan) scanner discovery and acquisition.

use std::collections::HashMap;
#[cfg(any(not(target_arch = "wasm32"), test))]
use std::fmt::Write as _;
#[cfg(test)]
use std::net::IpAddr;
use std::net::Ipv6Addr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::pdf::{DEFAULT_FALLBACK_DPI, MAX_DPI, MAX_PAGE_SIDE_PX, MAX_TOTAL_PIXELS, MIN_DPI, clamp_dpi};
use crate::types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest, ScanSource, ScannedPage};

/// Default HTTP port for eSCL scanners.
pub const DEFAULT_ESCL_PORT: u16 = 80;
/// Default eSCL resource root path (`rs` TXT record fallback).
pub const DEFAULT_ESCL_PATH: &str = "/eSCL";
/// Bounded UDP mDNS discovery window.
pub const MDNS_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1500);
/// Connect timeout for eSCL endpoint discovery and capabilities probing.
pub const DISCOVERY_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Read timeout for eSCL discovery / capabilities fetches.
pub const DISCOVERY_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Per-page transfer read timeout for `/NextDocument`.
pub const PAGE_TRANSFER_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) const MAX_XML_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;
const MAX_DECODED_BYTES: u64 = 1 << 30;
const STANDARD_DPIS: &[u32] = &[75, 100, 150, 200, 300, 600, 1200];

/// Capabilities scoped to a single eSCL input source (`Platen`, `Adf` simplex, or `Adf` duplex).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EsclSourceCaps {
    pub supported_dpis: Vec<u32>,
    pub supported_color_modes: Vec<ColorMode>,
    pub document_formats: Vec<String>,
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub min_width: Option<u32>,
    pub min_height: Option<u32>,
    pub raw_color_modes: Vec<String>,
}

/// Parsed capabilities from `/eSCL/ScannerCapabilities`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EsclCapabilities {
    pub make_and_model: Option<String>,
    pub serial_number: Option<String>,
    pub uuid: Option<String>,
    pub version: Option<String>,
    pub has_platen: bool,
    pub has_adf: bool,
    pub has_duplex: bool,
    pub supported_dpis: Vec<u32>,
    pub supported_color_modes: Vec<ColorMode>,
    pub document_formats: Vec<String>,
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub min_width: Option<u32>,
    pub min_height: Option<u32>,
    pub raw_color_modes: Vec<String>,
    pub platen: Option<EsclSourceCaps>,
    pub adf_simplex: Option<EsclSourceCaps>,
    pub adf_duplex: Option<EsclSourceCaps>,
}

impl EsclCapabilities {
    /// Returns source-specific capabilities when parsed for `source`.
    pub fn caps_for_source(&self, source: ScanSource) -> Option<&EsclSourceCaps> {
        match source {
            ScanSource::Flatbed => self.platen.as_ref(),
            ScanSource::Adf => self.adf_simplex.as_ref(),
            ScanSource::Duplex => self.adf_duplex.as_ref().or(self.adf_simplex.as_ref()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scheme {
    Http,
    Https,
}

impl Scheme {
    const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedUrl {
    pub(crate) scheme: Scheme,
    pub(crate) host: String,
    pub(crate) host_header: String,
    pub(crate) port: u16,
    pub(crate) base_path: String,
    pub(crate) canonical: String,
}

/// Normalizes a user-supplied host, IP, or URL into an eSCL base URL (e.g. `http://192.168.1.203/eSCL`).
pub fn normalize_endpoint(host_or_url: &str) -> Result<String, ScanError> {
    parse_endpoint_url(host_or_url).map(|parsed| parsed.canonical)
}

fn parse_endpoint_url(raw: &str) -> Result<ParsedUrl, ScanError> {
    parse_http_url(raw, DEFAULT_ESCL_PATH, true)
}

pub(crate) fn parse_http_url(raw: &str, default_path: &str, trim_escl_segments: bool) -> Result<ParsedUrl, ScanError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ScanError::InvalidInput("scanner endpoint cannot be empty".into()));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ScanError::InvalidInput("scanner endpoint contains invalid whitespace or control characters".into()));
    }

    let (scheme, rest) = if let Some((s, after)) = trimmed.split_once("://") {
        let scheme = match s.to_ascii_lowercase().as_str() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            _ => return Err(ScanError::InvalidInput(format!("unsupported endpoint URL scheme `{s}`"))),
        };
        (scheme, after)
    } else {
        (Scheme::Http, trimmed)
    };

    if rest.contains(['?', '#', '@']) {
        return Err(ScanError::InvalidInput("scanner endpoint must not contain credentials, query, or fragment".into()));
    }

    let (authority, raw_path) = if rest.parse::<Ipv6Addr>().is_ok() {
        (rest, "")
    } else if let Some((auth, path)) = rest.split_once('/') {
        (auth, path)
    } else {
        (rest, "")
    };

    let (host, port_opt) = parse_authority(authority)?;
    let port = port_opt.unwrap_or_else(|| scheme.default_port());
    let base_path = if trim_escl_segments {
        normalize_base_path(raw_path)
    } else {
        let path = raw_path.trim_matches('/');
        if path.is_empty() { default_path.to_owned() } else { format!("/{path}") }
    };

    let host_display = if host.contains(':') { format!("[{host}]") } else { host.clone() };
    let host_header = if port == scheme.default_port() { host_display } else { format!("{host_display}:{port}") };
    let canonical = format!("{}://{}{}", scheme.as_str(), host_header, base_path);

    Ok(ParsedUrl { scheme, host, host_header, port, base_path, canonical })
}

fn parse_authority(authority: &str) -> Result<(String, Option<u16>), ScanError> {
    if authority.is_empty() || authority.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(ScanError::InvalidInput("eSCL endpoint is missing a valid host".into()));
    }

    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((inner, tail)) = after_open.split_once(']') else {
            return Err(ScanError::InvalidInput("unclosed IPv6 bracket in eSCL endpoint".into()));
        };
        if inner.parse::<Ipv6Addr>().is_err() {
            return Err(ScanError::InvalidInput(format!("invalid IPv6 address `{inner}`")));
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(port_str) = tail.strip_prefix(':') {
            Some(parse_port(port_str)?)
        } else {
            return Err(ScanError::InvalidInput(format!("invalid port suffix `{tail}` in eSCL endpoint")));
        };
        return Ok((inner.to_owned(), port));
    }

    if authority.parse::<Ipv6Addr>().is_ok() {
        return Ok((authority.to_owned(), None));
    }

    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.is_empty() || host.contains(':') {
            return Err(ScanError::InvalidInput(format!("invalid host `{authority}` in eSCL endpoint")));
        }
        return Ok((host.to_owned(), Some(parse_port(port_str)?)));
    }

    Ok((authority.to_owned(), None))
}

fn parse_port(port_str: &str) -> Result<u16, ScanError> {
    let port = port_str.parse::<u16>().map_err(|_| ScanError::InvalidInput(format!("invalid eSCL port `{port_str}`")))?;
    if port == 0 {
        return Err(ScanError::InvalidInput("eSCL port must be non-zero".into()));
    }
    Ok(port)
}

fn normalize_base_path(raw_path: &str) -> String {
    let mut path = raw_path.trim_matches('/').to_owned();
    for suffix in ["ScannerCapabilities", "ScanJobs"] {
        if let Some(stripped) = strip_trailing_segment_ci(&path, suffix) {
            path = stripped.trim_end_matches('/').to_owned();
        }
    }
    if path.is_empty() { DEFAULT_ESCL_PATH.to_owned() } else { format!("/{path}") }
}

fn strip_trailing_segment_ci<'a>(path: &'a str, segment: &str) -> Option<&'a str> {
    if path.eq_ignore_ascii_case(segment) {
        return Some("");
    }
    let suffix_len = segment.len();
    if path.len() > suffix_len {
        let split = path.len() - suffix_len;
        if path.as_bytes().get(split.wrapping_sub(1)) == Some(&b'/') && path[split..].eq_ignore_ascii_case(segment) {
            return Some(&path[..split - 1]);
        }
    }
    None
}

/// Parses an eSCL `/eSCL/ScannerCapabilities` XML document string.
pub fn parse_capabilities_xml(xml: &str) -> Result<EsclCapabilities, ScanError> {
    parse_capabilities_xml_bytes(xml.as_bytes())
}

/// Parses an eSCL `/eSCL/ScannerCapabilities` XML document byte slice.
pub fn parse_capabilities_xml_bytes(xml: &[u8]) -> Result<EsclCapabilities, ScanError> {
    let mut opts = craft_xml::Options::local().strict();
    opts.doctype = craft_xml::Doctype::Reject;
    opts.limits = craft_xml::Limits {
        max_input: MAX_XML_BYTES,
        max_depth: 64,
        max_nodes: 100_000,
        max_elements: 50_000,
        max_attrs: 256,
        max_attrs_total: 10_000,
    };

    let root = opts.parse(xml).map_err(|e| ScanError::Protocol(format!("malformed eSCL capabilities XML: {e}")))?;
    if root.name != "ScannerCapabilities" {
        return Err(ScanError::Protocol(format!("expected <ScannerCapabilities> root element, got <{}>", root.name)));
    }

    let mut caps = EsclCapabilities {
        make_and_model: extract_make_and_model(&root),
        serial_number: trimmed_text(&root, "SerialNumber"),
        uuid: trimmed_text(&root, "UUID"),
        version: trimmed_text(&root, "Version"),
        has_platen: root.find("Platen").is_some() || root.find("PlatenInputCaps").is_some(),
        has_adf: root.find("Adf").is_some() || root.find("AdfSimplexInputCaps").is_some() || root.find("AdfDuplexInputCaps").is_some(),
        has_duplex: root.find("AdfDuplexInputCaps").is_some() || root.find_all("AdfOption").any(|el| el.text().trim().eq_ignore_ascii_case("Duplex")),
        ..Default::default()
    };

    collect_capabilities_details(&root, &mut caps);
    Ok(caps)
}

fn trimmed_text(root: &craft_xml::El, name: &str) -> Option<String> {
    root.find(name).map(|el| el.text().trim().to_owned()).filter(|s| !s.is_empty())
}

fn extract_make_and_model(root: &craft_xml::El) -> Option<String> {
    if let Some(model) = trimmed_text(root, "MakeAndModel") {
        return Some(model);
    }
    let mfg = trimmed_text(root, "Manufacturer");
    let model = trimmed_text(root, "Model");
    match (mfg, model) {
        (Some(a), Some(b)) if a != b => Some(format!("{a} {b}")),
        (Some(a), _) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn parse_source_caps(section: &craft_xml::El) -> EsclSourceCaps {
    let mut out = EsclSourceCaps::default();
    for el in section.descendants() {
        match el.name.as_str() {
            "MaxWidth" => update_max_opt(&mut out.max_width, parse_positive_u32(&el.text())),
            "MaxHeight" => update_max_opt(&mut out.max_height, parse_positive_u32(&el.text())),
            "MinWidth" => update_min_opt(&mut out.min_width, parse_positive_u32(&el.text())),
            "MinHeight" => update_min_opt(&mut out.min_height, parse_positive_u32(&el.text())),
            "ColorMode" => push_color_mode_into(&mut out.raw_color_modes, &mut out.supported_color_modes, &el.text()),
            "DocumentFormat" | "DocumentFormatExt" => push_unique_trimmed(&mut out.document_formats, &el.text()),
            "DiscreteResolution" => collect_discrete_dpi(el, &mut out.supported_dpis),
            "XResolutionRange" => collect_range_dpi(el, &mut out.supported_dpis),
            _ => {}
        }
    }
    out.supported_dpis.sort_unstable();
    out.supported_dpis.dedup();
    out
}

fn collect_capabilities_details(root: &craft_xml::El, caps: &mut EsclCapabilities) {
    caps.platen = root.find("PlatenInputCaps").or_else(|| root.find("Platen")).map(parse_source_caps);
    caps.adf_simplex =
        root.find("AdfSimplexInputCaps").or_else(|| root.find("Adf").filter(|adf| adf.find("AdfDuplexInputCaps").is_none())).map(parse_source_caps);
    caps.adf_duplex = root.find("AdfDuplexInputCaps").map(parse_source_caps);

    for el in root.descendants() {
        match el.name.as_str() {
            "MaxWidth" => update_max_opt(&mut caps.max_width, parse_positive_u32(&el.text())),
            "MaxHeight" => update_max_opt(&mut caps.max_height, parse_positive_u32(&el.text())),
            "MinWidth" => update_min_opt(&mut caps.min_width, parse_positive_u32(&el.text())),
            "MinHeight" => update_min_opt(&mut caps.min_height, parse_positive_u32(&el.text())),
            "ColorMode" => push_color_mode_into(&mut caps.raw_color_modes, &mut caps.supported_color_modes, &el.text()),
            "DocumentFormat" | "DocumentFormatExt" => push_unique_trimmed(&mut caps.document_formats, &el.text()),
            "DiscreteResolution" => collect_discrete_dpi(el, &mut caps.supported_dpis),
            "XResolutionRange" => collect_range_dpi(el, &mut caps.supported_dpis),
            _ => {}
        }
    }
    caps.supported_dpis.sort_unstable();
    caps.supported_dpis.dedup();
}

fn parse_positive_u32(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|&v| v > 0)
}

fn update_max_opt(slot: &mut Option<u32>, candidate: Option<u32>) {
    if let Some(v) = candidate {
        *slot = Some(slot.map_or(v, |cur| cur.max(v)));
    }
}

fn update_min_opt(slot: &mut Option<u32>, candidate: Option<u32>) {
    if let Some(v) = candidate {
        *slot = Some(slot.map_or(v, |cur| cur.min(v)));
    }
}

fn push_unique_trimmed(list: &mut Vec<String>, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !list.iter().any(|existing| existing == trimmed) {
        list.push(trimmed.to_owned());
    }
}

fn push_color_mode_into(raw_modes: &mut Vec<String>, mapped_modes: &mut Vec<ColorMode>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    push_unique_trimmed(raw_modes, trimmed);
    let mapped = match trimmed.to_ascii_lowercase().as_str() {
        "rgb24" | "rgb48" => Some(ColorMode::Color),
        "grayscale8" | "grayscale16" => Some(ColorMode::Grayscale),
        "blackandwhite1" => Some(ColorMode::BlackWhite),
        _ => None,
    };
    if let Some(mode) = mapped
        && !mapped_modes.contains(&mode)
    {
        mapped_modes.push(mode);
    }
}

fn collect_discrete_dpi(el: &craft_xml::El, out: &mut Vec<u32>) {
    let dpi = el
        .child("XResolution")
        .and_then(|x| parse_positive_u32(&x.text()))
        .or_else(|| el.child("YResolution").and_then(|y| parse_positive_u32(&y.text())));
    if let Some(v) = dpi
        && v <= 9600
    {
        out.push(v);
    }
}

fn collect_range_dpi(el: &craft_xml::El, out: &mut Vec<u32>) {
    let Some(min_dpi) = el.child("Min").and_then(|m| parse_positive_u32(&m.text())) else {
        return;
    };
    let Some(max_dpi) = el.child("Max").and_then(|m| parse_positive_u32(&m.text())) else {
        return;
    };
    if min_dpi > max_dpi {
        return;
    }
    let step = el.child("Step").and_then(|s| parse_positive_u32(&s.text())).unwrap_or(1);
    for &std_dpi in STANDARD_DPIS {
        if std_dpi >= min_dpi && std_dpi <= max_dpi && (std_dpi - min_dpi) % step == 0 {
            out.push(std_dpi);
        }
    }
    out.push(min_dpi);
    out.push(max_dpi);
}

#[cfg(any(not(target_arch = "wasm32"), test))]
struct EffectiveSourceCaps<'a> {
    supported_dpis: &'a [u32],
    document_formats: &'a [String],
    raw_color_modes: &'a [String],
    max_width: Option<u32>,
    max_height: Option<u32>,
    min_width: Option<u32>,
    min_height: Option<u32>,
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn effective_caps_for_source<'a>(caps: &'a EsclCapabilities, source: ScanSource) -> EffectiveSourceCaps<'a> {
    let sc = caps.caps_for_source(source);
    EffectiveSourceCaps {
        supported_dpis: sc.filter(|s| !s.supported_dpis.is_empty()).map_or(caps.supported_dpis.as_slice(), |s| s.supported_dpis.as_slice()),
        document_formats: sc.filter(|s| !s.document_formats.is_empty()).map_or(caps.document_formats.as_slice(), |s| s.document_formats.as_slice()),
        raw_color_modes: sc.filter(|s| !s.raw_color_modes.is_empty()).map_or(caps.raw_color_modes.as_slice(), |s| s.raw_color_modes.as_slice()),
        max_width: sc.and_then(|s| s.max_width).or(caps.max_width),
        max_height: sc.and_then(|s| s.max_height).or(caps.max_height),
        min_width: sc.and_then(|s| s.min_width).or(caps.min_width),
        min_height: sc.and_then(|s| s.min_height).or(caps.min_height),
    }
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn negotiate_dpi(requested_dpi: u32, caps: Option<&EffectiveSourceCaps<'_>>) -> u32 {
    let base = if requested_dpi == 0 { DEFAULT_FALLBACK_DPI as u32 } else { requested_dpi.clamp(MIN_DPI as u32, MAX_DPI as u32) };
    let Some(c) = caps else {
        return base;
    };
    c.supported_dpis.iter().copied().min_by_key(|&d| d.abs_diff(base)).unwrap_or(base)
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn negotiate_color_mode(requested: ColorMode, caps: Option<&EffectiveSourceCaps<'_>>) -> &'static str {
    let raw_has = |needle: &str| caps.is_some_and(|c| c.raw_color_modes.iter().any(|m| m.eq_ignore_ascii_case(needle)));
    let has_any_raw = caps.is_some_and(|c| !c.raw_color_modes.is_empty());

    match requested {
        ColorMode::Color => {
            if !has_any_raw || raw_has("RGB24") {
                "RGB24"
            } else if raw_has("RGB48") {
                "RGB48"
            } else {
                "RGB24"
            }
        }
        ColorMode::Grayscale => {
            if !has_any_raw || raw_has("Grayscale8") {
                "Grayscale8"
            } else if raw_has("Grayscale16") {
                "Grayscale16"
            } else {
                "Grayscale8"
            }
        }
        ColorMode::BlackWhite => {
            if !has_any_raw || raw_has("BlackAndWhite1") {
                "BlackAndWhite1"
            } else if raw_has("Grayscale8") {
                "Grayscale8"
            } else {
                "BlackAndWhite1"
            }
        }
    }
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn negotiate_document_format(caps: Option<&EffectiveSourceCaps<'_>>, override_fmt: Option<&str>) -> &'static str {
    if let Some(fmt) = override_fmt {
        return match fmt {
            "image/jpeg" => "image/jpeg",
            _ => "image/png",
        };
    }
    if let Some(c) = caps
        && !c.document_formats.is_empty()
    {
        if c.document_formats.iter().any(|f| f.eq_ignore_ascii_case("image/png")) {
            return "image/png";
        }
        if c.document_formats.iter().any(|f| f.eq_ignore_ascii_case("image/jpeg")) {
            return "image/jpeg";
        }
    }
    "image/png"
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn paper_region_300(paper: PaperSize, caps: Option<&EffectiveSourceCaps<'_>>) -> Option<(u32, u32)> {
    let raw = match paper {
        PaperSize::A4 => Some((2480, 3508)),
        PaperSize::Letter => Some((2550, 3300)),
        PaperSize::Legal => Some((2550, 4200)),
        PaperSize::Auto => caps.and_then(|c| c.max_width.zip(c.max_height)),
    };
    raw.map(|(mut w, mut h)| {
        if let Some(c) = caps {
            if let Some(max_w) = c.max_width {
                w = w.min(max_w);
            }
            if let Some(max_h) = c.max_height {
                h = h.min(max_h);
            }
            if let Some(min_w) = c.min_width
                && c.max_width.is_none_or(|mw| min_w <= mw)
            {
                w = w.max(min_w);
            }
            if let Some(min_h) = c.min_height
                && c.max_height.is_none_or(|mh| min_h <= mh)
            {
                h = h.max(min_h);
            }
        }
        (w.max(1), h.max(1))
    })
}

/// Builds an eSCL `<scan:ScanSettings>` XML request payload.
#[cfg(any(not(target_arch = "wasm32"), test))]
fn build_scan_settings_xml(req: &ScanRequest, caps: Option<&EsclCapabilities>, format_override: Option<&str>) -> (String, u32, &'static str) {
    let effective = caps.map(|c| effective_caps_for_source(c, req.source));
    let dpi = negotiate_dpi(req.dpi, effective.as_ref());
    let color = negotiate_color_mode(req.color, effective.as_ref());
    let doc_format = negotiate_document_format(effective.as_ref(), format_override);
    let (input_source, duplex) = match req.source {
        ScanSource::Flatbed => ("Platen", "false"),
        ScanSource::Adf => ("Feeder", "false"),
        ScanSource::Duplex => ("Feeder", "true"),
    };

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<scan:ScanSettings xmlns:scan=\"http://schemas.hp.com/imaging/escl/2011/05/03\" xmlns:pwg=\"http://www.pwg.org/schemas/2010/12/sm\">\n\
  <pwg:Version>2.6</pwg:Version>\n\
  <scan:Intent>Document</scan:Intent>\n",
    );
    if let Some((w, h)) = paper_region_300(req.paper, effective.as_ref()) {
        let _ = write!(
            xml,
            "  <pwg:ScanRegions>\n\
    <pwg:ScanRegion>\n\
      <pwg:Height>{h}</pwg:Height>\n\
      <pwg:ContentRegionUnits>escl:ThreeHundredthsOfAnInch</pwg:ContentRegionUnits>\n\
      <pwg:Width>{w}</pwg:Width>\n\
      <pwg:XOffset>0</pwg:XOffset>\n\
      <pwg:YOffset>0</pwg:YOffset>\n\
    </pwg:ScanRegion>\n\
  </pwg:ScanRegions>\n"
        );
    }
    let _ = write!(
        xml,
        "  <pwg:InputSource>{input_source}</pwg:InputSource>\n\
  <scan:Duplex>{duplex}</scan:Duplex>\n\
  <scan:ColorMode>{color}</scan:ColorMode>\n\
  <pwg:DocumentFormat>{doc_format}</pwg:DocumentFormat>\n\
  <scan:XResolution>{dpi}</scan:XResolution>\n\
  <scan:YResolution>{dpi}</scan:YResolution>\n\
</scan:ScanSettings>\n"
    );
    (xml, dpi, doc_format)
}

/// Converts raw PNG or JPEG eSCL `/NextDocument` bytes into a validated PNG [`ScannedPage`].
pub fn escl_bytes_to_scanned_page(bytes: &[u8], fallback_dpi: f64) -> Result<ScannedPage, ScanError> {
    if bytes.is_empty() {
        return Err(ScanError::Image("eSCL scanner returned empty image bytes".into()));
    }
    if bytes.starts_with(b"%PDF-") {
        return Err(ScanError::Image("eSCL scanner returned PDF instead of raster image (PNG/JPEG)".into()));
    }

    let fallback = clamp_dpi(fallback_dpi, DEFAULT_FALLBACK_DPI);
    if craft_image_codecs::detect(bytes) == Some(craft_image_codecs::Format::Png) {
        let (width, height) = craft_image_codecs::probe_size(bytes).map_err(|e| ScanError::Image(e.to_string()))?;
        validate_pixel_bounds(width, height)?;
        let dpi = resolve_embedded_or_fallback_dpi(bytes, fallback);
        return Ok(ScannedPage { png_bytes: bytes.to_vec(), width, height, dpi, rotation_deg: 0 });
    }

    let img = decode_page_image(bytes)?;
    let dpi = if let Some((dx, _)) = img.meta.dpi
        && dx.is_finite()
        && dx > 0.0
    {
        clamp_dpi(f64::from(dx), fallback)
    } else {
        resolve_embedded_or_fallback_dpi(bytes, fallback)
    };
    encode_page_image(img, dpi)
}

/// Decodes one scanned picture within the page size limits.
pub(crate) fn decode_page_image(bytes: &[u8]) -> Result<craft_image_codecs::Image, ScanError> {
    let limits = craft_image_codecs::Limits::new(MAX_PAGE_SIDE_PX, MAX_PAGE_SIDE_PX, MAX_TOTAL_PIXELS, MAX_DECODED_BYTES);
    let decode_opts = craft_image_codecs::DecodeOptions { keep_orientation: false, limits };
    let img = craft_image_codecs::decode_with(bytes, &decode_opts).map_err(|e| ScanError::Image(e.to_string()))?;
    validate_pixel_bounds(img.width(), img.height())?;
    Ok(img)
}

/// Stores a decoded picture as a PNG page of `dpi`.
pub(crate) fn encode_page_image(mut img: craft_image_codecs::Image, dpi: f64) -> Result<ScannedPage, ScanError> {
    let (width, height) = (img.width(), img.height());
    validate_pixel_bounds(width, height)?;
    img.meta.dpi = Some((dpi as f32, dpi as f32));

    let enc_opts =
        craft_image_codecs::EncodeOptions { png_compression: craft_image_codecs::PngCompression::Fast, embed_metadata: true, ..Default::default() };
    let png_bytes = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &enc_opts).map_err(|e| ScanError::Image(e.to_string()))?;
    Ok(ScannedPage { png_bytes, width, height, dpi, rotation_deg: 0 })
}

fn validate_pixel_bounds(width: u32, height: u32) -> Result<(), ScanError> {
    if width == 0 || height == 0 {
        return Err(ScanError::Image("eSCL page has zero pixel dimensions".into()));
    }
    if width > MAX_PAGE_SIDE_PX || height > MAX_PAGE_SIDE_PX || u64::from(width) * u64::from(height) > MAX_TOTAL_PIXELS {
        return Err(ScanError::Image(format!("eSCL page dimensions {width}x{height} exceed limits")));
    }
    Ok(())
}

fn resolve_embedded_or_fallback_dpi(bytes: &[u8], fallback: f64) -> f64 {
    if let Some((dx, _)) = craft_image_codecs::resolution_probe::file_resolution(bytes)
        && dx.is_finite()
        && dx > 0.0
    {
        return clamp_dpi(f64::from(dx), fallback);
    }
    fallback
}

/// Network eSCL (AirScan) scanner backend using mDNS (`_uscan._tcp.local.`) and/or explicit URLs.
#[derive(Debug, Clone)]
pub struct EsclBackend {
    endpoints: Vec<String>,
    enable_mdns: bool,
    discovery_timeout: Duration,
    transfer_timeout: Duration,
    cached_caps: Arc<Mutex<HashMap<String, EsclCapabilities>>>,
}

impl Default for EsclBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl EsclBackend {
    /// Creates an eSCL backend with bounded mDNS `_uscan._tcp.local.` discovery enabled.
    pub fn new() -> Self {
        Self {
            endpoints: Vec::new(),
            enable_mdns: true,
            discovery_timeout: DISCOVERY_CONNECT_TIMEOUT,
            transfer_timeout: PAGE_TRANSFER_TIMEOUT,
            cached_caps: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Creates an eSCL backend with mDNS disabled (useful for deterministic unit tests and manual IP probing).
    pub fn without_mdns() -> Self {
        Self { enable_mdns: false, ..Self::new() }
    }

    /// Creates an eSCL backend targeting explicit host/IP/URL endpoints (with mDNS disabled).
    pub fn with_endpoints(endpoints: Vec<String>) -> Self {
        Self { endpoints, enable_mdns: false, ..Self::new() }
    }

    /// Enables or disables mDNS `_uscan._tcp.local.` discovery.
    #[must_use]
    pub fn with_mdns(mut self, enabled: bool) -> Self {
        self.enable_mdns = enabled;
        self
    }

    /// Overrides the connect/read timeout used during discovery and capabilities probing.
    #[must_use]
    pub fn with_discovery_timeout(mut self, timeout: Duration) -> Self {
        self.discovery_timeout = timeout;
        self
    }

    /// Overrides the per-page transfer timeout used during `/NextDocument` acquisition.
    #[must_use]
    pub fn with_transfer_timeout(mut self, timeout: Duration) -> Self {
        self.transfer_timeout = timeout;
        self
    }

    /// Returns the configured explicit endpoints.
    pub fn endpoints(&self) -> &[String] {
        &self.endpoints
    }

    /// Probes a single host, IP, or URL (`GET <base>/ScannerCapabilities`) and returns a [`ScanDevice`].
    pub fn probe_endpoint(host_or_url: &str) -> Result<ScanDevice, ScanError> {
        Self::probe_capabilities(host_or_url).map(|(dev, _)| dev)
    }

    /// Probes a single host, IP, or URL (`GET <base>/ScannerCapabilities`) and returns device + capabilities.
    pub fn probe_capabilities(host_or_url: &str) -> Result<(ScanDevice, EsclCapabilities), ScanError> {
        #[cfg(target_arch = "wasm32")]
        {
            let parsed = parse_endpoint_url(host_or_url)?;
            let _ = (parsed.scheme, &parsed.host, &parsed.host_header, parsed.port, &parsed.base_path, &parsed.canonical);
            Err(ScanError::UnsupportedBackend(ScanBackendKind::Escl))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::probe_capabilities(host_or_url, DISCOVERY_CONNECT_TIMEOUT)
        }
    }
}

impl ScanBackend for EsclBackend {
    fn kind(&self) -> ScanBackendKind {
        ScanBackendKind::Escl
    }

    fn discover(&self) -> Result<Vec<ScanDevice>, ScanError> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (&self.endpoints, self.enable_mdns, self.discovery_timeout, self.transfer_timeout, &self.cached_caps);
            Ok(Vec::new())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            Ok(native::discover(self))
        }
    }

    fn scan(&self, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (req, cancel);
            let err = ScanError::UnsupportedBackend(ScanBackendKind::Escl);
            sink(ScanEvent::Error(err.to_string()));
            Err(err)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::scan(self, req, cancel, sink)
        }
    }
}

#[cfg(any(not(target_arch = "wasm32"), test))]
fn device_from_caps(parsed: &ParsedUrl, caps: &EsclCapabilities) -> ScanDevice {
    let name = caps.make_and_model.clone().unwrap_or_else(|| format!("eSCL Scanner ({})", parsed.host));
    ScanDevice { id: parsed.canonical.clone(), name, backend: ScanBackendKind::Escl, supports_adf: caps.has_adf, supports_vendor_ui: false }
}

// ---------------------------------------------------------------------------
// DNS / mDNS wire helpers (pure byte parsing, compiled on native + tests)
// ---------------------------------------------------------------------------

#[cfg(any(not(target_arch = "wasm32"), test))]
mod mdns_wire {
    use std::collections::BTreeMap;
    use std::net::{IpAddr, Ipv6Addr};

    use super::{DEFAULT_ESCL_PATH, normalize_endpoint};

    const MDNS_SERVICE_TYPE: &str = "_uscan._tcp.local";
    const DNS_TYPE_A: u16 = 1;
    const DNS_TYPE_PTR: u16 = 12;
    const DNS_TYPE_TXT: u16 = 16;
    const DNS_TYPE_AAAA: u16 = 28;
    const DNS_TYPE_SRV: u16 = 33;
    const MAX_DNS_JUMPS: usize = 16;
    const MAX_DNS_RECORDS: usize = 256;

    pub(super) fn build_mdns_ptr_query() -> Vec<u8> {
        let mut pkt = Vec::with_capacity(64);
        // Header: ID=0, Flags=0 (standard query), QDCOUNT=1, AN=0, NS=0, AR=0
        pkt.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        for label in ["_uscan", "_tcp", "local"] {
            pkt.push(label.len() as u8);
            pkt.extend_from_slice(label.as_bytes());
        }
        pkt.push(0); // root label
        pkt.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
        pkt.extend_from_slice(&0x8001u16.to_be_bytes()); // QU=1, IN=1
        pkt
    }

    #[derive(Default)]
    pub(super) struct MdnsAccumulator {
        ptrs: Vec<String>,
        srvs: BTreeMap<String, (u16, String)>,
        txts: BTreeMap<String, BTreeMap<String, String>>,
        addrs_v4: BTreeMap<String, std::net::Ipv4Addr>,
        addrs_v6: BTreeMap<String, Ipv6Addr>,
        peer_by_instance: BTreeMap<String, IpAddr>,
    }

    fn read_u16_be(data: &[u8], offset: &mut usize) -> Option<u16> {
        let bytes: [u8; 2] = data.get(*offset..*offset + 2)?.try_into().ok()?;
        *offset += 2;
        Some(u16::from_be_bytes(bytes))
    }

    fn read_dns_name(packet: &[u8], offset: &mut usize) -> Option<String> {
        let mut cur = *offset;
        let mut jumped = false;
        let mut jumps = 0usize;
        let mut out = String::new();

        loop {
            let &len_byte = packet.get(cur)?;
            if len_byte == 0 {
                if !jumped {
                    *offset = cur + 1;
                }
                return Some(out);
            }
            match len_byte & 0xC0 {
                0xC0 => {
                    let &lo = packet.get(cur + 1)?;
                    let ptr = ((usize::from(len_byte & 0x3F)) << 8) | usize::from(lo);
                    if ptr >= packet.len() || jumps >= MAX_DNS_JUMPS {
                        return None;
                    }
                    if !jumped {
                        *offset = cur + 2;
                        jumped = true;
                    }
                    cur = ptr;
                    jumps += 1;
                }
                0x00 => {
                    let llen = usize::from(len_byte);
                    let label = packet.get(cur + 1..cur + 1 + llen)?;
                    if !out.is_empty() {
                        out.push('.');
                    }
                    if out.len().saturating_add(label.len()) > 255 {
                        return None;
                    }
                    out.push_str(&String::from_utf8_lossy(label));
                    cur += 1 + llen;
                }
                _ => return None,
            }
        }
    }

    fn parse_txt_rdata(rdata: &[u8]) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        let mut pos = 0usize;
        while let Some(&len_byte) = rdata.get(pos) {
            pos += 1;
            let len = usize::from(len_byte);
            let Some(entry) = rdata.get(pos..pos + len) else {
                break;
            };
            pos += len;
            let text = String::from_utf8_lossy(entry);
            if let Some((k, v)) = text.split_once('=') {
                map.insert(k.to_ascii_lowercase(), v.to_owned());
            }
        }
        map
    }

    fn parse_mdns_record(packet: &[u8], offset: &mut usize, peer_ip: IpAddr, parsed: &mut MdnsAccumulator) -> Option<()> {
        let rr_name = read_dns_name(packet, offset)?;
        let rtype = read_u16_be(packet, offset)?;
        let _rclass = read_u16_be(packet, offset)?;
        let _ttl_hi = read_u16_be(packet, offset)?;
        let _ttl_lo = read_u16_be(packet, offset)?;
        let rdlen = usize::from(read_u16_be(packet, offset)?);
        let rdata_start = *offset;
        let rdata = packet.get(rdata_start..rdata_start + rdlen)?;
        *offset = rdata_start + rdlen;

        let key = rr_name.to_ascii_lowercase();
        match rtype {
            DNS_TYPE_PTR if key == MDNS_SERVICE_TYPE => {
                let mut ptr_off = rdata_start;
                if let Some(target) = read_dns_name(packet, &mut ptr_off) {
                    parsed.peer_by_instance.entry(target.to_ascii_lowercase()).or_insert(peer_ip);
                    parsed.ptrs.push(target);
                }
            }
            DNS_TYPE_SRV if rdlen >= 6 => {
                let mut srv_off = rdata_start + 4;
                if let Some(port) = read_u16_be(packet, &mut srv_off)
                    && let Some(target) = read_dns_name(packet, &mut srv_off)
                {
                    parsed.peer_by_instance.entry(key.clone()).or_insert(peer_ip);
                    parsed.srvs.insert(key, (port, target.to_ascii_lowercase()));
                }
            }
            DNS_TYPE_TXT => {
                parsed.txts.insert(key, parse_txt_rdata(rdata));
            }
            DNS_TYPE_A => {
                if let Ok(octets) = <[u8; 4]>::try_from(rdata) {
                    parsed.addrs_v4.insert(key, std::net::Ipv4Addr::from(octets));
                }
            }
            DNS_TYPE_AAAA => {
                if let Ok(octets) = <[u8; 16]>::try_from(rdata) {
                    let ip = Ipv6Addr::from(octets);
                    if !ip.is_unspecified() && !ip.is_multicast() {
                        parsed.addrs_v6.insert(key, ip);
                    }
                }
            }
            _ => {}
        }
        Some(())
    }

    pub(super) fn accumulate_mdns_packet(packet: &[u8], peer_ip: IpAddr, acc: &mut MdnsAccumulator) {
        if packet.len() < 12 {
            return;
        }
        let mut off = 2usize;
        let Some(flags) = read_u16_be(packet, &mut off) else {
            return;
        };
        if (flags & 0x8000) == 0 {
            return;
        }
        let (Some(qd), Some(an), Some(ns), Some(ar)) =
            (read_u16_be(packet, &mut off), read_u16_be(packet, &mut off), read_u16_be(packet, &mut off), read_u16_be(packet, &mut off))
        else {
            return;
        };

        for _ in 0..qd.min(64) {
            if read_dns_name(packet, &mut off).is_none() || off + 4 > packet.len() {
                return;
            }
            off += 4;
        }

        let total_rrs = usize::from(an).saturating_add(usize::from(ns)).saturating_add(usize::from(ar)).min(MAX_DNS_RECORDS);
        for _ in 0..total_rrs {
            if off >= packet.len() || parse_mdns_record(packet, &mut off, peer_ip, acc).is_none() {
                break;
            }
        }
    }

    pub(super) fn resolve_mdns_urls(acc: &MdnsAccumulator, fallback_peer_ip: Option<IpAddr>) -> Vec<String> {
        let mut instance_keys: Vec<String> = acc.ptrs.iter().map(|s| s.to_ascii_lowercase()).collect();
        for srv_key in acc.srvs.keys() {
            if srv_key.ends_with(MDNS_SERVICE_TYPE) && !instance_keys.contains(srv_key) {
                instance_keys.push(srv_key.clone());
            }
        }

        let mut urls = Vec::new();
        for inst in instance_keys {
            let Some(&(port, ref target)) = acc.srvs.get(&inst) else {
                continue;
            };
            if port == 0 {
                continue;
            }
            let ip = acc
                .addrs_v4
                .get(target)
                .map(|v4| IpAddr::V4(*v4))
                .or_else(|| acc.addrs_v6.get(target).map(|v6| IpAddr::V6(*v6)))
                .or_else(|| acc.peer_by_instance.get(&inst).copied())
                .or(fallback_peer_ip);
            let Some(ip) = ip else {
                continue;
            };
            let rs = acc.txts.get(&inst).and_then(|t| t.get("rs")).map(String::as_str).unwrap_or("eSCL").trim_matches('/');
            let path = if rs.is_empty() { DEFAULT_ESCL_PATH.to_owned() } else { format!("/{rs}") };
            let host = match ip {
                IpAddr::V4(v4) => v4.to_string(),
                IpAddr::V6(v6) => format!("[{v6}]"),
            };
            let raw = format!("http://{host}:{port}{path}");
            if let Ok(norm) = normalize_endpoint(&raw)
                && !urls.contains(&norm)
            {
                urls.push(norm);
            }
        }
        urls
    }
}

#[cfg(test)]
fn parse_mdns_response(packet: &[u8], peer_ip: IpAddr) -> Vec<String> {
    let mut acc = mdns_wire::MdnsAccumulator::default();
    mdns_wire::accumulate_mdns_packet(packet, peer_ip, &mut acc);
    mdns_wire::resolve_mdns_urls(&acc, Some(peer_ip))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod native {
    use std::collections::HashSet;
    use std::io::{ErrorKind, Read, Write};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::mdns_wire::{MdnsAccumulator, accumulate_mdns_packet, build_mdns_ptr_query, resolve_mdns_urls};
    use super::{
        DISCOVERY_CONNECT_TIMEOUT, DISCOVERY_READ_TIMEOUT, EsclBackend, EsclCapabilities, MAX_IMAGE_BYTES, MAX_XML_BYTES, MDNS_DISCOVERY_TIMEOUT,
        ParsedUrl, Scheme, build_scan_settings_xml, device_from_caps, effective_caps_for_source, escl_bytes_to_scanned_page,
        parse_capabilities_xml_bytes, parse_endpoint_url,
    };
    use crate::pdf::{DEFAULT_FALLBACK_DPI, clamp_dpi};
    use crate::types::{ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest};

    const MAX_HEADER_BYTES: usize = 64 * 1024;
    const READ_POLL_SLICE: Duration = Duration::from_millis(200);
    const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
    const MDNS_PORT: u16 = 5353;
    const BUSY_RETRY_LIMIT: usize = 10;
    const BUSY_RETRY_DELAY: Duration = Duration::from_millis(500);

    #[derive(Clone, Copy)]
    pub(crate) struct HttpTimeouts {
        pub(crate) connect: Duration,
        pub(crate) read: Duration,
    }

    pub(crate) struct HttpRequest<'a> {
        pub(crate) method: &'a str,
        pub(crate) path: &'a str,
        pub(crate) content_type: Option<&'a str>,
        pub(crate) body: &'a [u8],
        pub(crate) max_body: usize,
    }

    pub(crate) struct HttpResponse {
        pub(crate) status: u16,
        pub(crate) headers: Vec<(String, String)>,
        pub(crate) body: Vec<u8>,
    }

    impl HttpResponse {
        pub(crate) fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
        }
    }

    pub(super) fn probe_capabilities_with_cancel(
        host_or_url: &str,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<(ScanDevice, EsclCapabilities), ScanError> {
        let parsed = parse_endpoint_url(host_or_url)?;
        let path = format!("{}/ScannerCapabilities", parsed.base_path);
        let timeouts = HttpTimeouts { connect: timeout, read: DISCOVERY_READ_TIMEOUT.min(timeout) };
        let resp = send_http_request(
            &parsed,
            HttpRequest { method: "GET", path: &path, content_type: None, body: &[], max_body: MAX_XML_BYTES },
            timeouts,
            cancel,
        )?;
        if resp.status != 200 {
            return Err(ScanError::Protocol(format!("GET {path} returned HTTP {}", resp.status)));
        }
        let caps = parse_capabilities_xml_bytes(&resp.body)?;
        let dev = device_from_caps(&parsed, &caps);
        Ok((dev, caps))
    }

    pub(super) fn probe_capabilities(host_or_url: &str, timeout: Duration) -> Result<(ScanDevice, EsclCapabilities), ScanError> {
        probe_capabilities_with_cancel(host_or_url, timeout, None)
    }

    fn try_fetch_capabilities_optional(parsed: &ParsedUrl, timeout: Duration, cancel: &AtomicBool) -> Result<Option<EsclCapabilities>, ScanError> {
        let path = format!("{}/ScannerCapabilities", parsed.base_path);
        let timeouts = HttpTimeouts { connect: timeout, read: DISCOVERY_READ_TIMEOUT.min(timeout) };
        let resp = send_http_request(
            parsed,
            HttpRequest { method: "GET", path: &path, content_type: None, body: &[], max_body: MAX_XML_BYTES },
            timeouts,
            Some(cancel),
        )?;
        if resp.status == 200 {
            return parse_capabilities_xml_bytes(&resp.body).map(Some);
        }
        if matches!(resp.status, 404 | 405 | 501) {
            return Ok(None);
        }
        Err(ScanError::Protocol(format!("GET {path} returned HTTP {}", resp.status)))
    }

    pub(super) fn discover(backend: &EsclBackend) -> Vec<ScanDevice> {
        let mut candidates: Vec<String> = Vec::new();
        let mut seen_urls = HashSet::new();

        for raw in &backend.endpoints {
            if let Ok(norm) = super::normalize_endpoint(raw)
                && seen_urls.insert(norm.clone())
            {
                candidates.push(norm);
            }
        }

        if backend.enable_mdns {
            for url in mdns_discover(MDNS_DISCOVERY_TIMEOUT) {
                if seen_urls.insert(url.clone()) {
                    candidates.push(url);
                }
            }
        }

        if candidates.is_empty() {
            return Vec::new();
        }

        let probed: Vec<Option<(ScanDevice, EsclCapabilities)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = candidates.iter().map(|url| scope.spawn(move || probe_capabilities(url, backend.discovery_timeout).ok())).collect();
            handles.into_iter().map(|h| h.join().ok().flatten()).collect()
        });

        let mut devices = Vec::new();
        let mut cache = backend.cached_caps.lock().ok();
        for item in probed.into_iter().flatten() {
            if let Some(ref mut map) = cache {
                map.insert(item.0.id.clone(), item.1.clone());
            }
            devices.push(item.0);
        }
        devices
    }

    fn mdns_discover(timeout: Duration) -> Vec<String> {
        let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
            return Vec::new();
        };
        let _ = socket.join_multicast_v4(&MDNS_ADDR, &Ipv4Addr::UNSPECIFIED);
        let _ = socket.set_read_timeout(Some(Duration::from_millis(120)));

        let query = build_mdns_ptr_query();
        let dest = SocketAddr::new(IpAddr::V4(MDNS_ADDR), MDNS_PORT);
        if socket.send_to(&query, dest).is_err() {
            return Vec::new();
        }

        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 4096];
        let mut acc = MdnsAccumulator::default();

        loop {
            if Instant::now() >= deadline {
                break;
            }
            match socket.recv_from(&mut buf) {
                Ok((n, peer)) => accumulate_mdns_packet(&buf[..n], peer.ip(), &mut acc),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => continue,
                Err(_) => break,
            }
        }
        resolve_mdns_urls(&acc, None)
    }

    fn resolve_target_endpoint(backend: &EsclBackend, device_id: &str) -> Result<ParsedUrl, ScanError> {
        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return Err(ScanError::DeviceNotFound(device_id.to_owned()));
        }
        for ep in &backend.endpoints {
            if ep == trimmed {
                return parse_endpoint_url(ep);
            }
            if let Ok(parsed) = parse_endpoint_url(ep)
                && parsed.canonical == trimmed
            {
                return Ok(parsed);
            }
        }
        let looks_like_host = trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.parse::<IpAddr>().is_ok()
            || trimmed.parse::<SocketAddr>().is_ok()
            || trimmed.contains('.')
            || trimmed.contains(':')
            || trimmed.eq_ignore_ascii_case("localhost");
        if looks_like_host {
            return parse_endpoint_url(trimmed);
        }
        Err(ScanError::DeviceNotFound(device_id.to_owned()))
    }

    pub(super) fn scan(backend: &EsclBackend, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
        if cancel.load(Ordering::Acquire) {
            sink(ScanEvent::Cancelled);
            return Err(ScanError::Cancelled);
        }
        if req.backend != ScanBackendKind::Escl {
            let err = ScanError::UnsupportedBackend(req.backend);
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }

        let base_url = match resolve_target_endpoint(backend, &req.device_id) {
            Ok(url) => url,
            Err(err) => {
                sink(ScanEvent::Error(err.to_string()));
                return Err(err);
            }
        };

        sink(ScanEvent::Progress { message: format!("Connecting to eSCL scanner {}...", base_url.canonical), fraction: None });

        let mut caps = backend.cached_caps.lock().ok().and_then(|m| m.get(&base_url.canonical).cloned());
        if caps.is_none() {
            match try_fetch_capabilities_optional(&base_url, backend.discovery_timeout, &cancel) {
                Ok(Some(fetched)) => {
                    if let Ok(mut map) = backend.cached_caps.lock() {
                        map.insert(base_url.canonical.clone(), fetched.clone());
                    }
                    caps = Some(fetched);
                }
                Ok(None) => {}
                Err(ScanError::Cancelled) => {
                    sink(ScanEvent::Cancelled);
                    return Err(ScanError::Cancelled);
                }
                Err(err) => {
                    sink(ScanEvent::Error(err.to_string()));
                    return Err(err);
                }
            }
        }
        let (job_path, effective_dpi) = match create_scan_job(backend, &base_url, req, &mut caps, &cancel) {
            Ok(res) => res,
            Err(ScanError::Cancelled) => {
                sink(ScanEvent::Cancelled);
                return Err(ScanError::Cancelled);
            }
            Err(err) => {
                sink(ScanEvent::Error(err.to_string()));
                return Err(err);
            }
        };

        run_job_download_loop(&base_url, &job_path, effective_dpi, backend.transfer_timeout, &cancel, sink)
    }

    fn create_scan_job(
        backend: &EsclBackend,
        base_url: &ParsedUrl,
        req: &ScanRequest,
        caps: &mut Option<EsclCapabilities>,
        cancel: &AtomicBool,
    ) -> Result<(String, f64), ScanError> {
        let jobs_path = format!("{}/ScanJobs", base_url.base_path);
        let timeouts = HttpTimeouts { connect: backend.discovery_timeout, read: backend.transfer_timeout };

        let (xml, dpi, fmt) = build_scan_settings_xml(req, caps.as_ref(), None);
        let resp = send_http_request(
            base_url,
            HttpRequest {
                method: "POST",
                path: &jobs_path,
                content_type: Some("text/xml; charset=utf-8"),
                body: xml.as_bytes(),
                max_body: MAX_XML_BYTES,
            },
            timeouts,
            Some(cancel),
        )?;

        let final_resp = if matches!(resp.status, 400 | 409 | 415) {
            if caps.is_none()
                && let Ok((_, fetched)) = probe_capabilities_with_cancel(&base_url.canonical, backend.discovery_timeout, Some(cancel))
            {
                if let Ok(mut map) = backend.cached_caps.lock() {
                    map.insert(base_url.canonical.clone(), fetched.clone());
                }
                *caps = Some(fetched);
            }
            let jpeg_allowed = caps.as_ref().is_none_or(|c| {
                let eff = effective_caps_for_source(c, req.source);
                eff.document_formats.is_empty() || eff.document_formats.iter().any(|f| f.eq_ignore_ascii_case("image/jpeg"))
            });
            let override_fmt = if fmt == "image/png" && jpeg_allowed { Some("image/jpeg") } else { None };
            let (retry_xml, retry_dpi, _) = build_scan_settings_xml(req, caps.as_ref(), override_fmt);
            let retry = send_http_request(
                base_url,
                HttpRequest {
                    method: "POST",
                    path: &jobs_path,
                    content_type: Some("text/xml; charset=utf-8"),
                    body: retry_xml.as_bytes(),
                    max_body: MAX_XML_BYTES,
                },
                timeouts,
                Some(cancel),
            )?;
            return handle_scan_job_response(base_url, retry, f64::from(retry_dpi));
        } else {
            resp
        };

        handle_scan_job_response(base_url, final_resp, f64::from(dpi))
    }

    fn handle_scan_job_response(base_url: &ParsedUrl, resp: HttpResponse, effective_dpi: f64) -> Result<(String, f64), ScanError> {
        if resp.status == 503 {
            return Err(ScanError::Backend("eSCL scanner is busy (HTTP 503)".into()));
        }
        if !(200..=202).contains(&resp.status) {
            return Err(ScanError::Protocol(format!("POST {}/ScanJobs failed with HTTP {}", base_url.base_path, resp.status)));
        }
        let location = resp.header("Location").ok_or_else(|| ScanError::Protocol("eSCL ScanJobs 201 response missing Location header".into()))?;
        let job_path = resolve_location_path(base_url, location)?;
        Ok((job_path, clamp_dpi(effective_dpi, DEFAULT_FALLBACK_DPI)))
    }

    pub(super) fn resolve_location_path(base_url: &ParsedUrl, location: &str) -> Result<String, ScanError> {
        let loc = location.trim();
        if loc.is_empty() || loc.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(ScanError::Protocol("invalid empty, whitespace, or control-character Location header".into()));
        }
        let lower = loc.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let parsed = parse_endpoint_url_raw_path(loc)?;
            let same_host = parsed.0.eq_ignore_ascii_case(&base_url.host)
                || parsed
                    .0
                    .parse::<IpAddr>()
                    .ok()
                    .zip(resolve_socket_addrs(&base_url.host, base_url.port).ok())
                    .is_some_and(|(loc_ip, addrs)| addrs.iter().any(|a| a.ip() == loc_ip));
            if !same_host || parsed.1 != base_url.port {
                return Err(ScanError::Protocol(format!("eSCL Location header redirected to unexpected host `{loc}`")));
            }
            return Ok(parsed.2.trim_end_matches('/').to_owned());
        }
        if loc.starts_with('/') {
            return Ok(loc.trim_end_matches('/').to_owned());
        }
        let clean = loc.trim_matches('/');
        if clean.starts_with("ScanJobs/") || clean.starts_with("eSCL/") {
            if clean.starts_with("eSCL/") {
                return Ok(format!("/{clean}"));
            }
            return Ok(format!("{}/{clean}", base_url.base_path));
        }
        Ok(format!("{}/ScanJobs/{clean}", base_url.base_path))
    }

    fn parse_endpoint_url_raw_path(url: &str) -> Result<(String, u16, String), ScanError> {
        if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(ScanError::Protocol("Location URL contains invalid whitespace or control characters".into()));
        }
        let (scheme, rest) = url.split_once("://").ok_or_else(|| ScanError::Protocol("missing scheme".into()))?;
        let default_port = match scheme.to_ascii_lowercase().as_str() {
            "http" => 80,
            "https" => 443,
            _ => return Err(ScanError::Protocol(format!("unsupported Location scheme `{scheme}`"))),
        };
        let (auth, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (host, port_opt) = super::parse_authority(auth)?;
        Ok((host, port_opt.unwrap_or(default_port), format!("/{path}")))
    }

    fn run_job_download_loop(
        base_url: &ParsedUrl,
        job_path: &str,
        effective_dpi: f64,
        transfer_timeout: Duration,
        cancel: &AtomicBool,
        sink: &dyn Fn(ScanEvent),
    ) -> Result<(), ScanError> {
        let mut page_count = 0usize;
        let next_doc_path = format!("{job_path}/NextDocument");
        let timeouts = HttpTimeouts { connect: DISCOVERY_CONNECT_TIMEOUT, read: transfer_timeout };

        loop {
            if cancel.load(Ordering::Acquire) {
                delete_job_best_effort(base_url, job_path);
                sink(ScanEvent::Cancelled);
                return Err(ScanError::Cancelled);
            }

            sink(ScanEvent::Progress { message: format!("Acquiring eSCL page {}...", page_count + 1), fraction: None });

            let resp = match fetch_next_document_with_busy_retry(base_url, &next_doc_path, timeouts, cancel) {
                Ok(r) => r,
                Err(ScanError::Cancelled) => {
                    delete_job_best_effort(base_url, job_path);
                    sink(ScanEvent::Cancelled);
                    return Err(ScanError::Cancelled);
                }
                Err(err) => {
                    delete_job_best_effort(base_url, job_path);
                    sink(ScanEvent::Error(err.to_string()));
                    return Err(err);
                }
            };

            match resp.status {
                200 => match escl_bytes_to_scanned_page(&resp.body, effective_dpi) {
                    Ok(page) => {
                        page_count = page_count.saturating_add(1);
                        sink(ScanEvent::Page(page));
                        if cancel.load(Ordering::Acquire) {
                            delete_job_best_effort(base_url, job_path);
                            sink(ScanEvent::Cancelled);
                            return Err(ScanError::Cancelled);
                        }
                    }
                    Err(err) => {
                        delete_job_best_effort(base_url, job_path);
                        sink(ScanEvent::Error(err.to_string()));
                        return Err(err);
                    }
                },
                404 => break,
                410 => {
                    let err = ScanError::Backend("eSCL scan job disappeared on scanner (HTTP 410)".into());
                    sink(ScanEvent::Error(err.to_string()));
                    return Err(err);
                }
                status => {
                    delete_job_best_effort(base_url, job_path);
                    let err = ScanError::Protocol(format!("GET {next_doc_path} returned unexpected HTTP {status}"));
                    sink(ScanEvent::Error(err.to_string()));
                    return Err(err);
                }
            }
        }

        if cancel.load(Ordering::Acquire) {
            delete_job_best_effort(base_url, job_path);
            sink(ScanEvent::Cancelled);
            return Err(ScanError::Cancelled);
        }

        sink(ScanEvent::Done { pages: page_count });
        Ok(())
    }

    fn fetch_next_document_with_busy_retry(
        base_url: &ParsedUrl,
        next_doc_path: &str,
        timeouts: HttpTimeouts,
        cancel: &AtomicBool,
    ) -> Result<HttpResponse, ScanError> {
        for attempt in 0..=BUSY_RETRY_LIMIT {
            let resp = send_http_request(
                base_url,
                HttpRequest { method: "GET", path: next_doc_path, content_type: None, body: &[], max_body: MAX_IMAGE_BYTES },
                timeouts,
                Some(cancel),
            )?;
            if resp.status != 503 || attempt == BUSY_RETRY_LIMIT {
                if resp.status == 503 {
                    return Err(ScanError::Backend("eSCL scanner remained busy on NextDocument (HTTP 503)".into()));
                }
                return Ok(resp);
            }
            if !sleep_unless_cancelled(BUSY_RETRY_DELAY, cancel) {
                return Err(ScanError::Cancelled);
            }
        }
        Err(ScanError::Backend("eSCL scanner remained busy on NextDocument".into()))
    }

    pub(crate) fn sleep_unless_cancelled(duration: Duration, cancel: &AtomicBool) -> bool {
        let mut remaining = duration;
        let step = Duration::from_millis(50);
        while !remaining.is_zero() {
            if cancel.load(Ordering::Acquire) {
                return false;
            }
            let slice = remaining.min(step);
            std::thread::sleep(slice);
            remaining = remaining.saturating_sub(slice);
        }
        !cancel.load(Ordering::Acquire)
    }

    fn delete_job_best_effort(base_url: &ParsedUrl, job_path: &str) {
        let timeouts = HttpTimeouts { connect: DISCOVERY_CONNECT_TIMEOUT, read: DISCOVERY_READ_TIMEOUT };
        let _ = send_http_request(
            base_url,
            HttpRequest { method: "DELETE", path: job_path, content_type: None, body: &[], max_body: MAX_XML_BYTES },
            timeouts,
            None,
        );
    }

    fn resolve_socket_addrs(host: &str, port: u16) -> Result<Vec<SocketAddr>, ScanError> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs().map_err(|e| ScanError::Io(format!("resolving {host}:{port}: {e}")))?.collect();
        if addrs.is_empty() {
            return Err(ScanError::Io(format!("no IP addresses resolved for {host}:{port}")));
        }
        Ok(addrs)
    }

    fn connect_with_timeout(url: &ParsedUrl, timeout: Duration, cancel: Option<&AtomicBool>) -> Result<TcpStream, ScanError> {
        if url.scheme == Scheme::Https {
            return Err(ScanError::Protocol("HTTPS eSCL endpoints are not supported yet; use HTTP or scanner IP address".into()));
        }
        let addrs = resolve_socket_addrs(&url.host, url.port)?;
        let deadline = Instant::now() + timeout;
        let mut last_err = None;

        for addr in addrs {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(ScanError::Cancelled);
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(&addr, rem) {
                Ok(stream) => return Ok(stream),
                Err(err) => last_err = Some(err),
            }
        }

        let detail = last_err.map_or_else(|| "connect timed out".to_owned(), |e| e.to_string());
        Err(ScanError::Io(format!("connecting to {}: {detail}", url.canonical)))
    }

    pub(crate) fn send_http_request(
        url: &ParsedUrl,
        req: HttpRequest<'_>,
        timeouts: HttpTimeouts,
        cancel: Option<&AtomicBool>,
    ) -> Result<HttpResponse, ScanError> {
        if req.path.is_empty() || !req.path.starts_with('/') || req.path.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(ScanError::Protocol("HTTP request path contains invalid whitespace or control characters".into()));
        }
        let mut stream = connect_with_timeout(url, timeouts.connect, cancel)?;
        let _ = stream.set_write_timeout(Some(timeouts.connect));
        let _ = stream.set_read_timeout(Some(READ_POLL_SLICE));

        let mut head = format!(
            "{} {} HTTP/1.1\r\n\
             Host: {}\r\n\
             User-Agent: HammerPDF-eSCL/1.0\r\n\
             Accept: */*\r\n\
             Connection: close\r\n",
            req.method, req.path, url.host_header
        );
        if let Some(ct) = req.content_type {
            head.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        if !req.body.is_empty() || req.method == "POST" {
            head.push_str(&format!("Content-Length: {}\r\n", req.body.len()));
        }
        head.push_str("\r\n");

        write_all_checked(&mut stream, head.as_bytes())?;
        if !req.body.is_empty() {
            write_all_checked(&mut stream, req.body)?;
        }
        let _ = stream.flush();

        read_http_response(&mut stream, timeouts.read, req.max_body, cancel)
    }

    fn write_all_checked(stream: &mut TcpStream, mut data: &[u8]) -> Result<(), ScanError> {
        while !data.is_empty() {
            match stream.write(data) {
                Ok(0) => return Err(ScanError::Io("HTTP socket closed while writing request".into())),
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(ScanError::Io(format!("writing HTTP request: {e}"))),
            }
        }
        Ok(())
    }

    fn read_http_response(
        stream: &mut TcpStream,
        timeout: Duration,
        max_body: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<HttpResponse, ScanError> {
        let deadline = Instant::now() + timeout;
        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];

        let (header_end, delim_len) = loop {
            if let Some((pos, len)) = find_header_end(&raw) {
                break (pos, len);
            }
            if raw.len() >= MAX_HEADER_BYTES {
                return Err(ScanError::Protocol("HTTP response headers exceeded 64 KiB limit".into()));
            }
            let n = read_chunk_with_cancel(stream, &mut buf, deadline, cancel)?;
            if n == 0 {
                return Err(ScanError::Protocol("unexpected EOF before HTTP headers completed".into()));
            }
            raw.extend_from_slice(&buf[..n]);
        };

        let header_bytes = &raw[..header_end];
        let body_start = raw[header_end + delim_len..].to_vec();
        let (status, headers) = parse_status_and_headers(header_bytes)?;
        let resp = HttpResponse { status, headers, body: Vec::new() };

        let body = if matches!(status, 204 | 304) || (100..200).contains(&status) {
            Vec::new()
        } else if is_chunked(&resp) {
            read_chunked_body(stream, body_start, deadline, max_body, cancel)?
        } else if let Some(len) = content_length(&resp)? {
            if len > max_body {
                return Err(ScanError::Protocol(format!("HTTP Content-Length {len} exceeds {max_body}-byte limit")));
            }
            read_exact_len_body(stream, body_start, len, deadline, cancel)?
        } else {
            read_eof_body(stream, body_start, deadline, max_body, cancel)?
        };

        Ok(HttpResponse { status: resp.status, headers: resp.headers, body })
    }

    fn read_chunk_with_cancel(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant, cancel: Option<&AtomicBool>) -> Result<usize, ScanError> {
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Err(ScanError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(ScanError::Io("HTTP response read timed out".into()));
            }
            match stream.read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => continue,
                Err(e) => return Err(ScanError::Io(format!("reading HTTP response: {e}"))),
            }
        }
    }

    fn find_header_end(raw: &[u8]) -> Option<(usize, usize)> {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            return Some((pos, 4));
        }
        raw.windows(2).position(|w| w == b"\n\n").map(|pos| (pos, 2))
    }

    fn parse_status_and_headers(header_bytes: &[u8]) -> Result<(u16, Vec<(String, String)>), ScanError> {
        let text = std::str::from_utf8(header_bytes).map_err(|_| ScanError::Protocol("HTTP headers contain non-UTF-8 bytes".into()))?;
        let mut lines = text.lines();
        let status_line = lines.next().ok_or_else(|| ScanError::Protocol("missing HTTP status line".into()))?;
        let mut parts = status_line.split_whitespace();
        let proto = parts.next().unwrap_or_default();
        if !proto.starts_with("HTTP/") {
            return Err(ScanError::Protocol(format!("invalid HTTP status line `{status_line}`")));
        }
        let code_str = parts.next().ok_or_else(|| ScanError::Protocol(format!("missing status code in `{status_line}`")))?;
        let status = code_str.parse::<u16>().map_err(|_| ScanError::Protocol(format!("invalid status code `{code_str}`")))?;

        let mut headers = Vec::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
        Ok((status, headers))
    }

    fn is_chunked(resp: &HttpResponse) -> bool {
        resp.header("Transfer-Encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    }

    fn content_length(resp: &HttpResponse) -> Result<Option<usize>, ScanError> {
        let Some(val) = resp.header("Content-Length") else {
            return Ok(None);
        };
        let len = val.parse::<usize>().map_err(|_| ScanError::Protocol(format!("invalid Content-Length `{val}`")))?;
        Ok(Some(len))
    }

    fn read_exact_len_body(
        stream: &mut TcpStream,
        mut body: Vec<u8>,
        expected: usize,
        deadline: Instant,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, ScanError> {
        let mut buf = [0u8; 8192];
        while body.len() < expected {
            let n = read_chunk_with_cancel(stream, &mut buf, deadline, cancel)?;
            if n == 0 {
                return Err(ScanError::Protocol(format!("unexpected EOF: got {} of {expected} body bytes", body.len())));
            }
            body.extend_from_slice(&buf[..n]);
        }
        body.truncate(expected);
        Ok(body)
    }

    fn read_eof_body(
        stream: &mut TcpStream,
        mut body: Vec<u8>,
        deadline: Instant,
        max_body: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, ScanError> {
        if body.len() > max_body {
            return Err(ScanError::Protocol(format!("HTTP body exceeds {max_body}-byte limit")));
        }
        let mut buf = [0u8; 8192];
        loop {
            let n = read_chunk_with_cancel(stream, &mut buf, deadline, cancel)?;
            if n == 0 {
                return Ok(body);
            }
            if body.len().saturating_add(n) > max_body {
                return Err(ScanError::Protocol(format!("HTTP body exceeds {max_body}-byte limit")));
            }
            body.extend_from_slice(&buf[..n]);
        }
    }

    fn read_chunked_body(
        stream: &mut TcpStream,
        mut pending: Vec<u8>,
        deadline: Instant,
        max_body: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, ScanError> {
        const MAX_CHUNK_HEADER_BYTES: usize = 4096;
        let mut out = Vec::new();
        let mut cursor = 0usize;
        let mut buf = [0u8; 8192];

        loop {
            let size_line_end = loop {
                if let Some((pos, delim_len)) = find_line_end(&pending[cursor..]) {
                    if pos > MAX_CHUNK_HEADER_BYTES {
                        return Err(ScanError::Protocol("HTTP chunk size line exceeded 4 KiB limit".into()));
                    }
                    break (cursor + pos, delim_len);
                }
                if pending.len().saturating_sub(cursor) >= MAX_CHUNK_HEADER_BYTES {
                    return Err(ScanError::Protocol("HTTP chunk size line exceeded 4 KiB limit".into()));
                }
                let n = read_chunk_with_cancel(stream, &mut buf, deadline, cancel)?;
                if n == 0 {
                    return Err(ScanError::Protocol("unexpected EOF reading chunked HTTP size".into()));
                }
                pending.extend_from_slice(&buf[..n]);
            };

            let line_str =
                std::str::from_utf8(&pending[cursor..size_line_end.0]).map_err(|_| ScanError::Protocol("non-UTF-8 chunk size line".into()))?;
            let hex_part = line_str.split(';').next().unwrap_or_default().trim();
            let chunk_size = usize::from_str_radix(hex_part, 16).map_err(|_| ScanError::Protocol(format!("invalid HTTP chunk size `{hex_part}`")))?;
            cursor = size_line_end.0 + size_line_end.1;

            if chunk_size == 0 {
                break;
            }
            if out.len().saturating_add(chunk_size) > max_body {
                return Err(ScanError::Protocol(format!("chunked HTTP body exceeds {max_body}-byte limit")));
            }

            let needed = cursor + chunk_size + 1;
            while pending.len() < needed {
                let n = read_chunk_with_cancel(stream, &mut buf, deadline, cancel)?;
                if n == 0 {
                    return Err(ScanError::Protocol("unexpected EOF inside HTTP chunk payload".into()));
                }
                pending.extend_from_slice(&buf[..n]);
            }

            out.extend_from_slice(&pending[cursor..cursor + chunk_size]);
            cursor += chunk_size;
            if pending.get(cursor) == Some(&b'\r') {
                while pending.len() < cursor + 2 {
                    let n = read_chunk_with_cancel(stream, &mut buf, deadline, cancel)?;
                    if n == 0 {
                        return Err(ScanError::Protocol("unexpected EOF after HTTP chunk CR".into()));
                    }
                    pending.extend_from_slice(&buf[..n]);
                }
                if pending.get(cursor + 1) != Some(&b'\n') {
                    return Err(ScanError::Protocol("missing LF after CR in HTTP chunk".into()));
                }
                cursor += 2;
            } else if pending.get(cursor) == Some(&b'\n') {
                cursor += 1;
            } else {
                return Err(ScanError::Protocol("missing line terminator after HTTP chunk payload".into()));
            }
            if cursor > 65536 {
                pending.drain(..cursor);
                cursor = 0;
            }
        }
        Ok(out)
    }

    fn find_line_end(slice: &[u8]) -> Option<(usize, usize)> {
        if let Some(pos) = slice.windows(2).position(|w| w == b"\r\n") {
            return Some((pos, 2));
        }
        slice.iter().position(|&b| b == b'\n').map(|pos| (pos, 1))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, TcpListener};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::mdns_wire::build_mdns_ptr_query;
    use super::{EsclBackend, build_scan_settings_xml, normalize_endpoint, parse_capabilities_xml, parse_mdns_response};
    use crate::manager::ScanManager;
    use crate::mock::MockBackend;
    use crate::pdf::{DEFAULT_FALLBACK_DPI, pages_to_pdf_bytes};
    use crate::types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanError, ScanEvent, ScanRequest, ScanSource};

    const CANON_CAPABILITIES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
  <pwg:Version>2.63</pwg:Version>
  <pwg:MakeAndModel>Canon G3010 series</pwg:MakeAndModel>
  <pwg:SerialNumber>CNG3010-001</pwg:SerialNumber>
  <scan:UUID>12345678-1234-5678-9abc-def012345678</scan:UUID>
  <scan:Platen>
    <scan:PlatenInputCaps>
      <scan:MinWidth>16</scan:MinWidth>
      <scan:MaxWidth>2550</scan:MaxWidth>
      <scan:MinHeight>16</scan:MinHeight>
      <scan:MaxHeight>3508</scan:MaxHeight>
      <scan:SettingProfiles>
        <scan:SettingProfile>
          <scan:ColorModes>
            <scan:ColorMode>RGB24</scan:ColorMode>
            <scan:ColorMode>Grayscale8</scan:ColorMode>
            <scan:ColorMode>BlackAndWhite1</scan:ColorMode>
          </scan:ColorModes>
          <scan:DocumentFormats>
            <pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat>
            <pwg:DocumentFormat>image/png</pwg:DocumentFormat>
            <pwg:DocumentFormat>application/pdf</pwg:DocumentFormat>
          </scan:DocumentFormats>
          <scan:SupportedResolutions>
            <scan:DiscreteResolutions>
              <scan:DiscreteResolution>
                <scan:XResolution>75</scan:XResolution>
                <scan:YResolution>75</scan:YResolution>
              </scan:DiscreteResolution>
              <scan:DiscreteResolution>
                <scan:XResolution>150</scan:XResolution>
                <scan:YResolution>150</scan:YResolution>
              </scan:DiscreteResolution>
              <scan:DiscreteResolution>
                <scan:XResolution>300</scan:XResolution>
                <scan:YResolution>300</scan:YResolution>
              </scan:DiscreteResolution>
              <scan:DiscreteResolution>
                <scan:XResolution>600</scan:XResolution>
                <scan:YResolution>600</scan:YResolution>
              </scan:DiscreteResolution>
              <scan:DiscreteResolution>
                <scan:XResolution>1200</scan:XResolution>
                <scan:YResolution>1200</scan:YResolution>
              </scan:DiscreteResolution>
            </scan:DiscreteResolutions>
          </scan:SupportedResolutions>
        </scan:SettingProfile>
      </scan:SettingProfiles>
    </scan:PlatenInputCaps>
  </scan:Platen>
  <scan:Adf>
    <scan:AdfSimplexInputCaps>
      <scan:MinWidth>16</scan:MinWidth>
      <scan:MaxWidth>2550</scan:MaxWidth>
      <scan:MinHeight>16</scan:MinHeight>
      <scan:MaxHeight>4200</scan:MaxHeight>
      <scan:SettingProfiles>
        <scan:SettingProfile>
          <scan:ColorModes>
            <scan:ColorMode>RGB24</scan:ColorMode>
            <scan:ColorMode>Grayscale8</scan:ColorMode>
          </scan:ColorModes>
          <scan:DocumentFormats>
            <pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat>
          </scan:DocumentFormats>
          <scan:SupportedResolutions>
            <scan:DiscreteResolutions>
              <scan:DiscreteResolution>
                <scan:XResolution>300</scan:XResolution>
                <scan:YResolution>300</scan:YResolution>
              </scan:DiscreteResolution>
            </scan:DiscreteResolutions>
          </scan:SupportedResolutions>
        </scan:SettingProfile>
      </scan:SettingProfiles>
    </scan:AdfSimplexInputCaps>
  </scan:Adf>
</scan:ScannerCapabilities>"#;

    fn sample_image(format: craft_image_codecs::Format, width: u32, height: u32, dpi: f32) -> Vec<u8> {
        let pixels = vec![225u8; (width as usize) * (height as usize) * 3];
        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Rgb, pixels).unwrap();
        img.meta.dpi = Some((dpi, dpi));
        let opts = craft_image_codecs::EncodeOptions {
            png_compression: craft_image_codecs::PngCompression::Fast,
            embed_metadata: true,
            ..Default::default()
        };
        craft_image_codecs::encode(&img, format, &opts).unwrap()
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> (String, String, Vec<u8>) {
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end;
        loop {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF reading mock HTTP request");
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let header_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let mut lines = header_str.lines();
        let request_line = lines.next().unwrap_or_default().to_owned();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_owned();
        let path = parts.next().unwrap_or_default().to_owned();
        let content_len = lines
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case("Content-Length"))
            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = raw[header_end..].to_vec();
        while body.len() < content_len {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
        }
        body.truncate(content_len);
        (method, path, body)
    }

    fn send_http_response(stream: &mut std::net::TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
        let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        if !body.is_empty() {
            stream.write_all(body).unwrap();
        }
        stream.flush().unwrap();
    }

    fn encode_dns_labels(labels: &[&str], out: &mut Vec<u8>) {
        for l in labels {
            out.push(l.len() as u8);
            out.extend_from_slice(l.as_bytes());
        }
        out.push(0);
    }

    struct MockServer {
        addr: std::net::SocketAddr,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl MockServer {
        fn start<F>(mut handler: F) -> Self
        where
            F: FnMut(std::net::TcpStream) + Send + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_srv = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                while !stop_srv.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            handler(stream);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self { addr, stop, handle: Some(handle) }
        }

        fn base_url(&self) -> String {
            format!("http://{}/eSCL", self.addr)
        }

        fn stop(mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    #[test]
    fn test_escl_parse_capabilities_xml() {
        let caps = parse_capabilities_xml(CANON_CAPABILITIES_XML).unwrap();
        assert_eq!(caps.make_and_model.as_deref(), Some("Canon G3010 series"));
        assert_eq!(caps.serial_number.as_deref(), Some("CNG3010-001"));
        assert_eq!(caps.version.as_deref(), Some("2.63"));
        assert!(caps.has_platen);
        assert!(caps.has_adf);
        assert!(!caps.has_duplex);
        assert_eq!(caps.supported_dpis, vec![75, 150, 300, 600, 1200]);
        assert_eq!(caps.supported_color_modes, vec![ColorMode::Color, ColorMode::Grayscale, ColorMode::BlackWhite]);
        assert!(caps.document_formats.iter().any(|f| f == "image/png"));
        assert!(caps.document_formats.iter().any(|f| f == "image/jpeg"));
        assert_eq!(caps.max_width, Some(2550));
        assert_eq!(caps.max_height, Some(4200));

        let duplex_xml = r#"<ScannerCapabilities>
          <MakeAndModel>Duplex ADF Scanner</MakeAndModel>
          <Adf><AdfDuplexInputCaps>
            <SupportedResolutions><XResolutionRange><Min>100</Min><Max>600</Max><Step>50</Step></XResolutionRange></SupportedResolutions>
          </AdfDuplexInputCaps></Adf>
        </ScannerCapabilities>"#;
        let duplex_caps = parse_capabilities_xml(duplex_xml).unwrap();
        assert!(duplex_caps.has_adf);
        assert!(duplex_caps.has_duplex);
        assert!(!duplex_caps.has_platen);
        assert_eq!(duplex_caps.supported_dpis, vec![100, 150, 200, 300, 600]);
    }

    #[test]
    fn test_escl_malformed_xml_returns_clean_error() {
        for bad in [
            "",
            "not xml at all",
            "<ScannerCapabilities><Platen>",
            "<ScannerCapabilities><Platen></Adf></ScannerCapabilities>",
            "<html><body>404</body></html>",
            "<!DOCTYPE foo [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]><ScannerCapabilities/>",
        ] {
            let res = parse_capabilities_xml(bad);
            assert!(matches!(res, Err(ScanError::Protocol(_))), "expected Protocol error for `{bad}`, got {res:?}");
        }
    }

    #[test]
    fn test_escl_endpoint_normalization() {
        assert_eq!(normalize_endpoint("192.168.1.203").unwrap(), "http://192.168.1.203/eSCL");
        assert_eq!(normalize_endpoint("192.168.1.203:8080").unwrap(), "http://192.168.1.203:8080/eSCL");
        assert_eq!(normalize_endpoint("http://192.168.1.203/").unwrap(), "http://192.168.1.203/eSCL");
        assert_eq!(normalize_endpoint("http://192.168.1.203/eSCL/").unwrap(), "http://192.168.1.203/eSCL");
        assert_eq!(normalize_endpoint("http://192.168.1.203/eSCL/ScannerCapabilities").unwrap(), "http://192.168.1.203/eSCL");
        assert_eq!(normalize_endpoint("[::1]:8080").unwrap(), "http://[::1]:8080/eSCL");
        assert_eq!(normalize_endpoint("::1").unwrap(), "http://[::1]/eSCL");
        assert_eq!(normalize_endpoint("https://192.168.1.203/eSCL").unwrap(), "https://192.168.1.203/eSCL");
        assert!(matches!(normalize_endpoint(""), Err(ScanError::InvalidInput(_))));
        assert!(matches!(normalize_endpoint("ftp://192.168.1.203"), Err(ScanError::InvalidInput(_))));
        assert!(matches!(normalize_endpoint("192.168.1.203\r\nBad: header"), Err(ScanError::InvalidInput(_))));
        assert!(matches!(EsclBackend::probe_endpoint("https://192.168.1.203/eSCL"), Err(ScanError::Protocol(_))));
    }

    #[test]
    fn test_escl_unreachable_host_times_out_under_2_5s() {
        let closed_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let refused_url = format!("http://127.0.0.1:{closed_port}/eSCL");
        let blackhole_backend = EsclBackend::with_endpoints(vec!["192.0.2.1".into(), refused_url.clone()]);

        let mut mgr = ScanManager::new();
        mgr.register(blackhole_backend);
        mgr.register(MockBackend::new());

        let started = Instant::now();
        let devices = mgr.discover_all();
        let elapsed = started.elapsed();

        assert!(elapsed < Duration::from_millis(2500), "unreachable eSCL discovery took too long: {elapsed:?}");
        assert!(devices.iter().any(|d| d.backend == ScanBackendKind::Mock), "MockBackend should not be blocked by dead eSCL host");
        assert!(!devices.iter().any(|d| d.backend == ScanBackendKind::Escl));

        let probe_err = EsclBackend::probe_endpoint(&refused_url);
        assert!(matches!(probe_err, Err(ScanError::Io(_))), "expected Io error probing refused port, got {probe_err:?}");
    }

    #[test]
    fn test_escl_scan_job_against_local_mock_http_server() {
        let png = sample_image(craft_image_codecs::Format::Png, 32, 48, 300.0);
        let seen_requests = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_for_server = Arc::clone(&seen_requests);
        let mut next_doc_calls_job1 = 0u32;
        let mut post_count = 0u32;

        let server = MockServer::start(move |mut stream| {
            let (method, path, body) = read_http_request(&mut stream);
            seen_for_server.lock().unwrap().push((method.clone(), path.clone()));
            match (method.as_str(), path.as_str()) {
                ("GET", "/eSCL/ScannerCapabilities") => {
                    send_http_response(&mut stream, "200 OK", &[("Content-Type", "text/xml")], CANON_CAPABILITIES_XML.as_bytes());
                }
                ("POST", "/eSCL/ScanJobs") => {
                    let req_xml = String::from_utf8_lossy(&body);
                    assert!(req_xml.contains("ScanSettings"), "expected ScanSettings XML, got: {req_xml}");
                    post_count += 1;
                    let loc = format!("/eSCL/ScanJobs/{post_count}");
                    send_http_response(&mut stream, "201 Created", &[("Location", &loc)], &[]);
                }
                ("GET", "/eSCL/ScanJobs/1/NextDocument") => {
                    next_doc_calls_job1 += 1;
                    if next_doc_calls_job1 == 1 {
                        send_http_response(&mut stream, "200 OK", &[("Content-Type", "image/png")], &png);
                    } else {
                        send_http_response(&mut stream, "404 Not Found", &[], &[]);
                    }
                }
                ("GET", "/eSCL/ScanJobs/2/NextDocument") => {
                    send_http_response(&mut stream, "200 OK", &[("Content-Type", "image/png")], &png);
                }
                ("DELETE", "/eSCL/ScanJobs/2") => {
                    send_http_response(&mut stream, "200 OK", &[], &[]);
                }
                _ => {
                    send_http_response(&mut stream, "404 Not Found", &[], &[]);
                }
            }
        });
        let base_url = server.base_url();

        let backend = EsclBackend::with_endpoints(vec![base_url.clone()]);
        let discovered = backend.discover().unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].backend, ScanBackendKind::Escl);
        assert_eq!(discovered[0].id, base_url);
        assert!(discovered[0].name.contains("Canon G3010"));
        assert!(discovered[0].supports_adf);

        // Run #1: full scan emitting Page + Done
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req = ScanRequest {
            device_id: base_url,
            backend: ScanBackendKind::Escl,
            source: ScanSource::Flatbed,
            color: ColorMode::Color,
            dpi: 300,
            paper: PaperSize::A4,
            show_vendor_ui: false,
            fast: false,
        };
        backend.scan(&req, Arc::new(AtomicBool::new(false)), &|ev| sink.lock().unwrap().push(ev)).unwrap();

        let captured = events.lock().unwrap().clone();
        let pages: Vec<_> = captured
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Page(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(pages.len(), 1);
        assert_eq!((pages[0].width, pages[0].height), (32, 48));
        assert!(matches!(captured.last(), Some(ScanEvent::Done { pages: 1 })));
        let pdf = pages_to_pdf_bytes(&pages, DEFAULT_FALLBACK_DPI).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));

        // Run #2: mid-scan cancellation sends DELETE /eSCL/ScanJobs/2
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel_flag);
        let cancel_events = Arc::new(Mutex::new(Vec::new()));
        let cancel_sink = Arc::clone(&cancel_events);
        let cancel_res = backend.scan(&req, cancel_flag, &move |ev| {
            if matches!(ev, ScanEvent::Page(_)) {
                cancel_trigger.store(true, Ordering::Release);
            }
            cancel_sink.lock().unwrap().push(ev);
        });
        assert_eq!(cancel_res, Err(ScanError::Cancelled));
        assert!(matches!(cancel_events.lock().unwrap().last(), Some(ScanEvent::Cancelled)));

        server.stop();
        let reqs = seen_requests.lock().unwrap();
        assert!(reqs.iter().any(|(m, p)| m == "DELETE" && p == "/eSCL/ScanJobs/2"), "expected DELETE on cancel, got: {reqs:?}");
    }

    #[test]
    fn test_escl_jpeg_response_converts_to_valid_png_and_chunked_encoding() {
        let jpeg = sample_image(craft_image_codecs::Format::Jpeg, 40, 60, 150.0);
        let caps_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
  <pwg:Version>2.5</pwg:Version>
  <pwg:MakeAndModel>Canon JPEG-Only Scanner</pwg:MakeAndModel>
  <scan:Platen>
    <scan:PlatenInputCaps>
      <scan:SettingProfiles>
        <scan:SettingProfile>
          <scan:ColorModes><scan:ColorMode>RGB24</scan:ColorMode></scan:ColorModes>
          <scan:DocumentFormats><pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat></scan:DocumentFormats>
          <scan:SupportedResolutions>
            <scan:DiscreteResolutions>
              <scan:DiscreteResolution><scan:XResolution>150</scan:XResolution><scan:YResolution>150</scan:YResolution></scan:DiscreteResolution>
            </scan:DiscreteResolutions>
          </scan:SupportedResolutions>
        </scan:SettingProfile>
      </scan:SettingProfiles>
    </scan:PlatenInputCaps>
  </scan:Platen>
</scan:ScannerCapabilities>"#;

        let mut next_count = 0u32;
        let server = MockServer::start(move |mut stream| {
            let (method, path, body) = read_http_request(&mut stream);
            match (method.as_str(), path.as_str()) {
                ("GET", "/eSCL/ScannerCapabilities") => {
                    let chunk1 = &caps_xml.as_bytes()[..120];
                    let chunk2 = &caps_xml.as_bytes()[120..];
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                        chunk1.len(),
                        String::from_utf8_lossy(chunk1),
                        chunk2.len(),
                        String::from_utf8_lossy(chunk2),
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                    stream.flush().unwrap();
                }
                ("POST", "/eSCL/ScanJobs") => {
                    let req_xml = String::from_utf8_lossy(&body);
                    assert!(req_xml.contains("image/jpeg"), "expected negotiated image/jpeg format, got: {req_xml}");
                    send_http_response(&mut stream, "201 Created", &[("Location", "/eSCL/ScanJobs/99")], &[]);
                }
                ("GET", "/eSCL/ScanJobs/99/NextDocument") => {
                    next_count += 1;
                    if next_count == 1 {
                        send_http_response(&mut stream, "200 OK", &[("Content-Type", "image/jpeg")], &jpeg);
                    } else {
                        send_http_response(&mut stream, "404 Not Found", &[], &[]);
                    }
                }
                _ => send_http_response(&mut stream, "404 Not Found", &[], &[]),
            }
        });
        let base_url = server.base_url();

        let dev = EsclBackend::probe_endpoint(&base_url).unwrap();
        assert_eq!(dev.name, "Canon JPEG-Only Scanner");

        let backend = EsclBackend::with_endpoints(vec![base_url.clone()]);
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req = ScanRequest { device_id: base_url, backend: ScanBackendKind::Escl, dpi: 150, ..Default::default() };
        backend.scan(&req, Arc::new(AtomicBool::new(false)), &|ev| sink.lock().unwrap().push(ev)).unwrap();
        server.stop();

        let pages: Vec<_> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Page(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(pages.len(), 1);
        assert_eq!(craft_image_codecs::detect(&pages[0].png_bytes), Some(craft_image_codecs::Format::Png));
        assert_eq!((pages[0].width, pages[0].height), (40, 60));
        let pdf = pages_to_pdf_bytes(&pages, DEFAULT_FALLBACK_DPI).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }

    #[test]
    fn test_escl_cancel_during_slow_next_document_sends_delete_promptly() {
        let saw_delete = Arc::new(AtomicBool::new(false));
        let saw_delete_srv = Arc::clone(&saw_delete);
        let mut held_streams = Vec::new();

        let server = MockServer::start(move |mut stream| {
            let (method, path, _) = read_http_request(&mut stream);
            match (method.as_str(), path.as_str()) {
                ("POST", "/eSCL/ScanJobs") => {
                    send_http_response(&mut stream, "201 Created", &[("Location", "/eSCL/ScanJobs/77")], &[]);
                }
                ("GET", "/eSCL/ScanJobs/77/NextDocument") => {
                    // Intentionally hold connection open to simulate slow flatbed warm-up.
                    held_streams.push(stream);
                }
                ("DELETE", "/eSCL/ScanJobs/77") => {
                    saw_delete_srv.store(true, Ordering::Release);
                    send_http_response(&mut stream, "200 OK", &[], &[]);
                }
                _ => send_http_response(&mut stream, "404 Not Found", &[], &[]),
            }
        });
        let base_url = server.base_url();

        let backend = EsclBackend::without_mdns().with_transfer_timeout(Duration::from_secs(30));
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_bg.store(true, Ordering::Release);
        });

        let started = Instant::now();
        let req = ScanRequest { device_id: base_url, backend: ScanBackendKind::Escl, ..Default::default() };
        let res = backend.scan(&req, cancel, &|_| {});
        let elapsed = started.elapsed();

        assert_eq!(res, Err(ScanError::Cancelled));
        assert!(elapsed < Duration::from_secs(2), "cancel during stalled NextDocument took {elapsed:?}");
        server.stop();
        assert!(saw_delete.load(Ordering::Acquire), "expected DELETE /eSCL/ScanJobs/77 on stalled cancel");
    }

    #[test]
    fn test_escl_negotiates_on_409_conflict_without_prior_discover() {
        let jpeg = sample_image(craft_image_codecs::Format::Jpeg, 24, 32, 300.0);
        let caps_xml = r#"<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
          <pwg:MakeAndModel>Strict JPEG Scanner</pwg:MakeAndModel>
          <scan:Platen><scan:PlatenInputCaps><scan:SettingProfiles><scan:SettingProfile>
            <scan:ColorModes><scan:ColorMode>RGB24</scan:ColorMode></scan:ColorModes>
            <scan:DocumentFormats><pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat></scan:DocumentFormats>
          </scan:SettingProfile></scan:SettingProfiles></scan:PlatenInputCaps></scan:Platen>
        </scan:ScannerCapabilities>"#;

        let mut next_calls = 0u32;
        let mut caps_calls = 0u32;
        let server = MockServer::start(move |mut stream| {
            let (method, path, body) = read_http_request(&mut stream);
            match (method.as_str(), path.as_str()) {
                ("POST", "/eSCL/ScanJobs") => {
                    let req_xml = String::from_utf8_lossy(&body);
                    if req_xml.contains("image/png") {
                        send_http_response(&mut stream, "409 Conflict", &[], b"unsupported format");
                    } else {
                        send_http_response(&mut stream, "201 Created", &[("Location", "/eSCL/ScanJobs/5")], &[]);
                    }
                }
                ("GET", "/eSCL/ScannerCapabilities") => {
                    caps_calls += 1;
                    if caps_calls == 1 {
                        send_http_response(&mut stream, "404 Not Found", &[], &[]);
                    } else {
                        send_http_response(&mut stream, "200 OK", &[("Content-Type", "text/xml")], caps_xml.as_bytes());
                    }
                }
                ("GET", "/eSCL/ScanJobs/5/NextDocument") => {
                    next_calls += 1;
                    if next_calls == 1 {
                        send_http_response(&mut stream, "200 OK", &[("Content-Type", "image/jpeg")], &jpeg);
                    } else {
                        send_http_response(&mut stream, "404 Not Found", &[], &[]);
                    }
                }
                _ => send_http_response(&mut stream, "404 Not Found", &[], &[]),
            }
        });
        let base_url = server.base_url();

        let backend = EsclBackend::without_mdns();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req = ScanRequest { device_id: base_url, backend: ScanBackendKind::Escl, ..Default::default() };
        backend.scan(&req, Arc::new(AtomicBool::new(false)), &|ev| sink.lock().unwrap().push(ev)).unwrap();
        server.stop();
        assert!(matches!(events.lock().unwrap().last(), Some(ScanEvent::Done { pages: 1 })));
    }

    #[test]
    fn test_escl_multipage_adf_duplex_mixed_png_and_jpeg() {
        let png = sample_image(craft_image_codecs::Format::Png, 28, 40, 300.0);
        let jpeg = sample_image(craft_image_codecs::Format::Jpeg, 28, 40, 300.0);
        let mut next_calls = 0u32;

        let server = MockServer::start(move |mut stream| {
            let (method, path, body) = read_http_request(&mut stream);
            match (method.as_str(), path.as_str()) {
                ("GET", "/eSCL/ScannerCapabilities") => {
                    send_http_response(&mut stream, "200 OK", &[("Content-Type", "text/xml")], CANON_CAPABILITIES_XML.as_bytes());
                }
                ("POST", "/eSCL/ScanJobs") => {
                    let xml = String::from_utf8_lossy(&body);
                    assert!(xml.contains("<pwg:InputSource>Feeder</pwg:InputSource>"), "{xml}");
                    assert!(xml.contains("<scan:Duplex>true</scan:Duplex>"), "{xml}");
                    send_http_response(&mut stream, "201 Created", &[("Location", "/eSCL/ScanJobs/12")], &[]);
                }
                ("GET", "/eSCL/ScanJobs/12/NextDocument") => {
                    next_calls += 1;
                    match next_calls {
                        1 => send_http_response(&mut stream, "200 OK", &[("Content-Type", "image/png")], &png),
                        2 => send_http_response(&mut stream, "200 OK", &[("Content-Type", "image/jpeg")], &jpeg),
                        _ => send_http_response(&mut stream, "404 Not Found", &[], &[]),
                    }
                }
                _ => send_http_response(&mut stream, "404 Not Found", &[], &[]),
            }
        });

        let backend = EsclBackend::without_mdns();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req = ScanRequest {
            device_id: server.base_url(),
            backend: ScanBackendKind::Escl,
            source: ScanSource::Duplex,
            color: ColorMode::Grayscale,
            dpi: 300,
            paper: PaperSize::Letter,
            show_vendor_ui: false,
            fast: false,
        };
        backend.scan(&req, Arc::new(AtomicBool::new(false)), &|ev| sink.lock().unwrap().push(ev)).unwrap();
        server.stop();

        let captured = events.lock().unwrap().clone();
        let pages: Vec<_> = captured
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Page(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(pages.len(), 2);
        for p in &pages {
            assert_eq!(craft_image_codecs::detect(&p.png_bytes), Some(craft_image_codecs::Format::Png));
        }
        assert!(matches!(captured.last(), Some(ScanEvent::Done { pages: 2 })));
        let pdf = pages_to_pdf_bytes(&pages, DEFAULT_FALLBACK_DPI).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
    }

    #[test]
    fn test_escl_mdns_query_and_response_parsing() {
        let query = build_mdns_ptr_query();
        assert!(query.len() > 20);
        assert_eq!(&query[4..6], &[0, 1]); // QDCOUNT=1

        // Build synthetic DNS-SD response with PTR + SRV + TXT + A (including a compression pointer).
        let mut pkt = Vec::new();
        // ID=0, QR=1 (0x8400), QD=0, AN=4, NS=0, AR=0
        pkt.extend_from_slice(&[0x00, 0x00, 0x84, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00]);
        let svc_offset = pkt.len();
        encode_dns_labels(&["_uscan", "_tcp", "local"], &mut pkt); // at offset 12
        pkt.extend_from_slice(&12u16.to_be_bytes()); // PTR
        pkt.extend_from_slice(&1u16.to_be_bytes());
        pkt.extend_from_slice(&120u32.to_be_bytes());
        let inst_offset = pkt.len() + 2;
        let mut ptr_rdata = Vec::new();
        ptr_rdata.push(11);
        ptr_rdata.extend_from_slice(b"Canon-G3010");
        ptr_rdata.extend_from_slice(&[0xC0, svc_offset as u8]); // pointer to _uscan._tcp.local
        pkt.extend_from_slice(&(ptr_rdata.len() as u16).to_be_bytes());
        pkt.extend_from_slice(&ptr_rdata);

        // SRV record for instance (using pointer to inst_offset)
        pkt.extend_from_slice(&[0xC0, inst_offset as u8]);
        pkt.extend_from_slice(&33u16.to_be_bytes()); // SRV
        pkt.extend_from_slice(&0x8001u16.to_be_bytes());
        pkt.extend_from_slice(&120u32.to_be_bytes());
        let mut srv_rdata = Vec::new();
        srv_rdata.extend_from_slice(&0u16.to_be_bytes()); // priority
        srv_rdata.extend_from_slice(&0u16.to_be_bytes()); // weight
        srv_rdata.extend_from_slice(&8080u16.to_be_bytes()); // port
        let target_offset = pkt.len() + 2 + srv_rdata.len();
        encode_dns_labels(&["canon3010", "local"], &mut srv_rdata);
        pkt.extend_from_slice(&(srv_rdata.len() as u16).to_be_bytes());
        pkt.extend_from_slice(&srv_rdata);

        // TXT record with rs=canon/eSCL
        pkt.extend_from_slice(&[0xC0, inst_offset as u8]);
        pkt.extend_from_slice(&16u16.to_be_bytes()); // TXT
        pkt.extend_from_slice(&0x8001u16.to_be_bytes());
        pkt.extend_from_slice(&120u32.to_be_bytes());
        let txt_kv = b"rs=canon/eSCL";
        pkt.extend_from_slice(&((1 + txt_kv.len()) as u16).to_be_bytes());
        pkt.push(txt_kv.len() as u8);
        pkt.extend_from_slice(txt_kv);

        // A record for target
        pkt.extend_from_slice(&[0xC0, target_offset as u8]);
        pkt.extend_from_slice(&1u16.to_be_bytes()); // A
        pkt.extend_from_slice(&0x8001u16.to_be_bytes());
        pkt.extend_from_slice(&120u32.to_be_bytes());
        pkt.extend_from_slice(&4u16.to_be_bytes());
        pkt.extend_from_slice(&[192, 168, 1, 203]);

        let found = parse_mdns_response(&pkt, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(found, vec!["http://192.168.1.203:8080/canon/eSCL"]);

        // Cyclic DNS pointer packet must not hang or panic.
        let mut hostile = vec![0x00, 0x00, 0x84, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00];
        hostile.extend_from_slice(&[0xC0, 12, 0x00, 12, 0x00, 1, 0, 0, 0, 1, 0, 2, 0xC0, 12]);
        assert!(parse_mdns_response(&hostile, IpAddr::V4(Ipv4Addr::LOCALHOST)).is_empty());
    }

    #[test]
    fn test_escl_platen_legal_clamps_to_platen_max_height() {
        let caps = parse_capabilities_xml(CANON_CAPABILITIES_XML).unwrap();
        let platen = caps.platen.as_ref().unwrap();
        assert_eq!(platen.max_height, Some(3508));
        let adf = caps.adf_simplex.as_ref().unwrap();
        assert_eq!(adf.max_height, Some(4200));

        let flatbed_req = ScanRequest {
            device_id: "http://192.168.1.203/eSCL".into(),
            backend: ScanBackendKind::Escl,
            source: ScanSource::Flatbed,
            paper: PaperSize::Legal,
            dpi: 300,
            ..Default::default()
        };
        let (flatbed_xml, _, _) = build_scan_settings_xml(&flatbed_req, Some(&caps), None);
        assert!(flatbed_xml.contains("<pwg:Height>3508</pwg:Height>"), "expected Legal on Platen clamped to 3508, got:\n{flatbed_xml}");
        assert!(flatbed_xml.contains("<pwg:Width>2550</pwg:Width>"), "{flatbed_xml}");

        let adf_req = ScanRequest { source: ScanSource::Adf, ..flatbed_req };
        let (adf_xml, _, _) = build_scan_settings_xml(&adf_req, Some(&caps), None);
        assert!(adf_xml.contains("<pwg:Height>4200</pwg:Height>"), "expected Legal on ADF to preserve 4200, got:\n{adf_xml}");
    }

    #[test]
    fn test_escl_adf_selects_jpeg_when_platen_has_png_and_adf_only_jpeg() {
        let caps = parse_capabilities_xml(CANON_CAPABILITIES_XML).unwrap();

        let flatbed_req = ScanRequest {
            device_id: "http://192.168.1.203/eSCL".into(),
            backend: ScanBackendKind::Escl,
            source: ScanSource::Flatbed,
            color: ColorMode::BlackWhite,
            dpi: 1200,
            paper: PaperSize::A4,
            show_vendor_ui: false,
            fast: false,
        };
        let (flatbed_xml, flatbed_dpi, flatbed_fmt) = build_scan_settings_xml(&flatbed_req, Some(&caps), None);
        assert_eq!(flatbed_fmt, "image/png");
        assert_eq!(flatbed_dpi, 1200);
        assert!(flatbed_xml.contains("<pwg:DocumentFormat>image/png</pwg:DocumentFormat>"), "{flatbed_xml}");
        assert!(flatbed_xml.contains("<scan:ColorMode>BlackAndWhite1</scan:ColorMode>"), "{flatbed_xml}");

        let adf_req = ScanRequest { source: ScanSource::Adf, ..flatbed_req };
        let (adf_xml, adf_dpi, adf_fmt) = build_scan_settings_xml(&adf_req, Some(&caps), None);
        assert_eq!(adf_fmt, "image/jpeg");
        assert_eq!(adf_dpi, 300);
        assert!(adf_xml.contains("<pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat>"), "{adf_xml}");
        assert!(adf_xml.contains("<scan:ColorMode>Grayscale8</scan:ColorMode>"), "{adf_xml}");
    }

    #[test]
    fn test_escl_409_retry_switches_to_jpeg_even_when_platen_advertises_png() {
        let jpeg = sample_image(craft_image_codecs::Format::Jpeg, 30, 44, 300.0);
        let posted_formats = Arc::new(Mutex::new(Vec::<String>::new()));
        let posted_formats_srv = Arc::clone(&posted_formats);
        let mut next_calls = 0u32;

        // Platen advertises BOTH image/png and image/jpeg, and scanner has no separate Adf block;
        // POST /ScanJobs rejects image/png with 409 Conflict and accepts the retried image/jpeg.
        let caps_xml = r#"<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">
          <pwg:MakeAndModel>Canon Mixed-Format Scanner</pwg:MakeAndModel>
          <scan:Platen><scan:PlatenInputCaps><scan:SettingProfiles><scan:SettingProfile>
            <scan:ColorModes><scan:ColorMode>RGB24</scan:ColorMode></scan:ColorModes>
            <scan:DocumentFormats>
              <pwg:DocumentFormat>image/png</pwg:DocumentFormat>
              <pwg:DocumentFormat>image/jpeg</pwg:DocumentFormat>
            </scan:DocumentFormats>
          </scan:SettingProfile></scan:SettingProfiles></scan:PlatenInputCaps></scan:Platen>
        </scan:ScannerCapabilities>"#;

        let server = MockServer::start(move |mut stream| {
            let (method, path, body) = read_http_request(&mut stream);
            match (method.as_str(), path.as_str()) {
                ("GET", "/eSCL/ScannerCapabilities") => {
                    send_http_response(&mut stream, "200 OK", &[("Content-Type", "text/xml")], caps_xml.as_bytes());
                }
                ("POST", "/eSCL/ScanJobs") => {
                    let xml = String::from_utf8_lossy(&body);
                    if xml.contains("image/png") {
                        posted_formats_srv.lock().unwrap().push("image/png".into());
                        send_http_response(&mut stream, "409 Conflict", &[], b"png rejected for this job");
                    } else if xml.contains("image/jpeg") {
                        posted_formats_srv.lock().unwrap().push("image/jpeg".into());
                        send_http_response(&mut stream, "201 Created", &[("Location", "/eSCL/ScanJobs/88")], &[]);
                    } else {
                        send_http_response(&mut stream, "400 Bad Request", &[], b"unexpected format");
                    }
                }
                ("GET", "/eSCL/ScanJobs/88/NextDocument") => {
                    next_calls += 1;
                    if next_calls == 1 {
                        send_http_response(&mut stream, "200 OK", &[("Content-Type", "image/jpeg")], &jpeg);
                    } else {
                        send_http_response(&mut stream, "404 Not Found", &[], &[]);
                    }
                }
                _ => send_http_response(&mut stream, "404 Not Found", &[], &[]),
            }
        });

        let backend = EsclBackend::without_mdns();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req =
            ScanRequest { device_id: server.base_url(), backend: ScanBackendKind::Escl, source: ScanSource::Flatbed, dpi: 300, ..Default::default() };
        backend.scan(&req, Arc::new(AtomicBool::new(false)), &|ev| sink.lock().unwrap().push(ev)).unwrap();
        server.stop();

        assert_eq!(*posted_formats.lock().unwrap(), vec!["image/png".to_string(), "image/jpeg".to_string()]);
        let captured = events.lock().unwrap();
        let pages: Vec<_> = captured
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Page(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(pages.len(), 1);
        assert_eq!(craft_image_codecs::detect(&pages[0].png_bytes), Some(craft_image_codecs::Format::Png));
        assert!(matches!(captured.last(), Some(ScanEvent::Done { pages: 1 })));
    }

    #[test]
    fn test_escl_rejects_whitespace_in_url_and_location_paths() {
        for bad_endpoint in [
            "http://192.168.1.203/eSCL HTTP/1.1",
            "http://192.168.1.203/foo bar",
            "http://192.168.1.203/eSCL\u{00A0}extra",
            "http://192.168.1.203/eSCL\u{2003}extra",
        ] {
            assert!(
                matches!(normalize_endpoint(bad_endpoint), Err(ScanError::InvalidInput(_))),
                "expected whitespace path rejection for {bad_endpoint:?}"
            );
        }

        let server = MockServer::start(|mut stream| {
            let (method, path, _) = read_http_request(&mut stream);
            match (method.as_str(), path.as_str()) {
                ("POST", "/eSCL/ScanJobs") => {
                    send_http_response(&mut stream, "201 Created", &[("Location", "/eSCL/ScanJobs/1 bad")], &[]);
                }
                ("GET", "/eSCL/ScannerCapabilities") => {
                    send_http_response(&mut stream, "404 Not Found", &[], &[]);
                }
                _ => send_http_response(&mut stream, "404 Not Found", &[], &[]),
            }
        });
        let backend = EsclBackend::without_mdns();
        let req = ScanRequest { device_id: server.base_url(), backend: ScanBackendKind::Escl, ..Default::default() };
        let res = backend.scan(&req, Arc::new(AtomicBool::new(false)), &|_| {});
        server.stop();
        assert!(matches!(res, Err(ScanError::Protocol(_))), "expected Protocol rejection for Location with space, got {res:?}");

        let base = super::parse_endpoint_url("http://127.0.0.1:8080/eSCL").unwrap();
        for bad_loc in ["/eSCL/ScanJobs/1 bad", "/eSCL/ScanJobs/1\u{00A0}bad", "http://127.0.0.1:8080/eSCL/ScanJobs/1 bad", "ScanJobs/1\u{2003}bad"] {
            let err = super::native::resolve_location_path(&base, bad_loc);
            assert!(matches!(err, Err(ScanError::Protocol(_))), "expected Protocol error for Location {bad_loc:?}, got {err:?}");
        }
    }

    #[test]
    fn test_escl_rejects_oversized_chunk_size_header_line() {
        let server = MockServer::start(|mut stream| {
            let _ = read_http_request(&mut stream);
            let mut resp = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
            // More than 4 KiB in a chunk-size header line before any LF.
            resp.extend(std::iter::repeat_n(b'1', 5000));
            let _ = stream.write_all(&resp);
            let _ = stream.flush();
        });
        let url = server.base_url();
        let err = EsclBackend::probe_endpoint(&url).unwrap_err();
        server.stop();
        assert!(matches!(err, ScanError::Protocol(ref msg) if msg.contains("4 KiB")), "expected 4 KiB chunk header error, got {err:?}");
    }
}
