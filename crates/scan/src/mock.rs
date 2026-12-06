use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::pdf::clamp_dpi;
use crate::types::{ScanBackend, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest, ScannedPage};

/// Deterministic in-memory scanner backend for tests and offline verification.
#[derive(Debug, Clone)]
pub struct MockBackend {
    devices: Vec<ScanDevice>,
    pages_by_device: BTreeMap<String, Vec<ScannedPage>>,
    default_pages: Vec<ScannedPage>,
    page_delay: Duration,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockBackend {
    /// Creates a mock backend with one default flatbed/ADF scanner device.
    pub fn new() -> Self {
        Self::with_devices(vec![ScanDevice {
            id: "mock-scanner-1".into(),
            name: "Mock Flatbed/ADF Scanner".into(),
            backend: ScanBackendKind::Mock,
            supports_adf: true,
            supports_vendor_ui: false,
        }])
    }

    /// Creates a mock backend exposing the given devices.
    pub fn with_devices(devices: Vec<ScanDevice>) -> Self {
        Self { devices, pages_by_device: BTreeMap::new(), default_pages: Vec::new(), page_delay: Duration::ZERO }
    }

    /// Appends a device to this mock backend.
    pub fn add_device(&mut self, device: ScanDevice) {
        self.devices.push(device);
    }

    /// Configures scripted pages to emit when scanning `device_id`.
    pub fn with_pages(mut self, device_id: impl Into<String>, pages: Vec<ScannedPage>) -> Self {
        self.pages_by_device.insert(device_id.into(), pages);
        self
    }

    /// Configures fallback pages for any device without an explicit per-device script.
    pub fn with_default_pages(mut self, pages: Vec<ScannedPage>) -> Self {
        self.default_pages = pages;
        self
    }

    /// Configures an artificial per-page acquisition delay (for responsive cancel tests).
    pub fn with_page_delay(mut self, delay: Duration) -> Self {
        self.page_delay = delay;
        self
    }

    fn resolve_pages(&self, req: &ScanRequest) -> Result<Vec<ScannedPage>, ScanError> {
        if let Some(pages) = self.pages_by_device.get(&req.device_id) {
            return Ok(pages.clone());
        }
        if !self.default_pages.is_empty() {
            return Ok(self.default_pages.clone());
        }
        Ok(vec![synthetic_page(req.dpi)?])
    }
}

impl ScanBackend for MockBackend {
    fn kind(&self) -> ScanBackendKind {
        ScanBackendKind::Mock
    }

    fn discover(&self) -> Result<Vec<ScanDevice>, ScanError> {
        Ok(self.devices.clone())
    }

    fn scan(&self, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
        if !self.devices.iter().any(|d| d.id == req.device_id) {
            let err = ScanError::DeviceNotFound(req.device_id.clone());
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }
        if cancel.load(Ordering::Acquire) {
            sink(ScanEvent::Cancelled);
            return Err(ScanError::Cancelled);
        }

        let pages = self.resolve_pages(req)?;
        let total = pages.len();
        sink(ScanEvent::Progress { message: format!("Scanning with {}...", req.device_id), fraction: Some(0.0) });

        for (idx, page) in pages.into_iter().enumerate() {
            if !sleep_unless_cancelled(self.page_delay, &cancel) || cancel.load(Ordering::Acquire) {
                sink(ScanEvent::Cancelled);
                return Err(ScanError::Cancelled);
            }
            let frac = if total == 0 { 1.0 } else { (idx + 1) as f32 / total as f32 };
            sink(ScanEvent::Progress { message: format!("Acquired page {} of {total}", idx + 1), fraction: Some(frac) });
            sink(ScanEvent::Page(page));
        }

        if cancel.load(Ordering::Acquire) {
            sink(ScanEvent::Cancelled);
            return Err(ScanError::Cancelled);
        }
        sink(ScanEvent::Done { pages: total });
        Ok(())
    }
}

fn sleep_unless_cancelled(delay: Duration, cancel: &AtomicBool) -> bool {
    if delay.is_zero() {
        return !cancel.load(Ordering::Acquire);
    }
    let slice = Duration::from_millis(10);
    let mut remaining = delay;
    while !remaining.is_zero() {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let step = remaining.min(slice);
        std::thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
    !cancel.load(Ordering::Acquire)
}

fn synthetic_page(dpi: u32) -> Result<ScannedPage, ScanError> {
    let width = 100u32;
    let height = 141u32;
    let effective_dpi = clamp_dpi(f64::from(dpi), 300.0);
    let pixels = vec![248u8; (width as usize) * (height as usize)];
    let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, pixels)
        .map_err(|e| ScanError::Image(e.to_string()))?;
    img.meta.dpi = Some((effective_dpi as f32, effective_dpi as f32));
    let opts =
        craft_image_codecs::EncodeOptions { png_compression: craft_image_codecs::PngCompression::Fast, embed_metadata: true, ..Default::default() };
    let png_bytes = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).map_err(|e| ScanError::Image(e.to_string()))?;
    Ok(ScannedPage { png_bytes, width, height, dpi: effective_dpi, rotation_deg: 0 })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use super::MockBackend;
    use crate::pdf::pages_to_pdf_bytes;
    use crate::types::{ScanBackend, ScanBackendKind, ScanError, ScanEvent, ScanRequest};

    #[test]
    fn test_mock_backend_default_synthetic_scan_and_unknown_device() {
        let backend = MockBackend::new();
        let devices = backend.discover().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].backend, ScanBackendKind::Mock);

        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let req = ScanRequest { device_id: devices[0].id.clone(), dpi: 150, ..Default::default() };
        backend.scan(&req, Arc::new(AtomicBool::new(false)), &|ev| sink.lock().unwrap().push(ev)).unwrap();

        let collected = events.lock().unwrap();
        let pages: Vec<_> = collected
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Page(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].dpi, 150.0);
        let pdf = pages_to_pdf_bytes(&pages, 300.0).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));

        let missing = ScanRequest { device_id: "does-not-exist".into(), ..Default::default() };
        let err = backend.scan(&missing, Arc::new(AtomicBool::new(false)), &|_| {});
        assert_eq!(err, Err(ScanError::DeviceNotFound("does-not-exist".into())));
    }
}
