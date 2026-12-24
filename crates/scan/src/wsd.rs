//! Network WSD Scan (`wscn:ScanDeviceType`) scanner discovery and acquisition.
//!
//! Pure safe Rust implementation (`#![forbid(unsafe_code)]`) supporting zero-driver Wi-Fi/LAN
//! scanners (such as Canon PIXMA G3010/G3000 series and other WS-Scan MFPs) via:
//! 1. WS-Discovery multicast (`239.255.255.250:3702`) & unicast `<ip>:3702`
//! 2. WS-Transfer `Get` metadata exchange (`XAddrs` -> `ScannerServiceType` endpoint)
//! 3. WS-Scan `GetScannerElements`, `CreateScanJob`, `RetrieveImage` (MTOM/XOP & raw), `CancelJob`

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_arch = "wasm32")]
use crate::escl::parse_http_url;
use crate::pdf::{DEFAULT_FALLBACK_DPI, clamp_dpi};
use crate::types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest, ScanSource, ScannedPage};

/// UDP port used by WS-Discovery (`239.255.255.250:3702`).
pub const WSD_DISCOVERY_PORT: u16 = 3702;
/// Connect/metadata timeout for WSD discovery.
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1500);
/// HTTP metadata timeout for WS-Transfer / GetScannerElements.
pub const METADATA_TIMEOUT: Duration = Duration::from_secs(3);
/// Per-page transfer read timeout for `RetrieveImage`.
pub const PAGE_TRANSFER_TIMEOUT: Duration = Duration::from_secs(90);

const MAX_XML_BYTES: usize = 4 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 256 * 1024 * 1024;
const DEFAULT_SOAP_CONTENT_TYPE: &str = "application/soap+xml; charset=utf-8";
const DEFAULT_PAPER_MAX_MILS: (u32, u32) = (8500, 11680);

static MSG_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Parsed capabilities from WSD `GetScannerElementsResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WsdCapabilities {
    pub scanner_name: Option<String>,
    pub formats: Vec<String>,
    pub quality_min: Option<u32>,
    pub quality_max: Option<u32>,
    pub content_types: Vec<String>,
    pub has_platen: bool,
    pub has_adf: bool,
    pub has_duplex: bool,
    pub platen_dpis: Vec<u32>,
    pub adf_dpis: Vec<u32>,
    pub platen_colors: Vec<String>,
    pub adf_colors: Vec<String>,
    pub platen_min_size: Option<(u32, u32)>,
    pub platen_max_size: Option<(u32, u32)>,
    pub adf_min_size: Option<(u32, u32)>,
    pub adf_max_size: Option<(u32, u32)>,
    pub default_format: Option<String>,
    pub default_content_type: Option<String>,
}

/// Discovered WSD ProbeMatch entry from WS-Discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsdProbeMatch {
    pub endpoint_id: String,
    pub xaddrs: Vec<String>,
    pub is_scanner: bool,
}

/// Result of parsing `CreateScanJobResponse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsdCreatedJob {
    pub job_id: String,
    pub job_token: String,
    pub final_dpi: Option<u32>,
}

/// Network WSD Scan backend (`wscn:ScanDeviceType`).
#[derive(Debug, Clone)]
pub struct WsdBackend {
    endpoints: Vec<String>,
    enable_discovery: bool,
    discovery_timeout: Duration,
    transfer_timeout: Duration,
    cached_caps: Arc<Mutex<HashMap<String, WsdCapabilities>>>,
    #[cfg(not(target_arch = "wasm32"))]
    epson_port: u16,
}

impl Default for WsdBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl WsdBackend {
    /// Creates a WSD backend with WS-Discovery (`239.255.255.250:3702`) enabled.
    pub fn new() -> Self {
        Self {
            endpoints: Vec::new(),
            enable_discovery: true,
            discovery_timeout: DISCOVERY_TIMEOUT,
            transfer_timeout: PAGE_TRANSFER_TIMEOUT,
            cached_caps: Arc::new(Mutex::new(HashMap::new())),
            #[cfg(not(target_arch = "wasm32"))]
            epson_port: crate::epson::EPSON_SCAN_PORT,
        }
    }

    /// Creates a WSD backend with multicast WS-Discovery disabled (useful for deterministic tests).
    pub fn without_discovery() -> Self {
        Self { enable_discovery: false, ..Self::new() }
    }

    /// Creates a WSD backend targeting explicit IP/host/metadata/scan-service URLs (multicast off).
    pub fn with_endpoints(endpoints: Vec<String>) -> Self {
        Self { endpoints, enable_discovery: false, ..Self::new() }
    }

    /// Overrides discovery timeout.
    #[must_use]
    pub fn with_discovery_timeout(mut self, timeout: Duration) -> Self {
        self.discovery_timeout = timeout;
        self
    }

    /// Overrides transfer timeout.
    #[must_use]
    pub fn with_transfer_timeout(mut self, timeout: Duration) -> Self {
        self.transfer_timeout = timeout;
        self
    }

    /// Probes a single host, IP, metadata URL, or scan-service URL and returns a [`ScanDevice`].
    pub fn probe_endpoint(host_or_url: &str) -> Result<ScanDevice, ScanError> {
        #[cfg(target_arch = "wasm32")]
        {
            let parsed = parse_http_url(host_or_url, "", false)?;
            let _ = parsed.canonical;
            Err(ScanError::UnsupportedBackend(ScanBackendKind::Wsd))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::probe_endpoint(host_or_url, METADATA_TIMEOUT).map(|(dev, _)| dev)
        }
    }
}

impl ScanBackend for WsdBackend {
    fn kind(&self) -> ScanBackendKind {
        ScanBackendKind::Wsd
    }

    fn discover(&self) -> Result<Vec<ScanDevice>, ScanError> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (&self.endpoints, self.enable_discovery, self.discovery_timeout, self.transfer_timeout, &self.cached_caps);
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
            let err = ScanError::UnsupportedBackend(ScanBackendKind::Wsd);
            sink(ScanEvent::Error(err.to_string()));
            Err(err)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            native::scan(self, req, cancel, sink)
        }
    }
}

/// Returns a fresh random (version 4) `urn:uuid:` message ID.
///
/// IDs must differ between app launches as well as within one: devices remember recent IDs and
/// drop repeats (an Epson L3250 answers `202 Accepted` with no body), which looks like a missing scanner.
fn next_message_id() -> String {
    let seq = MSG_COUNTER.fetch_add(1, Ordering::Relaxed);
    // `RandomState` is seeded from the operating system's random source.
    let random = |half: u8| RandomState::new().hash_one((seq, half));
    let hi = (random(0) & 0xffff_ffff_ffff_0fff) | 0x4000;
    let lo = (random(1) & 0x3fff_ffff_ffff_ffff) | 0x8000_0000_0000_0000;
    format!("urn:uuid:{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", hi >> 32, (hi >> 16) & 0xffff, hi & 0xffff, lo >> 48, lo & 0xffff_ffff_ffff)
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn parse_xml_strict(bytes: &[u8]) -> Result<craft_xml::El, ScanError> {
    let mut opts = craft_xml::Options::local().strict();
    opts.doctype = craft_xml::Doctype::Reject;
    opts.limits =
        craft_xml::Limits { max_input: MAX_XML_BYTES, max_depth: 64, max_nodes: 100_000, max_elements: 50_000, max_attrs: 256, ..Default::default() };
    opts.parse(bytes).map_err(|e| ScanError::Protocol(format!("malformed WSD XML: {e}")))
}

fn trimmed_text(el: &craft_xml::El, name: &str) -> Option<String> {
    el.find(name).map(|n| n.text().trim().to_owned()).filter(|s| !s.is_empty())
}

fn parse_pos_u32(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|&v| v > 0)
}

fn detect_soap_fault(root: &craft_xml::El) -> Option<String> {
    let fault = root.find("Fault")?;
    let code = trimmed_text(fault, "Value").unwrap_or_default();
    let subcode = fault.find("Subcode").and_then(|s| trimmed_text(s, "Value")).unwrap_or_default();
    let reason = trimmed_text(fault, "Text").unwrap_or_default();
    let detail = [code, subcode, reason].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" / ");
    Some(if detail.is_empty() { "SOAP Fault returned by WSD scanner".to_owned() } else { detail })
}

fn extract_soap_fault_from_bytes(bytes: &[u8]) -> Option<String> {
    parse_xml_strict(bytes).ok().and_then(|root| detect_soap_fault(&root))
}

/// Builds an empty WS-Discovery Probe (`<wsd:Probe/>`).
///
/// Important: real hardware such as Canon G3010 responds to `<wsd:Probe/>` and ignores filtered
/// `<wsd:Types>wscn:ScanDeviceType</wsd:Types>` probes.
pub fn build_wsd_probe_xml(message_id: &str) -> String {
    let msg = escape_xml(message_id);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" \
                        xmlns:wsa=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" \
                        xmlns:wsd=\"http://schemas.xmlsoap.org/ws/2005/04/discovery\">\
           <soap:Header>\
             <wsa:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</wsa:To>\
             <wsa:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</wsa:Action>\
             <wsa:MessageID>{msg}</wsa:MessageID>\
           </soap:Header>\
           <soap:Body><wsd:Probe/></soap:Body>\
         </soap:Envelope>"
    )
}

/// Parses WS-Discovery `ProbeMatches` XML bytes into candidate scanner entries.
pub fn parse_probe_matches(xml: &[u8]) -> Vec<WsdProbeMatch> {
    let Ok(root) = parse_xml_strict(xml) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for m in root.descendants().filter(|el| el.name == "ProbeMatch") {
        let types = trimmed_text(m, "Types").unwrap_or_default();
        let is_scanner = types.split_whitespace().any(|t| t.ends_with("ScanDeviceType"));
        if !is_scanner {
            continue;
        }
        let endpoint_id = m.find("EndpointReference").and_then(|e| trimmed_text(e, "Address")).unwrap_or_default();
        let xaddrs = trimmed_text(m, "XAddrs").map(|raw| raw.split_whitespace().map(str::to_owned).collect::<Vec<_>>()).unwrap_or_default();
        if !xaddrs.is_empty() {
            out.push(WsdProbeMatch { endpoint_id, xaddrs, is_scanner });
        }
    }
    out
}

/// Builds a WS-Transfer `Get` request targeting the device metadata endpoint (`XAddrs`).
pub fn build_transfer_get_xml(target_addr: &str, message_id: &str) -> String {
    let to = escape_xml(target_addr);
    let msg = escape_xml(message_id);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" \
                        xmlns:wsa=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\">\
           <soap:Header>\
             <wsa:To>{to}</wsa:To>\
             <wsa:Action>http://schemas.xmlsoap.org/ws/2004/09/transfer/Get</wsa:Action>\
             <wsa:MessageID>{msg}</wsa:MessageID>\
             <wsa:ReplyTo><wsa:Address>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:Address></wsa:ReplyTo>\
           </soap:Header>\
           <soap:Body/>\
         </soap:Envelope>"
    )
}

