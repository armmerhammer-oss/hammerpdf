//! pdfcraft-scan — GUI-agnostic scanner discovery, acquisition, and DPI-accurate PDF builder (L4).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(not(target_arch = "wasm32"))]
mod epson;
pub mod escl;
pub mod manager;
pub mod mock;
pub mod pdf;
pub mod twain32;
pub mod types;
pub mod wia;
pub mod wsd;

pub use escl::{EsclBackend, EsclCapabilities, EsclSourceCaps};
pub use manager::ScanManager;
pub use mock::MockBackend;
pub use pdf::{DEFAULT_FALLBACK_DPI, MAX_DPI, MAX_PAGE_SIDE_PX, MAX_TOTAL_PIXELS, MIN_DPI, clamp_dpi, pages_to_pdf_bytes};
pub use twain32::Twain32Backend;
pub use types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest, ScanSource, ScannedPage};
pub use wia::WiaBackend;
pub use wsd::{WsdBackend, WsdCapabilities};
