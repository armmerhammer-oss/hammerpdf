use std::fmt;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Identifies which scanner transport or test stub provides a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScanBackendKind {
    Wia,
    Twain32,
    Escl,
    Wsd,
    Mock,
}

impl ScanBackendKind {
    /// Human-readable short badge label for UI and logs.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Wia => "WIA",
            Self::Twain32 => "TWAIN-32",
            Self::Escl => "eSCL",
            Self::Wsd => "WSD",
            Self::Mock => "Mock",
        }
    }
}

impl fmt::Display for ScanBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Paper feed path on the scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScanSource {
    #[default]
    Flatbed,
    Adf,
    Duplex,
}

/// Color mode requested from the scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorMode {
    #[default]
    Color,
    Grayscale,
    BlackWhite,
}

/// Target scan frame size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PaperSize {
    #[default]
    A4,
    Letter,
    Legal,
    Auto,
}

/// A discovered scanner device reported by a backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanDevice {
    pub id: String,
    pub name: String,
    pub backend: ScanBackendKind,
    pub supports_adf: bool,
    pub supports_vendor_ui: bool,
}

impl ScanDevice {
    /// Whether [`ScanRequest::fast`] has an effect: only flatbed pages of Epson network scanners.
    pub fn offers_fast_scan(&self, source: ScanSource) -> bool {
        self.backend == ScanBackendKind::Wsd && source == ScanSource::Flatbed && is_epson(&self.name)
    }
}

pub(crate) fn is_epson(scanner_name: &str) -> bool {
    scanner_name.to_ascii_uppercase().contains("EPSON")
}

/// Parameters for a single scan job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRequest {
    pub device_id: String,
    pub backend: ScanBackendKind,
    pub source: ScanSource,
    pub color: ColorMode,
    pub dpi: u32,
    pub paper: PaperSize,
    pub show_vendor_ui: bool,
    /// Trade vertical sharpness for speed where the scanner allows it (see [`ScanDevice::offers_fast_scan`]).
    pub fast: bool,
}

impl Default for ScanRequest {
    fn default() -> Self {
        Self {
            device_id: String::new(),
            backend: ScanBackendKind::Mock,
            source: ScanSource::Flatbed,
            color: ColorMode::Color,
            dpi: 300,
            paper: PaperSize::A4,
            show_vendor_ui: false,
            fast: false,
        }
    }
}

/// One acquired page image ready for staging, OCR, or PDF assembly.
#[derive(Debug, Clone, PartialEq)]
pub struct ScannedPage {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub dpi: f64,
    pub rotation_deg: u16,
}

/// Streaming progress and completion events emitted during a scan job.
#[derive(Debug, Clone, PartialEq)]
pub enum ScanEvent {
    Progress { message: String, fraction: Option<f32> },
    Page(ScannedPage),
    Done { pages: usize },
    Cancelled,
    Error(String),
}

/// Errors produced by scanner discovery, acquisition, or PDF assembly.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum ScanError {
    #[error("no scanned pages provided")]
    EmptyPages,
    #[error("no scanner backend registered for {0}")]
    UnsupportedBackend(ScanBackendKind),
    #[error("scanner device not found: {0}")]
    DeviceNotFound(String),
    #[error("scan cancelled")]
    Cancelled,
    #[error("invalid scan input: {0}")]
    InvalidInput(String),
    #[error("image decoding or encoding failed: {0}")]
    Image(String),
    #[error("PDF assembly failed: {0}")]
    Pdf(String),
    #[error("scanner backend failed: {0}")]
    Backend(String),
    #[error("scanner protocol error: {0}")]
    Protocol(String),
    #[error("32-bit TWAIN helper crashed: {0}")]
    HelperCrashed(String),
    #[error("scanner I/O error: {0}")]
    Io(String),
}

/// GUI-agnostic abstraction over a scanner driver or network transport.
pub trait ScanBackend: Send + Sync {
    fn kind(&self) -> ScanBackendKind;
    fn discover(&self) -> Result<Vec<ScanDevice>, ScanError>;
    fn scan(&self, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError>;
}