/// Parsed WS-Transfer metadata needed to contact the hosted WSD Scan service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsdDeviceMetadata {
    pub friendly_name: Option<String>,
    pub scan_service_urls: Vec<String>,
}

/// Parses a WS-Transfer `GetResponse` metadata document to locate `wscn:ScannerServiceType` URLs.
pub fn parse_transfer_get_response(xml: &[u8]) -> Result<WsdDeviceMetadata, ScanError> {
    let root = parse_xml_strict(xml)?;
    if let Some(fault) = detect_soap_fault(&root) {
        return Err(ScanError::Protocol(fault));
    }

    let friendly_name = root
        .find("ThisDevice")
        .and_then(|d| trimmed_text(d, "FriendlyName"))
        .or_else(|| root.find("ThisModel").and_then(|m| trimmed_text(m, "ModelName")));

    let mut scan_service_urls = Vec::new();
    for hosted in root.descendants().filter(|el| el.name == "Hosted") {
        let Some(types) = trimmed_text(hosted, "Types") else { continue };
        if !types.split_whitespace().any(|t| t.ends_with("ScannerServiceType")) {
            continue;
        }
        for addr_el in hosted.descendants().filter(|el| el.name == "Address") {
            let text = addr_el.text();
            let url = text.trim();
            if !url.is_empty() && !scan_service_urls.iter().any(|u| u == url) {
                scan_service_urls.push(url.to_owned());
            }
        }
    }

    Ok(WsdDeviceMetadata { friendly_name, scan_service_urls })
}

/// Builds a WSD `GetScannerElementsRequest` querying description, configuration, and defaults.
pub fn build_get_scanner_elements_xml(scan_service_url: &str, message_id: &str) -> String {
    let to = escape_xml(scan_service_url);
    let msg = escape_xml(message_id);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" \
                        xmlns:wsa=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" \
                        xmlns:wscn=\"http://schemas.microsoft.com/windows/2006/08/wdp/scan\">\
           <soap:Header>\
             <wsa:To>{to}</wsa:To>\
             <wsa:Action>http://schemas.microsoft.com/windows/2006/08/wdp/scan/GetScannerElements</wsa:Action>\
             <wsa:MessageID>{msg}</wsa:MessageID>\
             <wsa:ReplyTo><wsa:Address>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:Address></wsa:ReplyTo>\
           </soap:Header>\
           <soap:Body>\
             <wscn:GetScannerElementsRequest>\
               <wscn:RequestedElements>\
                 <wscn:Name>wscn:ScannerDescription</wscn:Name>\
                 <wscn:Name>wscn:ScannerConfiguration</wscn:Name>\
                 <wscn:Name>wscn:DefaultScanTicket</wscn:Name>\
               </wscn:RequestedElements>\
             </wscn:GetScannerElementsRequest>\
           </soap:Body>\
         </soap:Envelope>"
    )
}

fn collect_resolutions(section: &craft_xml::El) -> Vec<u32> {
    let widths: Vec<u32> = section.descendants().filter(|e| e.name == "Width").filter_map(|e| parse_pos_u32(&e.text())).collect();
    let heights: Vec<u32> = section.descendants().filter(|e| e.name == "Height").filter_map(|e| parse_pos_u32(&e.text())).collect();

    let mut out = Vec::new();
    for w in &widths {
        if (heights.is_empty() || heights.contains(w)) && !out.contains(w) {
            out.push(*w);
        }
    }
    if out.is_empty() {
        for w in widths {
            if !out.contains(&w) {
                out.push(w);
            }
        }
    }
    out.sort_unstable();
    out
}

fn parse_size_pair(el: &craft_xml::El) -> Option<(u32, u32)> {
    let w = el.child("Width").and_then(|n| parse_pos_u32(&n.text()))?;
    let h = el.child("Height").and_then(|n| parse_pos_u32(&n.text()))?;
    Some((w, h))
}

