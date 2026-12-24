use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::types::{ScanBackend, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest};

/// Coordinates scanner discovery and scan jobs across registered backends.
#[derive(Default)]
pub struct ScanManager {
    backends: Vec<Arc<dyn ScanBackend>>,
}

impl ScanManager {
    /// Creates an empty manager with no registered backends.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a manager pre-populated with the platform's default scanner backends.
    pub fn with_default_backends() -> Self {
        let mut manager = Self::new();
        #[cfg(windows)]
        {
            manager.register(crate::wia::WiaBackend::new());
            manager.register(crate::twain32::Twain32Backend::default());
        }
        manager.register(crate::escl::EsclBackend::default());
        manager.register(crate::wsd::WsdBackend::default());
        manager
    }

    /// Creates a manager pre-populated with the given backends.
    pub fn with_backends(backends: Vec<Arc<dyn ScanBackend>>) -> Self {
        Self { backends }
    }

    /// Registers a backend implementation.
    pub fn register(&mut self, backend: impl ScanBackend + 'static) {
        self.backends.push(Arc::new(backend));
    }

    /// Registers a shared backend handle.
    pub fn register_arc(&mut self, backend: Arc<dyn ScanBackend>) {
        self.backends.push(backend);
    }

    /// Discovers devices from all registered backends, merging and labeling them by backend.
    pub fn discover_all(&self) -> Vec<ScanDevice> {
        self.discover_all_with_errors().0
    }

    /// Discovers devices from all registered backends and also collects per-backend failures.
    ///
    /// Backends run concurrently because each one waits on its own driver or network timeout;
    /// results are still merged in registration order.
    pub fn discover_all_with_errors(&self) -> (Vec<ScanDevice>, Vec<(ScanBackendKind, ScanError)>) {
        let mut devices = Vec::new();
        let mut errors = Vec::new();
        let mut seen: HashSet<(ScanBackendKind, String)> = HashSet::new();

        for (backend, result) in self.backends.iter().zip(self.run_discovery()) {
            match result {
                Ok(found) => {
                    for mut dev in found {
                        if !seen.insert((dev.backend, dev.id.clone())) {
                            continue;
                        }
                        dev.name = format_device_name(&dev.name, dev.backend);
                        devices.push(dev);
                    }
                }
                Err(err) => errors.push((backend.kind(), err)),
            }
        }
        (devices, errors)
    }

    /// Runs every backend's discovery and returns one result per backend, in registration order.
    #[cfg(not(target_arch = "wasm32"))]
    fn run_discovery(&self) -> Vec<Result<Vec<ScanDevice>, ScanError>> {
        std::thread::scope(|scope| {
            let handles: Vec<_> = self.backends.iter().map(|backend| scope.spawn(move || backend.discover())).collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap_or_else(|_| Err(ScanError::Backend("scanner discovery stopped unexpectedly".into()))))
                .collect()
        })
    }

    #[cfg(target_arch = "wasm32")]
    fn run_discovery(&self) -> Vec<Result<Vec<ScanDevice>, ScanError>> {
        self.backends.iter().map(|backend| backend.discover()).collect()
    }

    /// Runs a scan request against the matching registered backend.
    pub fn start_scan(&self, req: &ScanRequest, cancel: Arc<AtomicBool>, sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
        if cancel.load(Ordering::Acquire) {
            sink(ScanEvent::Cancelled);
            return Err(ScanError::Cancelled);
        }

        let matching: Vec<&Arc<dyn ScanBackend>> = self.backends.iter().filter(|b| b.kind() == req.backend).collect();
        if matching.is_empty() {
            let err = ScanError::UnsupportedBackend(req.backend);
            sink(ScanEvent::Error(err.to_string()));
            return Err(err);
        }

        if matching.len() == 1 {
            return matching[0].scan(req, cancel, sink);
        }

        if let Some(target) = find_backend_for_device(&matching, &req.device_id) {
            return target.scan(req, cancel, sink);
        }

        let err = ScanError::DeviceNotFound(req.device_id.clone());
        sink(ScanEvent::Error(err.to_string()));
        Err(err)
    }
}

fn find_backend_for_device<'a>(backends: &[&'a Arc<dyn ScanBackend>], device_id: &str) -> Option<&'a Arc<dyn ScanBackend>> {
    for backend in backends {
        if let Ok(devs) = backend.discover()
            && devs.iter().any(|d| d.id == device_id)
        {
            return Some(backend);
        }
    }
    None
}