/// Parses `GetScannerElementsResponse` XML bytes into [`WsdCapabilities`].
pub fn parse_scanner_elements_response(xml: &[u8]) -> Result<WsdCapabilities, ScanError> {
    let root = parse_xml_strict(xml)?;
    if let Some(fault) = detect_soap_fault(&root) {
        return Err(ScanError::Protocol(fault));
    }
    if root.find("GetScannerElementsResponse").is_none() && root.find("ScannerElements").is_none() {
        return Err(ScanError::Protocol("response is not a valid WSD GetScannerElementsResponse".into()));
    }

    let mut caps = WsdCapabilities::default();
    if let Some(desc) = root.find("ScannerDescription") {
        caps.scanner_name = trimmed_text(desc, "ScannerName");
    }

    if let Some(cfg) = root.find("ScannerConfiguration") {
        if let Some(settings) = cfg.find("DeviceSettings") {
            if let Some(formats) = settings.find("FormatsSupported") {
                for el in formats.descendants().filter(|e| e.name == "FormatValue") {
                    let text = el.text();
                    let val = text.trim();
                    if !val.is_empty() && !caps.formats.iter().any(|f| f.eq_ignore_ascii_case(val)) {
                        caps.formats.push(val.to_owned());
                    }
                }
            }
            if let Some(q) = settings.find("CompressionQualityFactorSupported") {
                caps.quality_min = q.child("MinValue").and_then(|n| n.text().trim().parse::<u32>().ok());
                caps.quality_max = q.child("MaxValue").and_then(|n| n.text().trim().parse::<u32>().ok());
            }
            if let Some(ct) = settings.find("ContentTypesSupported") {
                for el in ct.descendants().filter(|e| e.name == "ContentTypeValue") {
                    let text = el.text();
                    let val = text.trim();
                    if !val.is_empty() && !caps.content_types.iter().any(|c| c.eq_ignore_ascii_case(val)) {
                        caps.content_types.push(val.to_owned());
                    }
                }
            }
        }

        if let Some(platen) = cfg.find("Platen") {
            caps.has_platen = true;
            if let Some(res) = platen.find("PlatenResolutions") {
                caps.platen_dpis = collect_resolutions(res);
            }
            if let Some(colors) = platen.find("PlatenColor") {
                for el in colors.descendants().filter(|e| e.name == "ColorEntry") {
                    let text = el.text();
                    let val = text.trim();
                    if !val.is_empty() && !caps.platen_colors.iter().any(|c| c.eq_ignore_ascii_case(val)) {
                        caps.platen_colors.push(val.to_owned());
                    }
                }
            }
            caps.platen_min_size = platen.find("PlatenMinimumSize").and_then(parse_size_pair);
            caps.platen_max_size = platen.find("PlatenMaximumSize").and_then(parse_size_pair);
        }

        if let Some(adf) = cfg.find("ADF") {
            caps.has_adf = true;
            caps.has_duplex =
                trimmed_text(adf, "ADFSupportsDuplex").is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1") || adf.find("ADFBack").is_some();
            if let Some(res) = adf.find("ADFResolutions") {
                caps.adf_dpis = collect_resolutions(res);
            }
            if let Some(colors) = adf.find("ADFColor") {
                for el in colors.descendants().filter(|e| e.name == "ColorEntry") {
                    let text = el.text();
                    let val = text.trim();
                    if !val.is_empty() && !caps.adf_colors.iter().any(|c| c.eq_ignore_ascii_case(val)) {
                        caps.adf_colors.push(val.to_owned());
                    }
                }
            }
            caps.adf_min_size = adf.find("ADFMinimumSize").and_then(parse_size_pair);
            caps.adf_max_size = adf.find("ADFMaximumSize").and_then(parse_size_pair);
        }
    }

    if let Some(default_ticket) = root.find("DefaultScanTicket") {
        caps.default_format = trimmed_text(default_ticket, "Format");
        caps.default_content_type = trimmed_text(default_ticket, "ContentType");
        if caps.formats.is_empty()
            && let Some(fmt) = &caps.default_format
        {
            caps.formats.push(fmt.clone());
        }
    }

    Ok(caps)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NegotiatedWsdJob {
    pub(crate) xml: String,
    pub(crate) dpi: u32,
    pub(crate) software_color: Option<ColorMode>,
}

/// Highest resolution at which an uncompressed single-channel page is still a small transfer (about 9 MB for A4 gray).
const MAX_RAW_TRANSFER_DPI: u32 = 300;

/// Picks the image format to request. Low-power scanners take longer to JPEG-encode a gray or
/// black-and-white page than to send it raw, so those prefer uncompressed TIFF. Color pages are
/// three times larger and stay on JPEG.
fn negotiate_format(caps: Option<&WsdCapabilities>, color_processing: &str, dpi: u32) -> String {
    const COMPRESSED_FIRST: [&str; 5] = ["png", "jfif", "exif", "dib", "tiff-single-uncompressed"];
    const RAW_FIRST: [&str; 5] = ["png", "tiff-single-uncompressed", "jfif", "exif", "dib"];

    let available = caps.map(|c| c.formats.as_slice()).unwrap_or_default();
    if available.is_empty() {
        return caps.and_then(|c| c.default_format.clone()).unwrap_or_else(|| "exif".to_owned());
    }
    let single_channel = ["Grayscale8", "Grayscale4", "BlackAndWhite1"].iter().any(|c| c.eq_ignore_ascii_case(color_processing));
    let prefs = if single_channel && dpi <= MAX_RAW_TRANSFER_DPI { RAW_FIRST } else { COMPRESSED_FIRST };
    for pref in prefs {
        if let Some(matched) = available.iter().find(|f| f.eq_ignore_ascii_case(pref)) {
            return matched.clone();
        }
    }
    available[0].clone()
}

fn negotiate_quality(caps: Option<&WsdCapabilities>) -> u32 {
    let desired = 85u32;
    let Some(c) = caps else { return 50 };
    match (c.quality_min, c.quality_max) {
        (Some(min_q), Some(max_q)) if min_q <= max_q => desired.clamp(min_q, max_q),
        (Some(min_q), None) => desired.max(min_q),
        (None, Some(max_q)) => desired.min(max_q),
        _ => 50,
    }
}

fn negotiate_content_type(color: ColorMode, caps: Option<&WsdCapabilities>) -> String {
    let available = caps.map(|c| c.content_types.as_slice()).unwrap_or_default();
    if available.is_empty() {
        return caps.and_then(|c| c.default_content_type.clone()).unwrap_or_else(|| "Text".to_owned());
    }
    let prefs: [&str; 4] = match color {
        ColorMode::Color => ["Photo", "TextAndPhoto", "Auto", "Text"],
        ColorMode::Grayscale => ["Text", "Photo", "Auto", "Halftone"],
        ColorMode::BlackWhite => ["Text", "Halftone", "Auto", "Photo"],
    };
    for pref in prefs {
        if let Some(matched) = available.iter().find(|ct| ct.eq_ignore_ascii_case(pref)) {
            return matched.clone();
        }
    }
    available[0].clone()
}

fn negotiate_color_processing(requested: ColorMode, colors: &[String]) -> (String, Option<ColorMode>) {
    let desired = match requested {
        ColorMode::Color => &["RGB24", "RGBA32", "RGB48"][..],
        ColorMode::Grayscale => &["Grayscale8", "Grayscale16", "Grayscale4"][..],
        ColorMode::BlackWhite => &["BlackAndWhite1", "Grayscale8"][..],
    };

    if colors.is_empty() {
        return (desired[0].to_owned(), None);
    }

    for candidate in desired {
        if let Some(matched) = colors.iter().find(|c| c.eq_ignore_ascii_case(candidate)) {
            let sw = if requested == ColorMode::BlackWhite && !matched.eq_ignore_ascii_case("BlackAndWhite1") {
                Some(ColorMode::BlackWhite)
            } else {
                None
            };
            return (matched.clone(), sw);
        }
    }

    // Scanner lacks native Grayscale/B&W (e.g. Canon G3010 offers RGB24 only): capture RGB and convert locally.
    if let Some(rgb) = colors.iter().find(|c| c.eq_ignore_ascii_case("RGB24")) {
        let sw = if requested == ColorMode::Color { None } else { Some(requested) };
        return (rgb.clone(), sw);
    }
    (colors[0].clone(), if requested == ColorMode::Color { None } else { Some(requested) })
}

fn negotiate_dpi(requested: u32, dpis: &[u32]) -> u32 {
    let clamped = clamp_dpi(f64::from(requested), DEFAULT_FALLBACK_DPI) as u32;
    if dpis.is_empty() {
        return clamped;
    }
    dpis.iter().copied().min_by_key(|&d| (d.abs_diff(clamped), d)).unwrap_or(clamped)
}

fn negotiate_region_mils(paper: PaperSize, min_sz: Option<(u32, u32)>, max_sz: Option<(u32, u32)>) -> (u32, u32) {
    let max_pair = max_sz.unwrap_or(DEFAULT_PAPER_MAX_MILS);
    let target = match paper {
        PaperSize::A4 => (8268, 11693),
        PaperSize::Letter => (8500, 11000),
        PaperSize::Legal => (8500, 14000),
        PaperSize::Auto => max_pair,
    };
    let min_w = min_sz.map_or(20, |(w, _)| w);
    let min_h = min_sz.map_or(20, |(_, h)| h);
    let (max_w, max_h) = (max_pair.0.max(min_w), max_pair.1.max(min_h));
    (target.0.clamp(min_w, max_w), target.1.clamp(min_h, max_h))
}

/// Builds a WSD `CreateScanJobRequest` SOAP 1.2 envelope tailored to `caps`.
pub(crate) fn build_create_scan_job_xml(
    scan_service_url: &str,
    message_id: &str,
    req: &ScanRequest,
    caps: Option<&WsdCapabilities>,
) -> Result<NegotiatedWsdJob, ScanError> {
    if let Some(c) = caps {
        match req.source {
            ScanSource::Flatbed => {}
            ScanSource::Adf if !c.has_adf => {
                return Err(ScanError::InvalidInput("selected WSD scanner does not advertise an ADF".into()));
            }
            ScanSource::Duplex if !c.has_duplex => {
                return Err(ScanError::InvalidInput("selected WSD scanner does not advertise duplex ADF".into()));
            }
            _ => {}
        }
    }

    let (input_source, images_to_transfer) = match req.source {
        ScanSource::Flatbed => ("Platen", 1u32),
        ScanSource::Adf => ("ADF", 0u32),
        ScanSource::Duplex => ("ADFDuplex", 0u32),
    };

    let (dpis, colors, min_sz, max_sz) = match (req.source, caps) {
        (ScanSource::Adf | ScanSource::Duplex, Some(c)) if c.has_adf => {
            (c.adf_dpis.as_slice(), c.adf_colors.as_slice(), c.adf_min_size.or(c.platen_min_size), c.adf_max_size.or(c.platen_max_size))
        }
        (_, Some(c)) => (c.platen_dpis.as_slice(), c.platen_colors.as_slice(), c.platen_min_size, c.platen_max_size),
        (_, None) => (&[][..], &[][..], None, None),
    };

    let quality = negotiate_quality(caps);
    let content_type = negotiate_content_type(req.color, caps);
    let (color_proc, software_color) = negotiate_color_processing(req.color, colors);
    let dpi = negotiate_dpi(req.dpi, dpis);
    let format = negotiate_format(caps, &color_proc, dpi);
    let (width_mils, height_mils) = negotiate_region_mils(req.paper, min_sz, max_sz);

    let to = escape_xml(scan_service_url);
    let msg = escape_xml(message_id);
    let fmt_xml = escape_xml(&format);
    let ct_xml = escape_xml(&content_type);
    let color_xml = escape_xml(&color_proc);

    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" \
                        xmlns:wsa=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" \
                        xmlns:wscn=\"http://schemas.microsoft.com/windows/2006/08/wdp/scan\">\
           <soap:Header>\
             <wsa:To>{to}</wsa:To>\
             <wsa:Action>http://schemas.microsoft.com/windows/2006/08/wdp/scan/CreateScanJob</wsa:Action>\
             <wsa:MessageID>{msg}</wsa:MessageID>\
             <wsa:ReplyTo><wsa:Address>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:Address></wsa:ReplyTo>\
           </soap:Header>\
           <soap:Body>\
             <wscn:CreateScanJobRequest>\
               <wscn:ScanTicket>\
                 <wscn:JobDescription>\
                   <wscn:JobName>HammerPDF</wscn:JobName>\
                   <wscn:JobOriginatingUserName>HammerPDF</wscn:JobOriginatingUserName>\
                   <wscn:JobInformation>HammerPDF</wscn:JobInformation>\
                 </wscn:JobDescription>\
                 <wscn:DocumentParameters>\
                   <wscn:Format>{fmt_xml}</wscn:Format>\
                   <wscn:CompressionQualityFactor>{quality}</wscn:CompressionQualityFactor>\
                   <wscn:ImagesToTransfer>{images_to_transfer}</wscn:ImagesToTransfer>\
                   <wscn:InputSource>{input_source}</wscn:InputSource>\
                   <wscn:ContentType>{ct_xml}</wscn:ContentType>\
                   <wscn:InputSize>\
                     <wscn:InputMediaSize>\
                       <wscn:Width>{width_mils}</wscn:Width>\
                       <wscn:Height>{height_mils}</wscn:Height>\
                     </wscn:InputMediaSize>\
                   </wscn:InputSize>\
                   <wscn:Exposure>\
                     <wscn:ExposureSettings>\
                       <wscn:Contrast>0</wscn:Contrast>\
                       <wscn:Brightness>0</wscn:Brightness>\
                       <wscn:Sharpness>0</wscn:Sharpness>\
                     </wscn:ExposureSettings>\
                   </wscn:Exposure>\
                   <wscn:Scaling>\
                     <wscn:ScalingWidth>100</wscn:ScalingWidth>\
                     <wscn:ScalingHeight>100</wscn:ScalingHeight>\
                   </wscn:Scaling>\
                   <wscn:Rotation>0</wscn:Rotation>\
                   <wscn:MediaSides>\
                     <wscn:MediaFront>\
                       <wscn:ScanRegion>\
                         <wscn:ScanRegionXOffset>0</wscn:ScanRegionXOffset>\
                         <wscn:ScanRegionYOffset>0</wscn:ScanRegionYOffset>\
                         <wscn:ScanRegionWidth>{width_mils}</wscn:ScanRegionWidth>\
                         <wscn:ScanRegionHeight>{height_mils}</wscn:ScanRegionHeight>\
                       </wscn:ScanRegion>\
                       <wscn:ColorProcessing>{color_xml}</wscn:ColorProcessing>\
                       <wscn:Resolution>\
                         <wscn:Width>{dpi}</wscn:Width>\
                         <wscn:Height>{dpi}</wscn:Height>\
                       </wscn:Resolution>\
                     </wscn:MediaFront>\
                   </wscn:MediaSides>\
                 </wscn:DocumentParameters>\
               </wscn:ScanTicket>\
             </wscn:CreateScanJobRequest>\
           </soap:Body>\
         </soap:Envelope>"
    );

    Ok(NegotiatedWsdJob { xml, dpi, software_color })
}

/// Parses `CreateScanJobResponse` XML bytes.
pub fn parse_create_scan_job_response(xml: &[u8]) -> Result<WsdCreatedJob, ScanError> {
    let root = parse_xml_strict(xml)?;
    if let Some(fault) = detect_soap_fault(&root) {
        return Err(ScanError::Backend(format!("WSD CreateScanJob failed: {fault}")));
    }
    let job_id = trimmed_text(&root, "JobId").ok_or_else(|| ScanError::Protocol("CreateScanJobResponse missing JobId".into()))?;
    let job_token = trimmed_text(&root, "JobToken").ok_or_else(|| ScanError::Protocol("CreateScanJobResponse missing JobToken".into()))?;
    let final_dpi =
        root.find("DocumentFinalParameters").and_then(|d| d.find("Resolution")).and_then(|r| r.child("Width")).and_then(|w| parse_pos_u32(&w.text()));
    Ok(WsdCreatedJob { job_id, job_token, final_dpi })
}

/// Builds a WSD `RetrieveImageRequest` SOAP 1.2 envelope.
pub fn build_retrieve_image_xml(scan_service_url: &str, message_id: &str, job_id: &str, job_token: &str) -> String {
    let to = escape_xml(scan_service_url);
    let msg = escape_xml(message_id);
    let jid = escape_xml(job_id);
    let tok = escape_xml(job_token);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" \
                        xmlns:wsa=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" \
                        xmlns:wscn=\"http://schemas.microsoft.com/windows/2006/08/wdp/scan\">\
           <soap:Header>\
             <wsa:To>{to}</wsa:To>\
             <wsa:Action>http://schemas.microsoft.com/windows/2006/08/wdp/scan/RetrieveImage</wsa:Action>\
             <wsa:MessageID>{msg}</wsa:MessageID>\
             <wsa:ReplyTo><wsa:Address>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:Address></wsa:ReplyTo>\
           </soap:Header>\
           <soap:Body>\
             <wscn:RetrieveImageRequest>\
               <wscn:JobId>{jid}</wscn:JobId>\
               <wscn:JobToken>{tok}</wscn:JobToken>\
               <wscn:DocumentDescription>\
                 <wscn:DocumentName>HammerPDF</wscn:DocumentName>\
               </wscn:DocumentDescription>\
             </wscn:RetrieveImageRequest>\
           </soap:Body>\
         </soap:Envelope>"
    )
}

/// Builds a best-effort WSD `CancelJobRequest` SOAP 1.2 envelope.
pub fn build_cancel_job_xml(scan_service_url: &str, message_id: &str, job_id: &str) -> String {
    let to = escape_xml(scan_service_url);
    let msg = escape_xml(message_id);
    let jid = escape_xml(job_id);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" \
                        xmlns:wsa=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" \
                        xmlns:wscn=\"http://schemas.microsoft.com/windows/2006/08/wdp/scan\">\
           <soap:Header>\
             <wsa:To>{to}</wsa:To>\
             <wsa:Action>http://schemas.microsoft.com/windows/2006/08/wdp/scan/CancelJob</wsa:Action>\
             <wsa:MessageID>{msg}</wsa:MessageID>\
             <wsa:ReplyTo><wsa:Address>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:Address></wsa:ReplyTo>\
           </soap:Header>\
           <soap:Body>\
             <wscn:CancelJobRequest>\
               <wscn:JobId>{jid}</wscn:JobId>\
             </wscn:CancelJobRequest>\
           </soap:Body>\
         </soap:Envelope>"
    )
}

/// Outcome of unpacking a WSD `RetrieveImage` HTTP response body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsdImagePayload<'a> {
    Image(&'a [u8]),
    NoMoreImages,
}

/// Extracts `boundary=...` parameter from an HTTP `Content-Type` header value.
pub fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        let Some((key, raw_val)) = trimmed.split_once('=') else { continue };
        if !key.trim().eq_ignore_ascii_case("boundary") {
            continue;
        }
        let val = raw_val.trim();
        let unquoted = if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') { &val[1..val.len() - 1] } else { val };
        if !unquoted.is_empty() {
            return Some(unquoted.to_owned());
        }
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn strip_leading_line_break(mut slice: &[u8]) -> &[u8] {
    if let Some(rest) = slice.strip_prefix(b"\r\n") {
        slice = rest;
    } else if let Some(rest) = slice.strip_prefix(b"\n") {
        slice = rest;
    }
    slice
}

type MultipartHeaders = Vec<(String, String)>;
type MultipartPart<'a> = (MultipartHeaders, &'a [u8]);

fn split_part_headers_and_body(part: &[u8]) -> Option<MultipartPart<'_>> {
    let (hdr_end, delim_len) = if let Some(p) = find_bytes(part, b"\r\n\r\n") {
        (p, 4)
    } else {
        let p = find_bytes(part, b"\n\n")?;
        (p, 2)
    };
    let hdr_text = std::str::from_utf8(&part[..hdr_end]).ok()?;
    let mut headers = Vec::new();
    for line in hdr_text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    Some((headers, &part[hdr_end + delim_len..]))
}

fn normalize_content_id(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('<').trim_end_matches('>');
    trimmed.strip_prefix("cid:").unwrap_or(trimmed).to_owned()
}

fn part_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn is_xml_or_soap_content_type(ct: &str) -> bool {
    let lower = ct.to_ascii_lowercase();
    lower.contains("xml") || lower.contains("soap") || lower.contains("xop")
}

/// Extracts either the scanned image bytes or `NoMoreImages` from a `RetrieveImageResponse` payload.
pub fn extract_wsd_image_payload<'a>(content_type: Option<&str>, body: &'a [u8]) -> Result<WsdImagePayload<'a>, ScanError> {
    if let Some(ct) = content_type
        && let Some(boundary) = extract_multipart_boundary(ct)
    {
        let marker = format!("--{boundary}").into_bytes();
        let mut cursor = match find_bytes(body, &marker) {
            Some(pos) => pos + marker.len(),
            None => return Err(ScanError::Protocol("MTOM multipart response missing opening boundary".into())),
        };

        let mut parts: Vec<MultipartPart<'a>> = Vec::new();
        while cursor < body.len() {
            if body[cursor..].starts_with(b"--") {
                break;
            }
            let part_start = strip_leading_line_break(&body[cursor..]);
            let part_offset = body.len() - part_start.len();
            let Some(rel_next) = find_bytes(part_start, &marker) else {
                break;
            };
            let mut raw_part = &part_start[..rel_next];
            if let Some(stripped) = raw_part.strip_suffix(b"\r\n") {
                raw_part = stripped;
            } else if let Some(stripped) = raw_part.strip_suffix(b"\n") {
                raw_part = stripped;
            }
            if let Some((hdrs, pbody)) = split_part_headers_and_body(raw_part) {
                parts.push((hdrs, pbody));
            }
            cursor = part_offset + rel_next + marker.len();
        }

        let mut expected_cid: Option<String> = None;
        for (hdrs, pbody) in &parts {
            let ct_part = part_header(hdrs, "Content-Type").unwrap_or_default();
            if (is_xml_or_soap_content_type(ct_part) || pbody.trim_ascii_start().starts_with(b"<"))
                && let Ok(root) = parse_xml_strict(pbody)
            {
                if let Some(fault) = detect_soap_fault(&root) {
                    if fault.contains("NoImagesAvailable") {
                        return Ok(WsdImagePayload::NoMoreImages);
                    }
                    return Err(ScanError::Backend(format!("WSD RetrieveImage failed: {fault}")));
                }
                if let Some(inc) = root.find("Include")
                    && let Some(href) = inc.attr("href")
                {
                    expected_cid = Some(normalize_content_id(href));
                }
            }
        }

        if let Some(cid) = &expected_cid {
            for (hdrs, pbody) in &parts {
                if let Some(part_cid) = part_header(hdrs, "Content-ID")
                    && normalize_content_id(part_cid).eq_ignore_ascii_case(cid)
                {
                    return Ok(WsdImagePayload::Image(pbody));
                }
            }
        }

        for (hdrs, pbody) in &parts {
            let ct_part = part_header(hdrs, "Content-Type").unwrap_or_default();
            if !is_xml_or_soap_content_type(ct_part) && !pbody.is_empty() {
                return Ok(WsdImagePayload::Image(pbody));
            }
        }

        return Err(ScanError::Protocol("WSD MTOM multipart response contained no binary image part".into()));
    }

    if body.trim_ascii_start().starts_with(b"<") {
        let root = parse_xml_strict(body)?;
        if let Some(fault) = detect_soap_fault(&root) {
            if fault.contains("NoImagesAvailable") {
                return Ok(WsdImagePayload::NoMoreImages);
            }
            return Err(ScanError::Backend(format!("WSD RetrieveImage failed: {fault}")));
        }
        return Err(ScanError::Protocol("WSD RetrieveImage returned XML envelope without an image attachment".into()));
    }

    if body.is_empty() {
        return Err(ScanError::Image("WSD scanner returned empty RetrieveImage payload".into()));
    }

    Ok(WsdImagePayload::Image(body))
}