fn format_device_name(name: &str, backend: ScanBackendKind) -> String {
    let trimmed = name.trim();
    let suffix = format!("({})", backend.label());
    if trimmed.is_empty() {
        return format!("Scanner {suffix}");
    }
    if trimmed.ends_with(&suffix) { trimmed.to_owned() } else { format!("{trimmed} {suffix}") }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use super::ScanManager;
    use crate::mock::MockBackend;
    use crate::types::{ColorMode, PaperSize, ScanBackend, ScanBackendKind, ScanDevice, ScanError, ScanEvent, ScanRequest, ScanSource, ScannedPage};

    fn sample_png(width: u32, height: u32, dpi: f32) -> Vec<u8> {
        let data = vec![240u8; (width as usize) * (height as usize)];
        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, data).unwrap();
        img.meta.dpi = Some((dpi, dpi));
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
    }

    struct FailingBackend;

    impl ScanBackend for FailingBackend {
        fn kind(&self) -> ScanBackendKind {
            ScanBackendKind::Wia
        }

        fn discover(&self) -> Result<Vec<ScanDevice>, ScanError> {
            Err(ScanError::Backend("simulated discovery failure".into()))
        }

        fn scan(&self, _req: &ScanRequest, _cancel: Arc<AtomicBool>, _sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
            Err(ScanError::Backend("simulated scan failure".into()))
        }
    }

    #[test]
    fn test_scan_manager_merges_and_labels_backends_and_mock_streams_pages() {
        let mock_a = MockBackend::with_devices(vec![
            ScanDevice {
                id: "mock-a".into(),
                name: "Canon G2010".into(),
                backend: ScanBackendKind::Mock,
                supports_adf: false,
                supports_vendor_ui: false,
            },
            ScanDevice {
                id: "mock-a".into(),
                name: "Duplicate Canon".into(),
                backend: ScanBackendKind::Mock,
                supports_adf: false,
                supports_vendor_ui: false,
            },
        ])
        .with_pages("mock-a", vec![ScannedPage { png_bytes: sample_png(20, 30, 300.0), width: 20, height: 30, dpi: 300.0, rotation_deg: 0 }]);

        let mock_b = MockBackend::with_devices(vec![ScanDevice {
            id: "mock-b".into(),
            name: "Canon G3010 (Mock)".into(),
            backend: ScanBackendKind::Mock,
            supports_adf: true,
            supports_vendor_ui: true,
        }])
        .with_pages(
            "mock-b",
            vec![
                ScannedPage { png_bytes: sample_png(16, 24, 300.0), width: 16, height: 24, dpi: 300.0, rotation_deg: 0 },
                ScannedPage { png_bytes: sample_png(16, 24, 300.0), width: 16, height: 24, dpi: 300.0, rotation_deg: 0 },
            ],
        );

        let mut manager = ScanManager::new();
        manager.register(FailingBackend);
        manager.register(mock_a);
        manager.register(mock_b);

        let (devices, errors) = manager.discover_all_with_errors();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, ScanBackendKind::Wia);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id, "mock-a");
        assert_eq!(devices[0].name, "Canon G2010 (Mock)");
        assert_eq!(devices[1].id, "mock-b");
        assert_eq!(devices[1].name, "Canon G3010 (Mock)");

        let events = Arc::new(Mutex::new(Vec::new()));
        let events_sink = Arc::clone(&events);
        let cancel = Arc::new(AtomicBool::new(false));
        let req = ScanRequest {
            device_id: "mock-b".into(),
            backend: ScanBackendKind::Mock,
            source: ScanSource::Adf,
            color: ColorMode::Color,
            dpi: 300,
            paper: PaperSize::A4,
            show_vendor_ui: false,
            fast: false,
        };
        manager.start_scan(&req, cancel, &|ev| events_sink.lock().unwrap().push(ev)).unwrap();

        let captured = events.lock().unwrap().clone();
        assert!(matches!(captured.first(), Some(ScanEvent::Progress { .. })), "expected initial Progress: {captured:?}");
        let page_count = captured.iter().filter(|e| matches!(e, ScanEvent::Page(_))).count();
        assert_eq!(page_count, 2);
        assert!(matches!(captured.last(), Some(ScanEvent::Done { pages: 2 })), "expected final Done: {captured:?}");

        // Mid-scan cancellation stops cleanly before all pages finish.
        let slow_mock = MockBackend::with_devices(vec![ScanDevice {
            id: "slow".into(),
            name: "Slow Mock".into(),
            backend: ScanBackendKind::Mock,
            supports_adf: true,
            supports_vendor_ui: false,
        }])
        .with_pages(
            "slow",
            vec![
                ScannedPage { png_bytes: sample_png(10, 10, 300.0), width: 10, height: 10, dpi: 300.0, rotation_deg: 0 },
                ScannedPage { png_bytes: sample_png(10, 10, 300.0), width: 10, height: 10, dpi: 300.0, rotation_deg: 0 },
            ],
        )
        .with_page_delay(Duration::from_millis(60));

        let mut cancel_mgr = ScanManager::new();
        cancel_mgr.register(slow_mock);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_events = Arc::new(Mutex::new(Vec::new()));
        let cancel_events_sink = Arc::clone(&cancel_events);
        let cancel_trigger = Arc::clone(&cancel_flag);
        let res = cancel_mgr.start_scan(&ScanRequest { device_id: "slow".into(), ..req }, cancel_flag, &move |ev| {
            if matches!(ev, ScanEvent::Page(_)) {
                cancel_trigger.store(true, Ordering::Release);
            }
            cancel_events_sink.lock().unwrap().push(ev);
        });
        assert_eq!(res, Err(ScanError::Cancelled));
        let cancelled = cancel_events.lock().unwrap();
        assert!(matches!(cancelled.last(), Some(ScanEvent::Cancelled)), "expected Cancelled event: {cancelled:?}");
        assert_eq!(cancelled.iter().filter(|e| matches!(e, ScanEvent::Page(_))).count(), 1);
    }

    /// Discovers successfully only while its peer backend is discovering at the same time.
    struct RendezvousBackend {
        id: &'static str,
        arrived: Arc<(Mutex<usize>, Condvar)>,
    }

    impl ScanBackend for RendezvousBackend {
        fn kind(&self) -> ScanBackendKind {
            ScanBackendKind::Mock
        }

        fn discover(&self) -> Result<Vec<ScanDevice>, ScanError> {
            let (count, ready) = &*self.arrived;
            let mut guard = count.lock().unwrap();
            *guard += 1;
            ready.notify_all();
            let (guard, _) = ready.wait_timeout_while(guard, Duration::from_secs(10), |n| *n < 2).unwrap();
            if *guard < 2 {
                return Err(ScanError::Backend("peer backend never started discovering".into()));
            }
            Ok(vec![ScanDevice {
                id: self.id.into(),
                name: self.id.into(),
                backend: ScanBackendKind::Mock,
                supports_adf: false,
                supports_vendor_ui: false,
            }])
        }

        fn scan(&self, _req: &ScanRequest, _cancel: Arc<AtomicBool>, _sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
            Err(ScanError::Backend("not used".into()))
        }
    }

    struct PanickingBackend;

    impl ScanBackend for PanickingBackend {
        fn kind(&self) -> ScanBackendKind {
            ScanBackendKind::Twain32
        }

        fn discover(&self) -> Result<Vec<ScanDevice>, ScanError> {
            panic!("simulated driver panic");
        }

        fn scan(&self, _req: &ScanRequest, _cancel: Arc<AtomicBool>, _sink: &dyn Fn(ScanEvent)) -> Result<(), ScanError> {
            Err(ScanError::Backend("not used".into()))
        }
    }

    #[test]
    fn test_scan_manager_discovers_backends_concurrently_in_registration_order() {
        let arrived = Arc::new((Mutex::new(0), Condvar::new()));
        let mut manager = ScanManager::new();
        manager.register(RendezvousBackend { id: "first", arrived: Arc::clone(&arrived) });
        manager.register(PanickingBackend);
        manager.register(RendezvousBackend { id: "second", arrived });

        let (devices, errors) = manager.discover_all_with_errors();
        assert_eq!(devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        assert_eq!(errors.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [ScanBackendKind::Twain32]);
    }

    #[test]
    fn test_scan_manager_pre_cancelled_and_missing_backend() {
        let mut manager = ScanManager::new();
        manager.register(MockBackend::new());

        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let res = manager.start_scan(
            &ScanRequest { device_id: "x".into(), backend: ScanBackendKind::Escl, ..Default::default() },
            Arc::new(AtomicBool::new(false)),
            &|ev| sink.lock().unwrap().push(ev),
        );
        assert_eq!(res, Err(ScanError::UnsupportedBackend(ScanBackendKind::Escl)));
        assert!(matches!(events.lock().unwrap().last(), Some(ScanEvent::Error(_))));

        let pre_cancel = manager.start_scan(
            &ScanRequest { device_id: "mock-scanner-1".into(), backend: ScanBackendKind::Mock, ..Default::default() },
            Arc::new(AtomicBool::new(true)),
            &|ev| sink.lock().unwrap().push(ev),
        );
        assert_eq!(pre_cancel, Err(ScanError::Cancelled));
        assert!(matches!(events.lock().unwrap().last(), Some(ScanEvent::Cancelled)));
    }

    #[test]
    fn test_scan_manager_with_default_backends_discovers_cleanly() {
        let manager = ScanManager::with_default_backends();
        let (_devices, errors) = manager.discover_all_with_errors();
        assert!(errors.is_empty(), "default backend discovery must not error: {errors:?}");
    }
}