fn apply_requested_color_mode(page: ScannedPage, software_target: Option<ColorMode>) -> Result<ScannedPage, ScanError> {
    let Some(target) = software_target else {
        return Ok(page);
    };
    let limits = craft_image_codecs::Limits::new(crate::pdf::MAX_PAGE_SIDE_PX, crate::pdf::MAX_PAGE_SIDE_PX, crate::pdf::MAX_TOTAL_PIXELS, 1 << 30);
    let mut img = craft_image_codecs::decode_with(&page.png_bytes, &craft_image_codecs::DecodeOptions { keep_orientation: false, limits })
        .map_err(|e| ScanError::Image(e.to_string()))?;

    let w = img.width();
    let h = img.height();
    let pixel_count = (w as usize).saturating_mul(h as usize);
    let mut gray = Vec::with_capacity(pixel_count);

    let src = img.data();
    match img.layout() {
        craft_image_codecs::ChannelLayout::Gray => {
            gray.extend_from_slice(&src[..pixel_count.min(src.len())]);
        }
        craft_image_codecs::ChannelLayout::Rgb => {
            for px in src.as_chunks::<3>().0.iter().take(pixel_count) {
                let y = ((77u32 * u32::from(px[0]) + 150u32 * u32::from(px[1]) + 29u32 * u32::from(px[2]) + 128) >> 8) as u8;
                gray.push(y);
            }
        }
        craft_image_codecs::ChannelLayout::Rgba => {
            for px in src.as_chunks::<4>().0.iter().take(pixel_count) {
                let y = ((77u32 * u32::from(px[0]) + 150u32 * u32::from(px[1]) + 29u32 * u32::from(px[2]) + 128) >> 8) as u8;
                gray.push(y);
            }
        }
        _ => return Ok(page),
    }

    if target == ColorMode::BlackWhite {
        for px in &mut gray {
            *px = if *px >= 128 { 255 } else { 0 };
        }
    }

    let mut out_img =
        craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Gray, gray).map_err(|e| ScanError::Image(e.to_string()))?;
    out_img.meta.dpi = img.meta.dpi.take().or(Some((page.dpi as f32, page.dpi as f32)));
    let enc_opts =
        craft_image_codecs::EncodeOptions { png_compression: craft_image_codecs::PngCompression::Fast, embed_metadata: true, ..Default::default() };
    let png_bytes = craft_image_codecs::encode(&out_img, craft_image_codecs::Format::Png, &enc_opts).map_err(|e| ScanError::Image(e.to_string()))?;
    Ok(ScannedPage { png_bytes, width: w, height: h, dpi: page.dpi, rotation_deg: page.rotation_deg })
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashSet;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::{
        DEFAULT_SOAP_CONTENT_TYPE, MAX_IMAGE_BYTES, MAX_XML_BYTES, METADATA_TIMEOUT, WSD_DISCOVERY_PORT, WsdBackend, WsdCapabilities,
        WsdDeviceMetadata, WsdProbeMatch, apply_requested_color_mode, build_cancel_job_xml, build_create_scan_job_xml,
        build_get_scanner_elements_xml, build_retrieve_image_xml, build_transfer_get_xml, build_wsd_probe_xml, extract_soap_fault_from_bytes,
        extract_wsd_image_payload, negotiate_region_mils, next_message_id, parse_create_scan_job_response, parse_probe_matches,
        parse_scanner_elements_response, parse_transfer_get_response,
    };
    use crate::epson::{EpsonError, EpsonSession, PageSetup, Stage, stretch_rows};
    use crate::escl::native::{HttpRequest, HttpResponse, HttpTimeouts, send_http_request, sleep_unless_cancelled};
    use crate::escl::{ParsedUrl, decode_page_image, encode_page_image, escl_bytes_to_scanned_page, parse_http_url};
    use crate::types::{ColorMode, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest, ScanSource, ScannedPage, is_epson};

    const WSD_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
    const COMMON_CANON_METADATA_PATH: &str = "/wsd/pnpx-metadata.cgi";
    const COMMON_CANON_SCANSERVICE_PATH: &str = "/wsd/scanservice.cgi";

    /// Scans a flatbed page over the Epson service. `Ok(None)` means WSD should be used.
    fn scan_epson_page(
        host: &str,
        port: u16,
        req: &ScanRequest,
        caps: &WsdCapabilities,
        cancel: &AtomicBool,
        sink: &dyn Fn(ScanEvent),
    ) -> Result<Option<ScannedPage>, ScanError> {
        let is_epson = caps.scanner_name.as_deref().is_some_and(is_epson);
        if !is_epson || req.source != ScanSource::Flatbed {
            return Ok(None);
        }
        sink(ScanEvent::Progress { message: format!("Starting scan on {host}..."), fraction: None });
        let setup = PageSetup {
            color: req.color,
            dpi: req.dpi,
            region_mils: negotiate_region_mils(req.paper, caps.platen_min_size, caps.platen_max_size),
            fast: req.fast,
        };
        let on_stage = |stage| {
            let message = match stage {
                Stage::WaitingForScanner => "Scanner is resting and goes on by itself within 40 seconds...",
                Stage::Scanning => "Scanning page...",
            };
            sink(ScanEvent::Progress { message: message.into(), fraction: None });
        };
        match EpsonSession::open(host, port, cancel).and_then(|mut session| session.scan_page(setup, cancel, &on_stage)) {
            Ok(page) => {
                let software_color = (req.color == ColorMode::BlackWhite).then_some(ColorMode::BlackWhite);
                let scanned = if page.lines_per_inch == page.dpi {
                    escl_bytes_to_scanned_page(&page.jpeg, f64::from(page.dpi))
                } else {
                    decode_page_image(&page.jpeg).and_then(|image| {
                        let height = u64::from(image.height()) * u64::from(page.dpi) / u64::from(page.lines_per_inch);
                        let height = u32::try_from(height).map_err(|_| ScanError::Image("scanned page is too tall".into()))?;
                        encode_page_image(stretch_rows(&image, height)?, f64::from(page.dpi))
                    })
                };
                scanned.and_then(|p| apply_requested_color_mode(p, software_color)).map(Some)
            }
            Err(EpsonError::Unavailable(_)) => Ok(None),
            Err(EpsonError::Interrupted(err)) => Err(err),
            Err(EpsonError::Cancelled) => Err(ScanError::Cancelled),
        }
    }

    #[derive(Clone)]
    struct ResolvedWsdTarget {
        scan_url: ParsedUrl,
        caps: WsdCapabilities,
        fallback_name: Option<String>,
    }

    fn post_soap(
        url: &ParsedUrl,
        xml: &str,
        timeouts: HttpTimeouts,
        max_body: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<HttpResponse, ScanError> {
        let resp = send_http_request(
            url,
            HttpRequest { method: "POST", path: &url.base_path, content_type: Some(DEFAULT_SOAP_CONTENT_TYPE), body: xml.as_bytes(), max_body },
            timeouts,
            cancel,
        )?;
        Ok(resp)
    }

    /// Collects local non-loopback IPv4 interface addresses, placing standard RFC1918 LAN IPs
    /// ahead of virtual/CGNAT interfaces (such as VPN/Tailscale `100.64.0.0/10`) so WS-Discovery
    /// multicast reaches physical Wi-Fi/Ethernet scanners reliably on multi-NIC Windows hosts.
    fn local_lan_ipv4s() -> Vec<Ipv4Addr> {
        let mut addrs = Vec::new();
        let mut push_unique = |ip: Ipv4Addr| {
            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && !addrs.contains(&ip) {
                addrs.push(ip);
            }
        };

        if let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
            && sock.connect(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 80)).is_ok()
            && let Ok(SocketAddr::V4(local)) = sock.local_addr()
        {
            push_unique(*local.ip());
        }

        for env_key in ["COMPUTERNAME", "HOSTNAME"] {
            if let Ok(name) = std::env::var(env_key) {
                let trimmed = name.trim();
                if !trimmed.is_empty()
                    && let Ok(iter) = (trimmed, 0u16).to_socket_addrs()
                {
                    for sa in iter {
                        if let SocketAddr::V4(v4) = sa {
                            push_unique(*v4.ip());
                        }
                    }
                }
            }
        }

        addrs.sort_by_key(|ip| {
            let o = ip.octets();
            let is_rfc1918 = o[0] == 192 && o[1] == 168 || o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1]));
            let is_cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
            if is_rfc1918 {
                0u8
            } else if is_cgnat {
                2u8
            } else {
                1u8
            }
        });

        addrs
    }

    fn udp_probe_matches(target: SocketAddr, bind_ip: Ipv4Addr, timeout: Duration) -> Vec<WsdProbeMatch> {
        let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(bind_ip, 0)) else {
            return Vec::new();
        };
        let _ = sock.set_multicast_ttl_v4(2);
        let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));

        let probe = build_wsd_probe_xml(&next_message_id());
        if sock.send_to(probe.as_bytes(), target).is_err() {
            return Vec::new();
        }

        let start = Instant::now();
        let deadline = start + timeout;
        let mut sent_retry = false;
        let mut buf = [0u8; 16384];
        let mut matches = Vec::new();
        let mut seen_xaddrs = HashSet::new();
        while Instant::now() < deadline {
            if !sent_retry && matches.is_empty() && start.elapsed() >= Duration::from_millis(250) && timeout > Duration::from_millis(350) {
                let retry_probe = build_wsd_probe_xml(&next_message_id());
                let _ = sock.send_to(retry_probe.as_bytes(), target);
                sent_retry = true;
            }
            match sock.recv_from(&mut buf) {
                Ok((n, _peer)) => {
                    for mut m in parse_probe_matches(&buf[..n]) {
                        m.xaddrs.retain(|a| a.to_ascii_lowercase().starts_with("http://") && seen_xaddrs.insert(a.clone()));
                        if !m.xaddrs.is_empty() {
                            matches.push(m);
                        }
                    }
                }
                Err(_) => continue,
            }
        }
        matches
    }

    /// Probes every local interface at once, so a scanner behind any one of them gets the full
    /// `timeout` to answer. Matches keep the LAN-first order of [`local_lan_ipv4s`].
    fn discover_multicast_matches(timeout: Duration) -> Vec<WsdProbeMatch> {
        let target = SocketAddr::V4(SocketAddrV4::new(WSD_MULTICAST_ADDR, WSD_DISCOVERY_PORT));
        let local_ips = local_lan_ipv4s();
        let bind_targets: Vec<Ipv4Addr> = if local_ips.is_empty() { vec![Ipv4Addr::UNSPECIFIED] } else { local_ips };

        let per_iface: Vec<Vec<WsdProbeMatch>> = std::thread::scope(|scope| {
            let handles: Vec<_> = bind_targets.iter().map(|&bind_ip| scope.spawn(move || udp_probe_matches(target, bind_ip, timeout))).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
        });

        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for mut m in per_iface.into_iter().flatten() {
            m.xaddrs.retain(|a| seen.insert(a.clone()));
            if !m.xaddrs.is_empty() {
                out.push(m);
            }
        }
        out
    }

    fn query_metadata_for_scan_service(metadata_url: &str, wsa_to: Option<&str>, timeout: Duration) -> Result<WsdDeviceMetadata, ScanError> {
        let parsed = parse_http_url(metadata_url, "/", false)?;
        let to_addr = wsa_to.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&parsed.canonical);
        let req_xml = build_transfer_get_xml(to_addr, &next_message_id());
        let resp = post_soap(&parsed, &req_xml, HttpTimeouts { connect: timeout, read: timeout }, MAX_XML_BYTES, None)?;
        if resp.status != 200 {
            if let Some(fault) = extract_soap_fault_from_bytes(&resp.body) {
                return Err(ScanError::Protocol(format!("WSD WS-Transfer Get at {} returned HTTP {}: {fault}", parsed.canonical, resp.status)));
            }
            return Err(ScanError::Protocol(format!("WSD WS-Transfer Get at {} returned HTTP {}", parsed.canonical, resp.status)));
        }
        parse_transfer_get_response(&resp.body)
    }

    fn query_scanner_elements(scan_url: &str, timeout: Duration, cancel: Option<&AtomicBool>) -> Result<(ParsedUrl, WsdCapabilities), ScanError> {
        let parsed = parse_http_url(scan_url, "/", false)?;
        let req_xml = build_get_scanner_elements_xml(&parsed.canonical, &next_message_id());
        let resp = post_soap(&parsed, &req_xml, HttpTimeouts { connect: timeout, read: timeout }, MAX_XML_BYTES, cancel)?;
        if resp.status != 200 {
            if let Some(fault) = extract_soap_fault_from_bytes(&resp.body) {
                return Err(ScanError::Protocol(format!("WSD GetScannerElements at {} returned HTTP {}: {fault}", parsed.canonical, resp.status)));
            }
            return Err(ScanError::Protocol(format!("WSD GetScannerElements at {} returned HTTP {}", parsed.canonical, resp.status)));
        }
        let caps = parse_scanner_elements_response(&resp.body)?;
        Ok((parsed, caps))
    }

    fn resolve_from_probe_match(m: &WsdProbeMatch, timeout: Duration, cancel: Option<&AtomicBool>) -> Result<ResolvedWsdTarget, ScanError> {
        let mut last_err = None;
        let wsa_to = (!m.endpoint_id.is_empty()).then_some(m.endpoint_id.as_str());
        for xaddr in &m.xaddrs {
            match query_metadata_for_scan_service(xaddr, wsa_to, timeout) {
                Ok(meta) => {
                    for svc_url in meta.scan_service_urls {
                        match query_scanner_elements(&svc_url, timeout, cancel) {
                            Ok((scan_url, caps)) => {
                                return Ok(ResolvedWsdTarget { scan_url, caps, fallback_name: meta.friendly_name });
                            }
                            Err(err) => last_err = Some(err),
                        }
                    }
                }
                Err(err) => last_err = Some(err),
            }
        }
        Err(last_err.unwrap_or_else(|| ScanError::DeviceNotFound("WSD probe match exposed no ScannerServiceType".into())))
    }

    fn resolve_target_from_url_or_host(raw: &str, timeout: Duration, cancel: Option<&AtomicBool>) -> Result<ResolvedWsdTarget, ScanError> {
        let parsed_input = parse_http_url(raw, "", false)?;
        let has_explicit_path = !parsed_input.base_path.is_empty() && parsed_input.base_path != "/";

        // 1) If the caller passed a direct WSD Scan Service URL, try GetScannerElements first.
        if has_explicit_path {
            if let Ok((scan_url, caps)) = query_scanner_elements(&parsed_input.canonical, timeout, cancel) {
                return Ok(ResolvedWsdTarget { scan_url, caps, fallback_name: None });
            }
            // Or it might be a WS-Transfer metadata XAddr such as `/wsd/pnpx-metadata.cgi`.
            if let Ok(meta) = query_metadata_for_scan_service(&parsed_input.canonical, None, timeout) {
                for svc_url in meta.scan_service_urls {
                    if let Ok((scan_url, caps)) = query_scanner_elements(&svc_url, timeout, cancel) {
                        return Ok(ResolvedWsdTarget { scan_url, caps, fallback_name: meta.friendly_name });
                    }
                }
            }
        }

        // 2) Unicast WS-Discovery Probe to <ip>:3702 preserves `EndpointReference/Address` (`urn:uuid:...`)
        //    needed as `<wsa:To>` for strict WS-Transfer Get devices such as Canon PIXMA G3010.
        let mut last_err = None;
        let unicast_ip = parsed_input.host.parse::<Ipv4Addr>().ok().or_else(|| {
            (parsed_input.host.as_str(), 0u16).to_socket_addrs().ok()?.find_map(|sa| match sa {
                SocketAddr::V4(v4) => Some(*v4.ip()),
                SocketAddr::V6(_) => None,
            })
        });
        if let Some(ip) = unicast_ip {
            let bind_ip = local_lan_ipv4s().into_iter().next().unwrap_or(Ipv4Addr::UNSPECIFIED);
            for m in udp_probe_matches(SocketAddr::V4(SocketAddrV4::new(ip, WSD_DISCOVERY_PORT)), bind_ip, Duration::from_millis(900)) {
                match resolve_from_probe_match(&m, timeout, cancel) {
                    Ok(resolved) => return Ok(resolved),
                    Err(err) => {
                        if last_err.is_none() {
                            last_err = Some(err);
                        }
                    }
                }
            }
        }

        // 3) Fallback well-known Canon scan service & metadata paths if UDP 3702 unicast is unavailable.
        let host_prefix = if parsed_input.host.contains(':') { format!("[{}]", parsed_input.host) } else { parsed_input.host.clone() };
        let direct_scan_url = format!("http://{host_prefix}:{port}{COMMON_CANON_SCANSERVICE_PATH}", port = parsed_input.port);
        match query_scanner_elements(&direct_scan_url, timeout, cancel) {
            Ok((scan_url, caps)) => return Ok(ResolvedWsdTarget { scan_url, caps, fallback_name: None }),
            Err(err) => {
                if last_err.is_none() {
                    last_err = Some(err);
                }
            }
        }

        let fallback_meta = format!("http://{host_prefix}:{port}{COMMON_CANON_METADATA_PATH}", port = parsed_input.port);
        if let Ok(meta) = query_metadata_for_scan_service(&fallback_meta, None, timeout) {
            for svc_url in meta.scan_service_urls {
                match query_scanner_elements(&svc_url, timeout, cancel) {
                    Ok((scan_url, caps)) => return Ok(ResolvedWsdTarget { scan_url, caps, fallback_name: meta.friendly_name }),
                    Err(err) => {
                        if last_err.is_none() {
                            last_err = Some(err);
                        }
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| ScanError::DeviceNotFound(format!("no WSD scanner service found at {raw}"))))
    }

    fn device_from_target(target: &ResolvedWsdTarget) -> ScanDevice {
        let name = target
            .caps
            .scanner_name
            .clone()
            .or_else(|| target.fallback_name.clone())
            .unwrap_or_else(|| format!("WSD Scanner ({})", target.scan_url.host));
        ScanDevice {
            id: target.scan_url.canonical.clone(),
            name,
            backend: ScanBackendKind::Wsd,
            supports_adf: target.caps.has_adf,
            supports_vendor_ui: false,
        }
    }

    pub(super) fn probe_endpoint(host_or_url: &str, timeout: Duration) -> Result<(ScanDevice, WsdCapabilities), ScanError> {
        let target = resolve_target_from_url_or_host(host_or_url, timeout, None)?;
        let dev = device_from_target(&target);
        Ok((dev, target.caps))
    }

    pub(super) fn discover(backend: &WsdBackend) -> Vec<ScanDevice> {
        let mut devices = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        for raw in &backend.endpoints {
            if let Ok((dev, caps)) = probe_endpoint(raw, METADATA_TIMEOUT.min(backend.discovery_timeout.max(Duration::from_secs(2))))
                && seen_ids.insert(dev.id.clone())
            {
                if let Ok(mut guard) = backend.cached_caps.lock() {
                    guard.insert(dev.id.clone(), caps);
                }
                devices.push(dev);
            }
        }

        if backend.enable_discovery {
            let matches = discover_multicast_matches(backend.discovery_timeout);
            let resolved: Vec<Option<ResolvedWsdTarget>> = std::thread::scope(|scope| {
                let handles: Vec<_> = matches.iter().map(|m| scope.spawn(move || resolve_from_probe_match(m, METADATA_TIMEOUT, None).ok())).collect();
                handles.into_iter().map(|h| h.join().ok().flatten()).collect()
            });
            for target in resolved.into_iter().flatten() {
                let dev = device_from_target(&target);
                if seen_ids.insert(dev.id.clone()) {
                    if let Ok(mut guard) = backend.cached_caps.lock() {
                        guard.insert(dev.id.clone(), target.caps);
                    }
                    devices.push(dev);
                }
            }
        }

        devices
    }

    fn cancel_job_best_effort(scan_url: &ParsedUrl, job_id: &str) {
        let xml = build_cancel_job_xml(&scan_url.canonical, &next_message_id(), job_id);
        let _ = post_soap(scan_url, &xml, HttpTimeouts { connect: Duration::from_secs(2), read: Duration::from_secs(2) }, MAX_XML_BYTES, None);
    }

    pub(super) fn scan(backend: &WsdBackend, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
        if req.backend != ScanBackendKind::Wsd {
            let err = ScanError::UnsupportedBackend(req.backend);
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }
        if cancel.load(Ordering::Acquire) {
            sink(ScanEvent::Cancelled);
            return Err(ScanError::Cancelled);
        }

        let target_raw = if req.device_id.trim().is_empty() { backend.endpoints.first().cloned().unwrap_or_default() } else { req.device_id.clone() };
        if target_raw.trim().is_empty() {
            let err = ScanError::DeviceNotFound("missing WSD scanner endpoint".into());
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }

        let cached = backend.cached_caps.lock().ok().and_then(|g| g.get(&target_raw).cloned());
        let (scan_url, caps) = if let Some(c) = cached
            && let Ok(parsed) = parse_http_url(&target_raw, "/", false)
            && !parsed.base_path.is_empty()
            && parsed.base_path != "/"
        {
            (parsed, Some(c))
        } else {
            match resolve_target_from_url_or_host(&target_raw, METADATA_TIMEOUT, Some(&cancel)) {
                Ok(resolved) => {
                    if let Ok(mut guard) = backend.cached_caps.lock() {
                        guard.insert(resolved.scan_url.canonical.clone(), resolved.caps.clone());
                    }
                    (resolved.scan_url, Some(resolved.caps))
                }
                Err(ScanError::Cancelled) => {
                    sink(ScanEvent::Cancelled);
                    return Err(ScanError::Cancelled);
                }
                Err(err) => {
                    sink(ScanEvent::Error(err.to_string()));
                    return Err(err);
                }
            }
        };

        if let Some(caps) = &caps {
            match scan_epson_page(&scan_url.host, backend.epson_port, req, caps, &cancel, sink) {
                Ok(Some(page)) => {
                    sink(ScanEvent::Page(page));
                    sink(ScanEvent::Done { pages: 1 });
                    return Ok(());
                }
                Ok(None) => {}
                Err(err) => {
                    sink(if err == ScanError::Cancelled { ScanEvent::Cancelled } else { ScanEvent::Error(err.to_string()) });
                    return Err(err);
                }
            }
        }

        sink(ScanEvent::Progress { message: format!("Creating WSD scan job on {}...", scan_url.host), fraction: None });

        let job_spec = match build_create_scan_job_xml(&scan_url.canonical, &next_message_id(), req, caps.as_ref()) {
            Ok(j) => j,
            Err(err) => {
                sink(ScanEvent::Error(err.to_string()));
                return Err(err);
            }
        };

        let meta_timeouts = HttpTimeouts { connect: METADATA_TIMEOUT, read: backend.transfer_timeout.min(Duration::from_secs(10)) };
        let retry_backoff = backend.discovery_timeout.min(Duration::from_millis(1200));
        let mut create_resp = None;
        for attempt in 0..2 {
            let attempt_xml = if attempt == 0 {
                job_spec.xml.clone()
            } else {
                match build_create_scan_job_xml(&scan_url.canonical, &next_message_id(), req, caps.as_ref()) {
                    Ok(j) => j.xml,
                    Err(err) => {
                        sink(ScanEvent::Error(err.to_string()));
                        return Err(err);
                    }
                }
            };
            let resp = match post_soap(&scan_url, &attempt_xml, meta_timeouts, MAX_XML_BYTES, Some(&cancel)) {
                Ok(r) => r,
                Err(ScanError::Cancelled) => {
                    sink(ScanEvent::Cancelled);
                    return Err(ScanError::Cancelled);
                }
                Err(err) => {
                    sink(ScanEvent::Error(err.to_string()));
                    return Err(err);
                }
            };
            let is_busy_fault =
                resp.status != 200 && extract_soap_fault_from_bytes(&resp.body).is_some_and(|fault| fault.contains("ServerErrorNotAcceptingJobs"));
            if attempt == 0 && is_busy_fault {
                if !sleep_unless_cancelled(retry_backoff, &cancel) {
                    sink(ScanEvent::Cancelled);
                    return Err(ScanError::Cancelled);
                }
                continue;
            }
            create_resp = Some(resp);
            break;
        }
        let create_resp = create_resp.ok_or_else(|| ScanError::Protocol("WSD CreateScanJob produced no HTTP response".into()))?;
        if create_resp.status != 200 {
            let err = match extract_soap_fault_from_bytes(&create_resp.body) {
                Some(fault) if fault.contains("ServerErrorNotAcceptingJobs") => ScanError::Backend(format!(
                    "WSD scanner is busy or not accepting jobs ({fault}); check the printer panel or power-cycle the scanner and try again"
                )),
                Some(fault) => ScanError::Backend(format!("WSD CreateScanJob failed: {fault}")),
                None => ScanError::Protocol(format!("WSD CreateScanJob returned HTTP {}", create_resp.status)),
            };
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }

        let created = match parse_create_scan_job_response(&create_resp.body) {
            Ok(c) => c,
            Err(err) => {
                sink(ScanEvent::Error(err.to_string()));
                return Err(err);
            }
        };

        let effective_dpi = f64::from(created.final_dpi.unwrap_or(job_spec.dpi));
        let transfer_timeouts = HttpTimeouts { connect: METADATA_TIMEOUT, read: backend.transfer_timeout };
        let max_pages = if req.source == ScanSource::Flatbed { 1usize } else { 512usize };
        let mut page_count = 0usize;

        while page_count < max_pages {
            if cancel.load(Ordering::Acquire) {
                cancel_job_best_effort(&scan_url, &created.job_id);
                sink(ScanEvent::Cancelled);
                return Err(ScanError::Cancelled);
            }

            sink(ScanEvent::Progress { message: format!("Acquiring WSD page {}...", page_count + 1), fraction: None });

            let ret_xml = build_retrieve_image_xml(&scan_url.canonical, &next_message_id(), &created.job_id, &created.job_token);
            let resp = match post_soap(&scan_url, &ret_xml, transfer_timeouts, MAX_IMAGE_BYTES, Some(&cancel)) {
                Ok(r) => r,
                Err(ScanError::Cancelled) => {
                    cancel_job_best_effort(&scan_url, &created.job_id);
                    sink(ScanEvent::Cancelled);
                    return Err(ScanError::Cancelled);
                }
                Err(err) => {
                    cancel_job_best_effort(&scan_url, &created.job_id);
                    sink(ScanEvent::Error(err.to_string()));
                    return Err(err);
                }
            };

            if resp.status != 200 && !(400..600).contains(&resp.status) {
                cancel_job_best_effort(&scan_url, &created.job_id);
                let err = ScanError::Protocol(format!("WSD RetrieveImage returned unexpected HTTP {}", resp.status));
                sink(ScanEvent::Error(err.to_string()));
                return Err(err);
            }

            let ct = resp.header("Content-Type");
            match extract_wsd_image_payload(ct, &resp.body) {
                Ok(super::WsdImagePayload::NoMoreImages) => break,
                Ok(super::WsdImagePayload::Image(img_bytes)) => {
                    let page = match escl_bytes_to_scanned_page(img_bytes, effective_dpi)
                        .and_then(|p| apply_requested_color_mode(p, job_spec.software_color))
                    {
                        Ok(p) => p,
                        Err(err) => {
                            cancel_job_best_effort(&scan_url, &created.job_id);
                            sink(ScanEvent::Error(err.to_string()));
                            return Err(err);
                        }
                    };
                    page_count = page_count.saturating_add(1);
                    sink(ScanEvent::Page(page));
                }
                Err(err) => {
                    cancel_job_best_effort(&scan_url, &created.job_id);
                    sink(ScanEvent::Error(err.to_string()));
                    return Err(err);
                }
            }
        }

        if page_count == 0 {
            let err = ScanError::EmptyPages;
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }

        sink(ScanEvent::Done { pages: page_count });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::{
        WsdBackend, WsdCapabilities, WsdImagePayload, apply_requested_color_mode, build_create_scan_job_xml, extract_multipart_boundary,
        extract_wsd_image_payload, next_message_id, parse_create_scan_job_response, parse_probe_matches, parse_scanner_elements_response,
        parse_transfer_get_response,
    };
    use crate::types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanEvent, ScanRequest, ScanSource, ScannedPage};

    const CANON_PROBE_MATCH: &[u8] = br#"<?xml version='1.0' ?>
<soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:wsdisco="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:wsdp="http://schemas.xmlsoap.org/ws/2006/02/devprof" xmlns:wprt="http://schemas.microsoft.com/windows/2006/08/wdp/print" xmlns:wscn="http://schemas.microsoft.com/windows/2006/08/wdp/scan">
<soap:Body><wsdisco:ProbeMatches><wsdisco:ProbeMatch>
  <wsa:EndpointReference><wsa:Address>urn:uuid:00000000-0000-1000-8000-020000000001</wsa:Address></wsa:EndpointReference>
  <wsdisco:Types>wsdp:Device wprt:PrintDeviceType wscn:ScanDeviceType</wsdisco:Types>
  <wsdisco:XAddrs>http://192.168.1.203:80/wsd/pnpx-metadata.cgi</wsdisco:XAddrs>
</wsdisco:ProbeMatch></wsdisco:ProbeMatches></soap:Body>
</soap:Envelope>"#;

    const CANON_MEX_GET: &[u8] = br#"<?xml version='1.0' ?>
<soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:mex="http://schemas.xmlsoap.org/ws/2004/09/mex" xmlns:wsdp="http://schemas.xmlsoap.org/ws/2006/02/devprof" xmlns:wprt="http://schemas.microsoft.com/windows/2006/08/wdp/print" xmlns:wscn="http://schemas.microsoft.com/windows/2006/08/wdp/scan">
<soap:Body><mex:Metadata>
  <mex:MetadataSection Dialect="http://schemas.xmlsoap.org/ws/2006/02/devprof/ThisDevice">
    <wsdp:ThisDevice><wsdp:FriendlyName xml:lang="en-US">G3010 series _000001000000</wsdp:FriendlyName></wsdp:ThisDevice>
  </mex:MetadataSection>
  <mex:MetadataSection Dialect="http://schemas.xmlsoap.org/ws/2006/02/devprof/Relationship">
    <wsdp:Relationship Type="http://schemas.xmlsoap.org/ws/2006/02/devprof/host">
      <wsdp:Hosted>
        <wsa:EndpointReference><wsa:Address>http://192.168.1.203:80/wsd/printservice.cgi</wsa:Address></wsa:EndpointReference>
        <wsdp:Types>wprt:PrinterServiceType</wsdp:Types>
      </wsdp:Hosted>
      <wsdp:Hosted>
        <wsa:EndpointReference><wsa:Address>http://192.168.1.203:80/wsd/scanservice.cgi</wsa:Address></wsa:EndpointReference>
        <wsdp:Types>wscn:ScannerServiceType</wsdp:Types>
      </wsdp:Hosted>
    </wsdp:Relationship>
  </mex:MetadataSection>
</mex:Metadata></soap:Body>
</soap:Envelope>"#;

    const CANON_SCANNER_ELEMENTS: &[u8] = br#"<?xml version='1.0' ?>
<soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wscn="http://schemas.microsoft.com/windows/2006/08/wdp/scan">
<soap:Body><wscn:GetScannerElementsResponse><wscn:ScannerElements>
  <wscn:ElementData Name="wscn:ScannerDescription" Valid="true">
    <wscn:ScannerDescription><wscn:ScannerName>Canon G3010 series Scanner</wscn:ScannerName></wscn:ScannerDescription>
  </wscn:ElementData>
  <wscn:ElementData Name="wscn:ScannerConfiguration" Valid="true">
    <wscn:ScannerConfiguration>
      <wscn:DeviceSettings>
        <wscn:FormatsSupported><wscn:FormatValue>exif</wscn:FormatValue></wscn:FormatsSupported>
        <wscn:CompressionQualityFactorSupported><wscn:MinValue>50</wscn:MinValue><wscn:MaxValue>50</wscn:MaxValue></wscn:CompressionQualityFactorSupported>
        <wscn:ContentTypesSupported><wscn:ContentTypeValue>Text</wscn:ContentTypeValue><wscn:ContentTypeValue>Photo</wscn:ContentTypeValue></wscn:ContentTypesSupported>
      </wscn:DeviceSettings>
      <wscn:Platen>
        <wscn:PlatenResolutions><wscn:Widths><wscn:Width>150</wscn:Width><wscn:Width>300</wscn:Width><wscn:Width>600</wscn:Width></wscn:Widths><wscn:Heights><wscn:Height>150</wscn:Height><wscn:Height>300</wscn:Height><wscn:Height>600</wscn:Height></wscn:Heights></wscn:PlatenResolutions>
        <wscn:PlatenColor><wscn:ColorEntry>RGB24</wscn:ColorEntry></wscn:PlatenColor>
        <wscn:PlatenMinimumSize><wscn:Width>20</wscn:Width><wscn:Height>20</wscn:Height></wscn:PlatenMinimumSize>
        <wscn:PlatenMaximumSize><wscn:Width>8500</wscn:Width><wscn:Height>11680</wscn:Height></wscn:PlatenMaximumSize>
      </wscn:Platen>
    </wscn:ScannerConfiguration>
  </wscn:ElementData>
</wscn:ScannerElements></wscn:GetScannerElementsResponse></soap:Body>
</soap:Envelope>"#;

    fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for x in 0..(width * height) {
            let v = if (x % 2) == 0 { 240u8 } else { 30u8 };
            rgb.extend_from_slice(&[v, v.wrapping_sub(20), 100]);
        }
        let img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Rgb, rgb).unwrap();
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
    }

    #[test]
    fn parses_canon_g3010_probe_mex_and_capabilities_and_clamps_job() {
        let probes = parse_probe_matches(CANON_PROBE_MATCH);
        assert_eq!(probes.len(), 1);
        assert!(probes[0].is_scanner);
        assert_eq!(probes[0].xaddrs, vec!["http://192.168.1.203:80/wsd/pnpx-metadata.cgi"]);

        let meta = parse_transfer_get_response(CANON_MEX_GET).unwrap();
        assert_eq!(meta.scan_service_urls, vec!["http://192.168.1.203:80/wsd/scanservice.cgi"]);

        let caps = parse_scanner_elements_response(CANON_SCANNER_ELEMENTS).unwrap();
        assert_eq!(caps.scanner_name.as_deref(), Some("Canon G3010 series Scanner"));
        assert!(caps.has_platen);
        assert!(!caps.has_adf);
        assert_eq!(caps.platen_dpis, vec![150, 300, 600]);
        assert_eq!(caps.platen_max_size, Some((8500, 11680)));

        let req = ScanRequest {
            device_id: "http://192.168.1.203:80/wsd/scanservice.cgi".into(),
            backend: ScanBackendKind::Wsd,
            source: ScanSource::Flatbed,
            color: ColorMode::Grayscale,
            dpi: 250,
            paper: PaperSize::A4,
            show_vendor_ui: false,
            fast: false,
        };
        let job = build_create_scan_job_xml(&req.device_id, "urn:uuid:1", &req, Some(&caps)).unwrap();
        assert_eq!(job.dpi, 300);
        assert_eq!(job.software_color, Some(ColorMode::Grayscale));
        assert!(job.xml.contains("<wscn:Format>exif</wscn:Format>"));
        assert!(job.xml.contains("<wscn:CompressionQualityFactor>50</wscn:CompressionQualityFactor>"));
        assert!(job.xml.contains("<wscn:ContentType>Text</wscn:ContentType>"));
        assert!(job.xml.contains("<wscn:ColorProcessing>RGB24</wscn:ColorProcessing>"));
        assert!(job.xml.contains("<wscn:ScanRegionHeight>11680</wscn:ScanRegionHeight>"));
    }

    #[test]
    fn message_ids_are_random_v4_uuids_that_share_no_fixed_prefix() {
        let ids: Vec<String> = (0..64).map(|_| next_message_id()).collect();
        for id in &ids {
            let groups: Vec<&str> = id.strip_prefix("urn:uuid:").unwrap().split('-').collect();
            assert_eq!(groups.iter().map(|g| g.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12], "{id}");
            assert!(groups.iter().all(|g| g.bytes().all(|b| b.is_ascii_hexdigit())), "{id}");
            assert!(groups[2].starts_with('4'), "{id}");
            assert!(groups[3].starts_with(['8', '9', 'a', 'b']), "{id}");
        }
        // A repeatable ID would make the next app launch look like a duplicate to the scanner.
        let prefixes: std::collections::HashSet<&str> = ids.iter().map(|id| &id["urn:uuid:".len()..][..8]).collect();
        assert!(prefixes.len() > 60, "message IDs look sequential: {ids:?}");
    }

    #[test]
    fn requests_raw_tiff_for_single_channel_pages_and_jpeg_for_color() {
        let caps = WsdCapabilities {
            has_platen: true,
            formats: vec!["exif".into(), "tiff-single-uncompressed".into()],
            platen_dpis: vec![100, 300, 600],
            platen_colors: vec!["RGB24".into(), "Grayscale8".into(), "BlackAndWhite1".into()],
            ..Default::default()
        };
        let format_for = |color, dpi, caps: &WsdCapabilities| {
            let req = ScanRequest { backend: ScanBackendKind::Wsd, color, dpi, ..Default::default() };
            let xml = build_create_scan_job_xml("http://127.0.0.1/scan", "urn:uuid:1", &req, Some(caps)).unwrap().xml;
            let start = xml.find("<wscn:Format>").unwrap() + "<wscn:Format>".len();
            xml[start..].split('<').next().unwrap().to_owned()
        };

        assert_eq!(format_for(ColorMode::Grayscale, 300, &caps), "tiff-single-uncompressed");
        assert_eq!(format_for(ColorMode::BlackWhite, 300, &caps), "tiff-single-uncompressed");
        assert_eq!(format_for(ColorMode::Color, 300, &caps), "exif");
        assert_eq!(format_for(ColorMode::Grayscale, 600, &caps), "exif");

        let jpeg_only = WsdCapabilities { formats: vec!["exif".into()], ..caps };
        assert_eq!(format_for(ColorMode::Grayscale, 300, &jpeg_only), "exif");
    }

    #[test]
    fn parses_mtom_multipart_image_and_no_images_fault() {
        let ct = r#"Multipart/Related;boundary="WSD_BOUNDARY_123";type="application/xop+xml";start="<soap@wsd>""#;
        assert_eq!(extract_multipart_boundary(ct).as_deref(), Some("WSD_BOUNDARY_123"));

        let png = sample_png(8, 8);
        let mut mtom = Vec::new();
        mtom.extend_from_slice(
            b"--WSD_BOUNDARY_123\r\nContent-Type: application/xop+xml\r\nContent-ID: <soap@wsd>\r\n\r\n\
            <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:xop=\"http://www.w3.org/2004/08/xop/include\" xmlns:wscn=\"http://schemas.microsoft.com/windows/2006/08/wdp/scan\">\
            <soap:Body><wscn:RetrieveImageResponse><wscn:ScanData><xop:Include href=\"cid:img@wsd\"/></wscn:ScanData></wscn:RetrieveImageResponse></soap:Body></soap:Envelope>\
            \r\n--WSD_BOUNDARY_123\r\nContent-Type: image/jpeg\r\nContent-ID: <img@wsd>\r\n\r\n",
        );
        mtom.extend_from_slice(&png);
        mtom.extend_from_slice(b"\r\n--WSD_BOUNDARY_123--\r\n");

        match extract_wsd_image_payload(Some(ct), &mtom).unwrap() {
            WsdImagePayload::Image(bytes) => assert_eq!(bytes, png.as_slice()),
            WsdImagePayload::NoMoreImages => panic!("expected image bytes"),
        }

        let no_img_fault = br#"<soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope"><soap:Body><soap:Fault><soap:Code><soap:Subcode><soap:Value>wscn:ClientErrorNoImagesAvailable</soap:Value></soap:Subcode></soap:Code></soap:Fault></soap:Body></soap:Envelope>"#;
        assert_eq!(extract_wsd_image_payload(Some("application/soap+xml"), no_img_fault).unwrap(), WsdImagePayload::NoMoreImages);

        let gray =
            apply_requested_color_mode(ScannedPage { png_bytes: png, width: 8, height: 8, dpi: 150.0, rotation_deg: 0 }, Some(ColorMode::Grayscale))
                .unwrap();
        let decoded = craft_image_codecs::decode(&gray.png_bytes).unwrap();
        assert_eq!(decoded.layout(), craft_image_codecs::ChannelLayout::Gray);
    }

    fn read_full_http_request(stream: &mut std::net::TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
            let Ok(n) = stream.read(&mut buf) else { break };
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        if let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]).to_string();
            let content_len = hdr_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("Content-Length").then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            let total_needed = hdr_end + 4 + content_len;
            while raw.len() < total_needed {
                let Ok(n) = stream.read(&mut buf) else { break };
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    #[test]
    fn loopback_wsd_server_discovers_and_scans_page() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let png = sample_png(12, 16);
        let png_clone = png.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        listener.set_nonblocking(true).unwrap();

        let handle = thread::spawn(move || {
            while !stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let req_str = read_full_http_request(&mut stream);
                if req_str.contains("transfer/Get") {
                    let body = String::from_utf8_lossy(CANON_MEX_GET)
                        .replace("http://192.168.1.203:80/wsd/scanservice.cgi", &format!("http://127.0.0.1:{port}/wsd/scanservice.cgi"));
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if req_str.contains("/wsd/pnpx-metadata.cgi") {
                    let body = b"";
                    let resp = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = body;
                } else if req_str.contains("GetScannerElements") {
                    let body = CANON_SCANNER_ELEMENTS;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(body);
                } else if req_str.contains("CreateScanJob") {
                    let body = br#"<soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wscn="http://schemas.microsoft.com/windows/2006/08/wdp/scan"><soap:Body><wscn:CreateScanJobResponse><wscn:JobId>42</wscn:JobId><wscn:JobToken>tok-1</wscn:JobToken><wscn:DocumentFinalParameters><wscn:MediaSides><wscn:MediaFront><wscn:Resolution><wscn:Width>150</wscn:Width><wscn:Height>150</wscn:Height></wscn:Resolution></wscn:MediaFront></wscn:MediaSides></wscn:DocumentFinalParameters></wscn:CreateScanJobResponse></soap:Body></soap:Envelope>"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(body);
                } else if req_str.contains("RetrieveImage") {
                    assert!(req_str.contains("<wscn:JobId>42</wscn:JobId>"));
                    let mut body = Vec::new();
                    body.extend_from_slice(b"--BND\r\nContent-Type: application/xop+xml\r\n\r\n<soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:xop=\"http://www.w3.org/2004/08/xop/include\"><soap:Body><xop:Include href=\"cid:p1\"/></soap:Body></soap:Envelope>\r\n--BND\r\nContent-Type: image/png\r\nContent-ID: <p1>\r\n\r\n");
                    body.extend_from_slice(&png_clone);
                    body.extend_from_slice(b"\r\n--BND--\r\n");
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: Multipart/Related;boundary=\"BND\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(&body);
                }
            }
        });

        let meta_url = format!("http://127.0.0.1:{port}/wsd/pnpx-metadata.cgi");
        let backend = WsdBackend::with_endpoints(vec![meta_url]);
        let devs = backend.discover().unwrap();
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].backend, ScanBackendKind::Wsd);
        assert_eq!(devs[0].name, "Canon G3010 series Scanner");

        let created =
            parse_create_scan_job_response(br#"<CreateScanJobResponse><JobId>1</JobId><JobToken>t</JobToken></CreateScanJobResponse>"#).unwrap();
        assert_eq!(created.job_id, "1");

        let events = Arc::new(Mutex::new(Vec::new()));
        let sink_events = Arc::clone(&events);
        backend
            .scan(
                &ScanRequest { device_id: devs[0].id.clone(), backend: ScanBackendKind::Wsd, dpi: 150, ..Default::default() },
                Arc::new(AtomicBool::new(false)),
                &|ev| sink_events.lock().unwrap().push(ev),
            )
            .unwrap();

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = handle.join();
        let captured = events.lock().unwrap();
        let page = captured.iter().find_map(|e| if let ScanEvent::Page(p) = e { Some(p) } else { None }).unwrap();
        assert_eq!(page.width, 12);
        assert_eq!(page.height, 16);
        assert!((page.dpi - 150.0).abs() < 0.01);
        assert!(matches!(captured.last(), Some(ScanEvent::Done { pages: 1 })));
    }

    #[test]
    fn epson_flatbeds_scan_over_their_native_service() {
        let image = craft_image_codecs::Image::from_u8(16, 24, craft_image_codecs::ChannelLayout::Gray, vec![200; 16 * 24]).unwrap();
        let jpeg = craft_image_codecs::encode(&image, craft_image_codecs::Format::Jpeg, &craft_image_codecs::EncodeOptions::default()).unwrap();
        let scanner = crate::epson::fake::FakeScanner::start(jpeg, 0);

        // Nothing answers WSD at this address, so a page can only come from the native service.
        let device_id = "http://127.0.0.1:9/WDP/SCAN".to_owned();
        let mut backend = WsdBackend::without_discovery();
        backend.epson_port = scanner.port;
        let caps = WsdCapabilities { scanner_name: Some("EPSON123456 (L3250 Series)".into()), has_platen: true, ..Default::default() };
        backend.cached_caps.lock().unwrap().insert(device_id.clone(), caps);
        let request = ScanRequest { device_id, backend: ScanBackendKind::Wsd, color: ColorMode::Grayscale, dpi: 300, ..Default::default() };

        // A fast page arrives with 200 lines per inch and is stretched back to square 300 dpi pixels.
        for (fast, height) in [(false, 24), (true, 36)] {
            let events = Mutex::new(Vec::new());
            let request = ScanRequest { fast, ..request.clone() };
            backend.scan(&request, Arc::new(AtomicBool::new(false)), &|event| events.lock().unwrap().push(event)).unwrap();
            let events = events.into_inner().unwrap();
            let page = events.iter().find_map(|event| if let ScanEvent::Page(page) = event { Some(page) } else { None }).unwrap();
            assert_eq!((page.width, page.height, page.dpi), (16, height, 300.0));
            assert!(matches!(events.last(), Some(ScanEvent::Done { pages: 1 })));
        }
    }

    #[test]
    fn reports_soap_fault_on_http_500_create_scan_job() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let create_attempts = Arc::new(AtomicUsize::new(0));
        let create_attempts_srv = Arc::clone(&create_attempts);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        listener.set_nonblocking(true).unwrap();

        let handle = thread::spawn(move || {
            while !stop_srv.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let req_str = read_full_http_request(&mut stream);
                if req_str.contains("GetScannerElements") {
                    let body = CANON_SCANNER_ELEMENTS;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(body);
                } else if req_str.contains("CreateScanJob") {
                    create_attempts_srv.fetch_add(1, Ordering::Relaxed);
                    let body = br#"<?xml version='1.0' ?><soap:Envelope xmlns:soap="http://www.w3.org/2003/05/soap-envelope" xmlns:wscn="http://schemas.microsoft.com/windows/2006/08/wdp/scan"><soap:Body><soap:Fault><soap:Code><soap:Value>soap:Receiver</soap:Value><soap:Subcode><soap:Value>wscn:ServerErrorNotAcceptingJobs</soap:Value></soap:Subcode></soap:Code><soap:Reason><soap:Text xml:lang="en">The service is temporarily blocked and can't accept new job or document requests.</soap:Text></soap:Reason></soap:Fault></soap:Body></soap:Envelope>"#;
                    let resp = format!(
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(body);
                }
            }
        });

        let scan_url = format!("http://127.0.0.1:{port}/wsd/scanservice.cgi");
        let backend = WsdBackend::without_discovery().with_discovery_timeout(std::time::Duration::from_millis(50));
        let err = backend
            .scan(
                &ScanRequest { device_id: scan_url, backend: ScanBackendKind::Wsd, dpi: 150, ..Default::default() },
                Arc::new(AtomicBool::new(false)),
                &|_| {},
            )
            .unwrap_err();

        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();

        assert_eq!(create_attempts.load(Ordering::Relaxed), 2);
        match err {
            crate::types::ScanError::Backend(msg) => assert!(msg.contains("ServerErrorNotAcceptingJobs"), "unexpected message: {msg}"),
            other => panic!("expected ScanError::Backend with SOAP fault, got {other:?}"),
        }
    }
}
