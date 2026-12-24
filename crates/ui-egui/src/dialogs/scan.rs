//! File ▸ Create ▸ Create PDF from Scanner…: Acrobat-style scan acquisition dialog with live
//! staging tray, Flatbed multi-page / ADF / Duplex controls, manual eSCL IP probe, Auto Deskew,
//! and optional offline Thai/English OCR.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use craft::behavior::IconId;
use craft::theme::{
    Variant,
    variant::{Emphasis, Tone},
};
use craft::ui::buttons::{Button, IconButton};
use craft::ui::choice::{Checkbox, Radio, RadioGroup};
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Badge, Progress, Shade, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::pickers::Select;
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::style::TypeRole;
use craft::ui::text::TextField;
use craft_image_codecs::{ChannelLayout, DecodeOptions, Format, Limits, decode_as_with};
use egui::{ColorImage, ScrollArea, TextureHandle, TextureOptions, Ui, vec2};
use pdfcraft_engine::{Edit, FieldConflicts, ScanPostProcess, Session};
use pdfcraft_scan::{
    ColorMode, EsclBackend, PaperSize, ScanBackendKind, ScanDevice, ScanEvent, ScanManager, ScanRequest, ScanSource, ScannedPage, WsdBackend,
};

use crate::PdfCraftApp;

/// Unique dialog key used by [`DialogHost`](craft::ui::dialog::DialogHost) and control automation.
pub(crate) const DIALOG_KEY: &str = "scan";

/// Maximum longest-edge dimension for preview thumbnails cached in GPU textures.
const MAX_THUMB_EDGE: usize = 160;
/// Maximum PNG decode allocation allowed for a single scan preview thumbnail (128 MiB).
const MAX_PREVIEW_BYTES: u64 = 128 * 1024 * 1024;
/// Standard resolution choices exposed in the scan settings selector.
const DPI_OPTIONS: [u32; 6] = [75, 100, 150, 200, 300, 600];

/// Where scanned pages go once acquisition finishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScanDestination {
    #[default]
    NewPdf,
    AppendActive,
}

/// Optional OCR pass applied after page acquisition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScanOcrChoice {
    None,
    #[default]
    Thai,
    ThaiAndEnglish,
}

/// One scanned page staged in the tray before PDF assembly.
#[derive(Clone)]
pub struct StagedScanPage {
    pub id: u64,
    pub page: ScannedPage,
    pub preview: Option<TextureHandle>,
}

impl std::fmt::Debug for StagedScanPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedScanPage")
            .field("id", &self.id)
            .field("width", &self.page.width)
            .field("height", &self.page.height)
            .field("rotation_deg", &self.page.rotation_deg)
            .field("has_preview", &self.preview.is_some())
            .finish()
    }
}

/// High-level phase shown in the dialog progress strip.
#[derive(Clone, Debug, PartialEq)]
pub enum ScanJobPhase {
    Idle,
    Discovering,
    Scanning { message: String, fraction: Option<f32> },
    Finishing { message: String, fraction: Option<f32> },
}

/// Output produced when the user finishes and background assembly succeeds.
#[derive(Clone, Debug)]
pub struct ScanDialogOutcome {
    pub destination: ScanDestination,
    pub suggested_name: String,
    pub pdf_bytes: Arc<Vec<u8>>,
    pub page_count: usize,
    pub ocr_applied: bool,
}

enum DiscoveryMsg {
    All { devices: Vec<ScanDevice>, errors: Vec<(ScanBackendKind, String)> },
    ProbedEscl(Result<ScanDevice, String>),
}

enum FinishMsg {
    Progress { message: String, fraction: f32 },
    Done(Result<ScanDialogOutcome, String>),
}

#[derive(Clone, Copy)]
enum TrayActionKind {
    RotateCcw,
    RotateCw,
    MoveLeft,
    MoveRight,
    Delete,
}

struct TrayAction {
    index: usize,
    kind: TrayActionKind,
}

/// Full interactive state for the Acrobat-style Scan dialog.
pub struct ScanDialogState {
    id: DialogId,
    manager: Arc<ScanManager>,
    can_append: bool,
    destination: ScanDestination,
    devices: Vec<ScanDevice>,
    manual_escl_devices: Vec<ScanDevice>,
    selected_device: Option<usize>,
    manual_escl_input: String,
    source: ScanSource,
    color: ColorMode,
    dpi: u32,
    paper: PaperSize,
    show_vendor_ui: bool,
    fast: bool,
    auto_deskew: bool,
    ocr_enabled: bool,
    ocr_include_english: bool,
    staged: Vec<StagedScanPage>,
    next_page_id: u64,
    phase: ScanJobPhase,
    status_error: Option<String>,
    status_info: Option<String>,
    cancel_flag: Option<Arc<AtomicBool>>,
    discovery_rx: Option<Receiver<DiscoveryMsg>>,
    scan_rx: Option<Receiver<ScanEvent>>,
    finish_rx: Option<Receiver<FinishMsg>>,
    textures: HashMap<(u64, u16), TextureHandle>,
    pending_outcome: Option<ScanDialogOutcome>,
}

impl Drop for ScanDialogState {
    fn drop(&mut self) {
        if let Some(flag) = self.cancel_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl ScanDialogState {
    /// Creates dialog state backed by platform default scan backends (`WIA`, `TWAIN-32`, `eSCL`).
    pub fn new(can_append: bool) -> Self {
        Self::with_manager(Arc::new(ScanManager::with_default_backends()), can_append)
    }

    /// Creates dialog state using a custom [`ScanManager`] (for example `MockBackend` in tests).
    pub fn with_manager(manager: Arc<ScanManager>, can_append: bool) -> Self {
        Self {
            id: dialog_id(DIALOG_KEY),
            manager,
            can_append,
            destination: ScanDestination::NewPdf,
            devices: Vec::new(),
            manual_escl_devices: Vec::new(),
            selected_device: None,
            manual_escl_input: String::new(),
            source: ScanSource::Flatbed,
            color: ColorMode::Color,
            dpi: 300,
            paper: PaperSize::A4,
            show_vendor_ui: false,
            fast: true,
            auto_deskew: false,
            ocr_enabled: false,
            ocr_include_english: true,
            staged: Vec::new(),
            next_page_id: 1,
            phase: ScanJobPhase::Idle,
            status_error: None,
            status_info: None,
            cancel_flag: None,
            discovery_rx: None,
            scan_rx: None,
            finish_rx: None,
            textures: HashMap::new(),
            pending_outcome: None,
        }
    }

    /// Updates whether the active document accepts appended pages.
    pub fn set_can_append(&mut self, can_append: bool) {
        self.can_append = can_append;
        if !can_append && self.destination == ScanDestination::AppendActive {
            self.destination = ScanDestination::NewPdf;
        }
    }

    pub fn destination(&self) -> ScanDestination {
        if self.can_append { self.destination } else { ScanDestination::NewPdf }
    }

    pub fn can_append(&self) -> bool {
        self.can_append
    }

    pub fn set_destination(&mut self, dest: ScanDestination) {
        if dest == ScanDestination::AppendActive && !self.can_append {
            self.destination = ScanDestination::NewPdf;
            return;
        }
        self.destination = dest;
    }

    pub fn devices(&self) -> &[ScanDevice] {
        &self.devices
    }

    pub fn staged_pages(&self) -> &[StagedScanPage] {
        &self.staged
    }

    pub fn phase(&self) -> &ScanJobPhase {
        &self.phase
    }

    pub fn is_busy(&self) -> bool {
        !matches!(self.phase, ScanJobPhase::Idle)
    }

    pub fn set_source(&mut self, source: ScanSource) {
        self.source = source;
    }

    pub fn set_ocr_choice(&mut self, choice: ScanOcrChoice) {
        match choice {
            ScanOcrChoice::None => {
                self.ocr_enabled = false;
            }
            ScanOcrChoice::Thai => {
                self.ocr_enabled = true;
                self.ocr_include_english = false;
            }
            ScanOcrChoice::ThaiAndEnglish => {
                self.ocr_enabled = true;
                self.ocr_include_english = true;
            }
        }
    }

    pub fn ocr_choice(&self) -> ScanOcrChoice {
        match (self.ocr_enabled, self.ocr_include_english) {
            (false, _) => ScanOcrChoice::None,
            (true, false) => ScanOcrChoice::Thai,
            (true, true) => ScanOcrChoice::ThaiAndEnglish,
        }
    }

    pub fn take_outcome(&mut self) -> Option<ScanDialogOutcome> {
        self.pending_outcome.take()
    }

    /// Discovers connected WIA, TWAIN-32, and eSCL scanners on a background worker thread.
    pub fn start_discovery(&mut self, ctx: Option<&egui::Context>) {
        if self.is_busy() {
            return;
        }
        self.status_error = None;
        self.status_info = None;
        self.phase = ScanJobPhase::Discovering;
        let (tx, rx) = mpsc::channel();
        self.discovery_rx = Some(rx);
        let manager = Arc::clone(&self.manager);
        let repaint_ctx = ctx.cloned();
        spawn_worker(move || {
            let (devices, errs) = manager.discover_all_with_errors();
            let errors = errs.into_iter().map(|(kind, err)| (kind, err.to_string())).collect();
            let _ = tx.send(DiscoveryMsg::All { devices, errors });
            if let Some(c) = repaint_ctx {
                c.request_repaint();
            }
        });
    }

    /// Probes a manual eSCL IP address or URL on a background worker thread.
    pub fn start_escl_probe(&mut self, ctx: Option<&egui::Context>) {
        let raw = self.manual_escl_input.trim().to_owned();
        if raw.is_empty() || self.is_busy() {
            return;
        }
        self.status_error = None;
        self.status_info = Some(tl!("Probing eSCL scanner…").to_owned());
        self.phase = ScanJobPhase::Discovering;
        let (tx, rx) = mpsc::channel();
        self.discovery_rx = Some(rx);
        let repaint_ctx = ctx.cloned();
        spawn_worker(move || {
            let res = EsclBackend::probe_endpoint(&raw).or_else(|_| WsdBackend::probe_endpoint(&raw)).map_err(|e| e.to_string());
            let _ = tx.send(DiscoveryMsg::ProbedEscl(res));
            if let Some(c) = repaint_ctx {
                c.request_repaint();
            }
        });
    }

    /// Starts scanning pages from the currently selected scanner without blocking the UI thread.
    pub fn start_scan(&mut self, ctx: Option<&egui::Context>) {
        if self.is_busy() {
            return;
        }
        let Some(dev) = self.current_device().cloned() else {
            self.status_error = Some(tl!("No scanners found").to_owned());
            return;
        };
        let req = ScanRequest {
            device_id: dev.id.clone(),
            backend: dev.backend,
            source: self.source,
            color: self.color,
            dpi: self.dpi,
            paper: self.paper,
            show_vendor_ui: self.show_vendor_ui,
            fast: self.fast,
        };
        self.status_error = None;
        self.status_info = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&cancel));
        self.phase = ScanJobPhase::Scanning { message: tl!("Scanning…").to_owned(), fraction: None };

        let (tx, rx) = mpsc::channel();
        self.scan_rx = Some(rx);
        let manager = Arc::clone(&self.manager);
        let is_manual = self.manual_escl_devices.iter().any(|d| d.id == dev.id);
        let is_manual_escl = dev.backend == ScanBackendKind::Escl && is_manual;
        let is_manual_wsd = dev.backend == ScanBackendKind::Wsd && is_manual;
        let repaint_ctx = ctx.cloned();
        spawn_worker(move || {
            let sink_ctx = repaint_ctx.clone();
            let sink = |ev: ScanEvent| {
                let _ = tx.send(ev);
                if let Some(c) = &sink_ctx {
                    c.request_repaint();
                }
            };
            let result = if is_manual_escl {
                let manual = EsclBackend::with_endpoints(vec![req.device_id.clone()]);
                pdfcraft_scan::ScanBackend::scan(&manual, &req, Arc::clone(&cancel), &sink)
            } else if is_manual_wsd {
                let manual = WsdBackend::with_endpoints(vec![req.device_id.clone()]);
                pdfcraft_scan::ScanBackend::scan(&manual, &req, Arc::clone(&cancel), &sink)
            } else {
                manager.start_scan(&req, Arc::clone(&cancel), &sink)
            };
            if let Err(err) = result {
                let ev = if cancel.load(Ordering::Relaxed) { ScanEvent::Cancelled } else { ScanEvent::Error(err.to_string()) };
                let _ = tx.send(ev);
            }
            if let Some(c) = repaint_ctx {
                c.request_repaint();
            }
        });
    }

    /// Cancels any active background discovery, scan, or PDF finishing task cleanly.
    /// Previously staged pages remain untouched and the dialog returns immediately to `Idle`.
    pub fn cancel_active(&mut self) {
        if let Some(flag) = self.cancel_flag.take() {
            flag.store(true, Ordering::Release);
        }
        self.discovery_rx = None;
        self.scan_rx = None;
        self.finish_rx = None;
        if !matches!(self.phase, ScanJobPhase::Idle) {
            self.phase = ScanJobPhase::Idle;
            self.status_info = Some(tl!("Scan cancelled; staged pages kept.").to_owned());
        }
    }

    /// Starts background deskew, optional Thai/English OCR, and PDF generation for staged pages.
    pub fn start_finish(&mut self, ctx: Option<&egui::Context>) {
        if self.is_busy() || self.staged.is_empty() {
            return;
        }
        let pages: Vec<ScannedPage> = self.staged.iter().map(|p| p.page.clone()).collect();
        let ocr_lang = match self.ocr_choice() {
            ScanOcrChoice::None => None,
            ScanOcrChoice::Thai => Some("th".to_owned()),
            ScanOcrChoice::ThaiAndEnglish => Some("th+en".to_owned()),
        };
        let ocr_applied = ocr_lang.is_some();
        let post = ScanPostProcess { auto_deskew: self.auto_deskew, auto_ocr_language: ocr_lang };
        let req =
            FinishRequest { pages, post, destination: self.destination(), suggested_name: format!("{}.pdf", tl!("Scanned document")), ocr_applied };

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&cancel));
        self.status_error = None;
        self.status_info = None;
        let initial_msg = if ocr_applied { tl!("Recognizing Thai text…") } else { tl!("Building PDF…") };
        self.phase = ScanJobPhase::Finishing { message: initial_msg.to_owned(), fraction: Some(0.2) };

        let (tx, rx) = mpsc::channel();
        self.finish_rx = Some(rx);
        let repaint_ctx = ctx.cloned();
        spawn_worker(move || {
            let result = build_outcome_worker(&req, &cancel, &tx, repaint_ctx.as_ref());
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(FinishMsg::Done(result));
                if let Some(c) = repaint_ctx {
                    c.request_repaint();
                }
            }
        });
    }

    pub fn rotate_page_cw(&mut self, index: usize) {
        if let Some(item) = self.staged.get_mut(index) {
            item.page.rotation_deg = (item.page.rotation_deg + 90) % 360;
            item.preview = None;
        }
    }

    pub fn rotate_page_ccw(&mut self, index: usize) {
        if let Some(item) = self.staged.get_mut(index) {
            item.page.rotation_deg = (item.page.rotation_deg + 270) % 360;
            item.preview = None;
        }
    }

    pub fn move_page_left(&mut self, index: usize) {
        if index > 0 && index < self.staged.len() {
            self.staged.swap(index - 1, index);
        }
    }

    pub fn move_page_right(&mut self, index: usize) {
        if index + 1 < self.staged.len() {
            self.staged.swap(index, index + 1);
        }
    }

    pub fn delete_page(&mut self, index: usize) {
        if index < self.staged.len() {
            let removed = self.staged.remove(index);
            self.textures.retain(|&(id, _), _| id != removed.id);
        }
    }

    /// Drains non-blocking worker channels and updates dialog state.
    pub fn poll(&mut self, ctx: Option<&egui::Context>) {
        self.poll_discovery();
        self.poll_scan(ctx);
        self.poll_finish();
    }

    fn current_device(&self) -> Option<&ScanDevice> {
        self.selected_device.and_then(|idx| self.devices.get(idx))
    }

    fn poll_discovery(&mut self) {
        let Some(rx) = self.discovery_rx.take() else { return };
        match rx.try_recv() {
            Ok(DiscoveryMsg::All { devices, errors }) => {
                self.merge_discovered_devices(devices, &errors);
                self.phase = ScanJobPhase::Idle;
            }
            Ok(DiscoveryMsg::ProbedEscl(Ok(dev))) => {
                self.upsert_manual_escl(dev);
                self.manual_escl_input.clear();
                self.phase = ScanJobPhase::Idle;
            }
            Ok(DiscoveryMsg::ProbedEscl(Err(err))) => {
                self.status_error = Some(err);
                self.status_info = None;
                self.phase = ScanJobPhase::Idle;
            }
            Err(TryRecvError::Empty) => {
                self.discovery_rx = Some(rx);
            }
            Err(TryRecvError::Disconnected) => {
                self.phase = ScanJobPhase::Idle;
            }
        }
    }

    fn merge_discovered_devices(&mut self, mut devices: Vec<ScanDevice>, errors: &[(ScanBackendKind, String)]) {
        let prev_id = self.current_device().map(|d| d.id.clone());
        for manual in &self.manual_escl_devices {
            if !devices.iter().any(|d| d.id == manual.id) {
                devices.push(manual.clone());
            }
        }
        self.devices = devices;
        self.selected_device =
            prev_id.and_then(|id| self.devices.iter().position(|d| d.id == id)).or_else(|| (!self.devices.is_empty()).then_some(0));
        if self.devices.is_empty() && !errors.is_empty() {
            let summary = errors.iter().map(|(k, e)| format!("{}: {e}", k.label())).collect::<Vec<_>>().join("; ");
            self.status_info = Some(summary);
        }
    }

    fn upsert_manual_escl(&mut self, dev: ScanDevice) {
        if let Some(slot) = self.manual_escl_devices.iter_mut().find(|d| d.id == dev.id) {
            *slot = dev.clone();
        } else {
            self.manual_escl_devices.push(dev.clone());
        }
        if let Some(pos) = self.devices.iter().position(|d| d.id == dev.id) {
            self.devices[pos] = dev;
            self.selected_device = Some(pos);
        } else {
            self.devices.push(dev);
            self.selected_device = Some(self.devices.len() - 1);
        }
        self.status_info = None;
    }

    fn poll_scan(&mut self, ctx: Option<&egui::Context>) {
        let Some(rx) = self.scan_rx.take() else { return };
        let mut keep = true;
        loop {
            match rx.try_recv() {
                Ok(ScanEvent::Progress { message, fraction }) => {
                    self.phase = ScanJobPhase::Scanning { message: tl!(&message).to_owned(), fraction };
                }
                Ok(ScanEvent::Page(page)) => {
                    let id = self.next_page_id;
                    self.next_page_id = self.next_page_id.saturating_add(1);
                    let mut staged = StagedScanPage { id, page, preview: None };
                    if let Some(c) = ctx {
                        ensure_preview(c, &mut staged, &mut self.textures);
                    }
                    self.staged.push(staged);
                }
                Ok(ScanEvent::Done { .. }) => {
                    self.phase = ScanJobPhase::Idle;
                    self.cancel_flag = None;
                    keep = false;
                    break;
                }
                Ok(ScanEvent::Cancelled) => {
                    self.phase = ScanJobPhase::Idle;
                    self.cancel_flag = None;
                    self.status_info = Some(tl!("Scan cancelled; staged pages kept.").to_owned());
                    keep = false;
                    break;
                }
                Ok(ScanEvent::Error(err)) => {
                    self.phase = ScanJobPhase::Idle;
                    self.cancel_flag = None;
                    self.status_error = Some(err);
                    keep = false;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.phase = ScanJobPhase::Idle;
                    self.cancel_flag = None;
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.scan_rx = Some(rx);
        }
    }

    fn poll_finish(&mut self) {
        let Some(rx) = self.finish_rx.take() else { return };
        let mut keep = true;
        loop {
            match rx.try_recv() {
                Ok(FinishMsg::Progress { message, fraction }) => {
                    self.phase = ScanJobPhase::Finishing { message, fraction: Some(fraction) };
                }
                Ok(FinishMsg::Done(Ok(outcome))) => {
                    self.phase = ScanJobPhase::Idle;
                    self.cancel_flag = None;
                    self.pending_outcome = Some(outcome);
                    keep = false;
                    break;
                }
                Ok(FinishMsg::Done(Err(err))) => {
                    self.phase = ScanJobPhase::Idle;
                    self.cancel_flag = None;
                    self.status_error = Some(err);
                    keep = false;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.phase = ScanJobPhase::Idle;
                    self.cancel_flag = None;
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.finish_rx = Some(rx);
        }
    }

    fn render_body(&mut self, ui: &mut Ui) {
        let busy = self.is_busy();
        Stack::new().show(ui, |ui, _| {
            self.render_scanner_section(ui, busy);
            self.render_escl_probe_row(ui, busy);
            self.render_settings_section(ui, busy);
            self.render_acquire_and_status(ui, busy);
            self.render_staging_tray(ui, busy);
            self.render_output_options(ui, busy);
        });
    }

    fn render_scanner_section(&mut self, ui: &mut Ui, busy: bool) {
        let label = tl!("Scanner").to_owned();
        Field::new(label.clone()).show(ui, |ui, _| {
            Row::new().show(ui, |ui, _| {
                if self.devices.is_empty() {
                    let empty = [Entry::new(usize::MAX, tl!("No scanners found").to_owned())];
                    Select::new(label.clone(), Bind::given(usize::MAX), &empty).enabled(false).show(ui);
                } else {
                    let cur = self.selected_device.unwrap_or(0).min(self.devices.len() - 1);
                    let entries: Vec<Entry<usize>> =
                        self.devices.iter().enumerate().map(|(i, dev)| Entry::new(i, format!("{} [{}]", dev.name, dev.backend.label()))).collect();
                    if let Some(picked) = Select::new(label.clone(), Bind::given(cur), &entries).enabled(!busy).show(ui).value().copied() {
                        self.selected_device = Some(picked);
                    }
                    if let Some(dev) = self.devices.get(cur) {
                        Badge::new(dev.backend.label()).variant(Variant::look(Emphasis::Soft, Tone::Info)).show(ui);
                    }
                }
                if Button::new(tl!("Refresh")).variant(Variant::SECONDARY).icon(IconId::new("refresh")).enabled(!busy).show(ui).clicked() {
                    let ctx = ui.ctx().clone();
                    self.start_discovery(Some(&ctx));
                }
            });
        });
    }

    fn render_escl_probe_row(&mut self, ui: &mut Ui, busy: bool) {
        let label = tl!("eSCL IP or URL").to_owned();
        Field::new(label.clone()).show(ui, |ui, _| {
            Row::new().show(ui, |ui, _| {
                TextField::new(label.clone(), Bind::bound(&mut self.manual_escl_input)).enabled(!busy).show(ui);
                let can_probe = !busy && !self.manual_escl_input.trim().is_empty();
                if Button::new(tl!("Add eSCL Scanner")).variant(Variant::SECONDARY).icon(IconId::new("plus")).enabled(can_probe).show(ui).clicked() {
                    let ctx = ui.ctx().clone();
                    self.start_escl_probe(Some(&ctx));
                }
            });
        });
    }

    fn render_settings_section(&mut self, ui: &mut Ui, busy: bool) {
        Field::new(tl!("Source")).show(ui, |ui, _| {
            RadioGroup::new(tl!("Source"), Bind::bound(&mut self.source)).enabled(!busy).show(ui, |ui, _| {
                Radio::new(ScanSource::Flatbed).label(tl!("Flatbed")).enabled(!busy).show(ui);
                Radio::new(ScanSource::Adf).label(tl!("ADF (Feeder)")).enabled(!busy).show(ui);
                Radio::new(ScanSource::Duplex).label(tl!("Duplex")).enabled(!busy).show(ui);
            });
        });

        let color_entries = [
            Entry::new(ColorMode::Color, tl!("Color (RGB)").to_owned()),
            Entry::new(ColorMode::Grayscale, tl!("Grayscale").to_owned()),
            Entry::new(ColorMode::BlackWhite, tl!("Black & White").to_owned()),
        ];
        Field::new(tl!("Color mode")).show(ui, |ui, _| {
            if let Some(c) = Select::new(tl!("Color mode"), Bind::given(self.color), &color_entries).enabled(!busy).show(ui).value().copied() {
                self.color = c;
            }
        });

        let dpi_entries: Vec<Entry<u32>> = DPI_OPTIONS.iter().map(|&d| Entry::new(d, format!("{d} DPI"))).collect();
        Field::new(tl!("Resolution")).show(ui, |ui, _| {
            if let Some(d) = Select::new(tl!("Resolution"), Bind::given(self.dpi), &dpi_entries).enabled(!busy).show(ui).value().copied() {
                self.dpi = d;
            }
        });

        if self.current_device().is_some_and(|dev| dev.offers_fast_scan(self.source)) {
            Checkbox::new(Bind::bound(&mut self.fast)).label(tl!("Fast scan (slightly less sharp)")).enabled(!busy).show(ui);
        }

        let paper_entries = [
            Entry::new(PaperSize::A4, "A4".to_owned()),
            Entry::new(PaperSize::Letter, "Letter".to_owned()),
            Entry::new(PaperSize::Legal, "Legal".to_owned()),
            Entry::new(PaperSize::Auto, tl!("Auto").to_owned()),
        ];
        Field::new(tl!("Paper size")).show(ui, |ui, _| {
            if let Some(p) = Select::new(tl!("Paper size"), Bind::given(self.paper), &paper_entries).enabled(!busy).show(ui).value().copied() {
                self.paper = p;
            }
        });

        Checkbox::new(Bind::bound(&mut self.show_vendor_ui)).label(tl!("Use scanner's own dialog")).enabled(!busy).show(ui);
    }

    fn render_acquire_and_status(&mut self, ui: &mut Ui, busy: bool) {
        let can_scan = !busy && self.current_device().is_some();
        let scan_label = if !self.staged.is_empty() && self.source == ScanSource::Flatbed { tl!("+ Scan Next Page") } else { tl!("Scan") };
        Row::new().show(ui, |ui, _| {
            if Button::new(scan_label).variant(Variant::PRIMARY).icon(IconId::new("scan")).enabled(can_scan).show(ui).clicked() {
                let ctx = ui.ctx().clone();
                self.start_scan(Some(&ctx));
            }
            if busy && Button::new(tl!("Stop")).variant(Variant::SECONDARY).icon(IconId::new("close")).show(ui).clicked() {
                self.cancel_active();
            }
        });

        match &self.phase {
            ScanJobPhase::Idle => {}
            ScanJobPhase::Discovering => {
                Text::new(tl!("Discovering scanners…")).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
                Progress::indeterminate().show(ui);
            }
            ScanJobPhase::Scanning { message, fraction } | ScanJobPhase::Finishing { message, fraction } => {
                Text::new(message.clone()).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
                match fraction {
                    Some(f) => Progress::new(*f).show(ui),
                    None => Progress::indeterminate().show(ui),
                };
            }
        }
        if let Some(err) = &self.status_error {
            Text::new(err.clone()).role(TypeRole::Caption).show(ui);
        } else if let Some(info) = &self.status_info {
            Text::new(info.clone()).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
        }
    }

    fn render_staging_tray(&mut self, ui: &mut Ui, busy: bool) {
        Text::new(format!("{} ({})", tl!("Staged pages"), self.staged.len())).show(ui);
        if self.staged.is_empty() {
            Text::new(tl!("No pages scanned yet.")).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
            return;
        }
        let ctx = ui.ctx().clone();
        for item in &mut self.staged {
            ensure_preview(&ctx, item, &mut self.textures);
        }
        let total = self.staged.len();
        let mut action: Option<TrayAction> = None;
        ScrollArea::horizontal().id_salt("scan_staging_tray").show(ui, |ui| {
            ui.horizontal(|ui| {
                for (idx, item) in self.staged.iter().enumerate() {
                    if let Some(act) = render_page_card(ui, idx, total, item, busy) {
                        action = Some(act);
                    }
                }
            });
        });
        if let Some(act) = action {
            self.apply_tray_action(act);
        }
    }

    fn apply_tray_action(&mut self, act: TrayAction) {
        match act.kind {
            TrayActionKind::RotateCcw => self.rotate_page_ccw(act.index),
            TrayActionKind::RotateCw => self.rotate_page_cw(act.index),
            TrayActionKind::MoveLeft => self.move_page_left(act.index),
            TrayActionKind::MoveRight => self.move_page_right(act.index),
            TrayActionKind::Delete => self.delete_page(act.index),
        }
    }

    fn render_output_options(&mut self, ui: &mut Ui, busy: bool) {
        if !self.can_append && self.destination == ScanDestination::AppendActive {
            self.destination = ScanDestination::NewPdf;
        }
        Field::new(tl!("Destination")).show(ui, |ui, _| {
            RadioGroup::new(tl!("Destination"), Bind::bound(&mut self.destination)).enabled(!busy).show(ui, |ui, _| {
                Radio::new(ScanDestination::NewPdf).label(tl!("Create new PDF")).enabled(!busy).show(ui);
                Radio::new(ScanDestination::AppendActive).label(tl!("Append to active document")).enabled(!busy && self.can_append).show(ui);
            });
        });
        Checkbox::new(Bind::bound(&mut self.auto_deskew)).label(tl!("Auto Deskew")).enabled(!busy).show(ui);
        Row::new().show(ui, |ui, _| {
            Checkbox::new(Bind::bound(&mut self.ocr_enabled)).label(tl!("Auto Thai OCR")).enabled(!busy).show(ui);
            Checkbox::new(Bind::bound(&mut self.ocr_include_english))
                .label(tl!("Include English (th+en)"))
                .enabled(!busy && self.ocr_enabled)
                .show(ui);
        });
    }
}

fn render_page_card(ui: &mut Ui, idx: usize, total: usize, item: &StagedScanPage, busy: bool) -> Option<TrayAction> {
    let mut picked = None;
    ui.push_id(item.id, |ui| {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(136.0);
            ui.vertical_centered(|ui| {
                Row::new().show(ui, |ui, _| {
                    Badge::new(format!("#{}", idx + 1)).show(ui);
                    if item.page.rotation_deg != 0 {
                        Badge::new(format!("{}°", item.page.rotation_deg)).show(ui);
                    }
                });
                if let Some(tex) = &item.preview {
                    let max_side = 104.0;
                    let sz = tex.size_vec2();
                    let scale = if sz.x.max(sz.y) > 0.0 { max_side / sz.x.max(sz.y) } else { 1.0 };
                    ui.add(egui::Image::new((tex.id(), sz * scale)));
                } else {
                    ui.allocate_space(vec2(72.0, 96.0));
                }
                Row::new().show(ui, |ui, _| {
                    if IconButton::new(IconId::new("rotate_ccw")).label(tl!("Rotate counterclockwise")).enabled(!busy).show(ui).clicked() {
                        picked = Some(TrayAction { index: idx, kind: TrayActionKind::RotateCcw });
                    }
                    if IconButton::new(IconId::new("rotate_cw")).label(tl!("Rotate clockwise")).enabled(!busy).show(ui).clicked() {
                        picked = Some(TrayAction { index: idx, kind: TrayActionKind::RotateCw });
                    }
                    if IconButton::new(IconId::new("chevron_left")).label(tl!("Move page left")).enabled(!busy && idx > 0).show(ui).clicked() {
                        picked = Some(TrayAction { index: idx, kind: TrayActionKind::MoveLeft });
                    }
                    if IconButton::new(IconId::new("chevron_right"))
                        .label(tl!("Move page right"))
                        .enabled(!busy && idx + 1 < total)
                        .show(ui)
                        .clicked()
                    {
                        picked = Some(TrayAction { index: idx, kind: TrayActionKind::MoveRight });
                    }
                    if IconButton::new(IconId::new("trash-2")).label(tl!("Delete page")).enabled(!busy).show(ui).clicked() {
                        picked = Some(TrayAction { index: idx, kind: TrayActionKind::Delete });
                    }
                });
            });
        });
    });
    picked
}

impl StackDialog for ScanDialogState {
    type Result = ScanDialogOutcome;

    fn id(&self) -> DialogId {
        self.id
    }

    fn key(&self) -> Option<&str> {
        Some(DIALOG_KEY)
    }

    fn show(&mut self, ui: &mut Ui, _stack: &DialogStack) -> Option<DialogResult<Self::Result>> {
        let ctx = ui.ctx().clone();
        self.poll(Some(&ctx));
        if let Some(outcome) = self.pending_outcome.take() {
            return Some(DialogResult::Ok(outcome));
        }
        let busy = self.is_busy();
        let finish_label = if self.destination() == ScanDestination::AppendActive { tl!("Append Pages") } else { tl!("Create PDF") };
        let accept = FooterButton::new(finish_label, DialogRole::Accept).stays_open(true).enabled(!self.staged.is_empty() && !busy);
        let cancel = FooterButton::new(tl!("Cancel"), DialogRole::Cancel);
        let shown = Dialog::new(tl!("Scan to PDF"))
            .opened(Bind::given(true))
            .resizable(true)
            .overlay(|o| o.size(vec2(740.0, 620.0)).min_size(vec2(520.0, 440.0)))
            .buttons([accept, cancel])
            .show(ui, |ui, _| self.render_body(ui));

        if let Some(outcome) = self.pending_outcome.take() {
            return Some(DialogResult::Ok(outcome));
        }
        if shown.picked == Some(0) {
            self.start_finish(Some(&ctx));
            return None;
        }
        if shown.closed.is_some() {
            let was_busy = busy || self.is_busy();
            self.cancel_active();
            if was_busy {
                return None;
            }
            return Some(DialogResult::Cancel);
        }
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_worker<F: FnOnce() + Send + 'static>(work: F) {
    let _ = std::thread::Builder::new().name("scan-ui-worker".to_owned()).spawn(work);
}

#[cfg(target_arch = "wasm32")]
fn spawn_worker<F: FnOnce() + Send + 'static>(_work: F) {}

struct FinishRequest {
    pages: Vec<ScannedPage>,
    post: ScanPostProcess,
    destination: ScanDestination,
    suggested_name: String,
    ocr_applied: bool,
}

fn build_outcome_worker(
    req: &FinishRequest,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<FinishMsg>,
    ctx: Option<&egui::Context>,
) -> Result<ScanDialogOutcome, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_owned());
    }
    let _ = tx.send(FinishMsg::Progress {
        message: if req.ocr_applied { tl!("Recognizing Thai text…").to_owned() } else { tl!("Building PDF…").to_owned() },
        fraction: 0.45,
    });
    if let Some(c) = ctx {
        c.request_repaint();
    }
    let mut worker = Session::new();
    let doc_id = worker.create_from_scanned_pages(&req.pages, &req.post).map_err(|e| e.to_string())?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_owned());
    }
    let pdf_bytes = worker.save_bytes(doc_id).map_err(|e| e.to_string())?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_owned());
    }
    Ok(ScanDialogOutcome {
        destination: req.destination,
        suggested_name: req.suggested_name.clone(),
        pdf_bytes,
        page_count: req.pages.len(),
        ocr_applied: req.ocr_applied,
    })
}

fn ensure_preview(ctx: &egui::Context, item: &mut StagedScanPage, cache: &mut HashMap<(u64, u16), TextureHandle>) {
    let rot = item.page.rotation_deg % 360;
    if let Some(existing) = cache.get(&(item.id, rot)) {
        item.preview = Some(existing.clone());
        return;
    }
    let Some(img) = decode_thumbnail_image(&item.page.png_bytes, rot) else { return };
    let tex = ctx.load_texture(format!("scan-thumb-{}-{rot}", item.id), img, TextureOptions::LINEAR);
    cache.insert((item.id, rot), tex.clone());
    item.preview = Some(tex);
}

fn decode_thumbnail_image(png_bytes: &[u8], rotation_deg: u16) -> Option<ColorImage> {
    let opts = DecodeOptions { keep_orientation: true, limits: Limits { max_alloc: MAX_PREVIEW_BYTES, ..Default::default() } };
    let img = decode_as_with(Format::Png, png_bytes, &opts).ok()?;
    let (w, h) = (usize::try_from(img.width()).ok()?, usize::try_from(img.height()).ok()?);
    if w == 0 || h == 0 {
        return None;
    }
    let rgba = to_rgba_u8(&img, w, h)?;
    let (tw, th, scaled) = downscale_rgba(&rgba, w, h, MAX_THUMB_EDGE);
    let (rw, rh, rotated) = rotate_rgba(&scaled, tw, th, rotation_deg);
    Some(ColorImage::from_rgba_unmultiplied([rw, rh], &rotated))
}

fn to_rgba_u8(img: &craft_image_codecs::Image, w: usize, h: usize) -> Option<Vec<u8>> {
    let px_count = w.checked_mul(h)?;
    let channels = match img.layout() {
        ChannelLayout::Gray => 1,
        ChannelLayout::GrayA => 2,
        ChannelLayout::Rgb => 3,
        ChannelLayout::Rgba => 4,
        _ => return None,
    };
    let samples: std::borrow::Cow<'_, [u8]> = if let Some(u8s) = img.as_u8() {
        std::borrow::Cow::Borrowed(u8s)
    } else {
        let u16s = img.to_u16_samples()?;
        std::borrow::Cow::Owned(u16s.into_iter().map(|v| (v >> 8) as u8).collect())
    };
    let mut out = Vec::with_capacity(px_count * 4);
    for px in samples.chunks_exact(channels) {
        match channels {
            1 => out.extend_from_slice(&[px[0], px[0], px[0], 255]),
            2 => out.extend_from_slice(&[px[0], px[0], px[0], px[1]]),
            3 => out.extend_from_slice(&[px[0], px[1], px[2], 255]),
            4 => out.extend_from_slice(px),
            _ => return None,
        }
    }
    (out.len() == px_count * 4).then_some(out)
}

fn downscale_rgba(src: &[u8], w: usize, h: usize, max_edge: usize) -> (usize, usize, Vec<u8>) {
    let longest = w.max(h);
    if longest <= max_edge || longest == 0 {
        return (w, h, src.to_vec());
    }
    let dw = (w * max_edge / longest).max(1);
    let dh = (h * max_edge / longest).max(1);
    let mut dst = vec![0_u8; dw * dh * 4];
    for dy in 0..dh {
        let sy = dy * h / dh;
        for dx in 0..dw {
            let sx = dx * w / dw;
            let s_off = (sy * w + sx) * 4;
            let d_off = (dy * dw + dx) * 4;
            dst[d_off..d_off + 4].copy_from_slice(&src[s_off..s_off + 4]);
        }
    }
    (dw, dh, dst)
}

fn rotate_rgba(src: &[u8], w: usize, h: usize, rotation_deg: u16) -> (usize, usize, Vec<u8>) {
    let rot = rotation_deg % 360;
    if rot == 0 || w == 0 || h == 0 {
        return (w, h, src.to_vec());
    }
    let mut dst = vec![0_u8; w * h * 4];
    let (out_w, out_h) = if matches!(rot, 90 | 270) { (h, w) } else { (w, h) };
    for sy in 0..h {
        for sx in 0..w {
            let (dx, dy) = match rot {
                90 => (h - 1 - sy, sx),
                180 => (w - 1 - sx, h - 1 - sy),
                270 => (sy, w - 1 - sx),
                _ => (sx, sy),
            };
            let s_off = (sy * w + sx) * 4;
            let d_off = (dy * out_w + dx) * 4;
            dst[d_off..d_off + 4].copy_from_slice(&src[s_off..s_off + 4]);
        }
    }
    (out_w, out_h, dst)
}

impl PdfCraftApp {
    /// Returns whether the currently active document allows appending scanned pages.
    pub(crate) fn can_append_active_doc(&self) -> bool {
        self.active_ids().and_then(|(_, id)| self.session.get(id)).is_some_and(|doc| doc.allows_assembly())
    }

    /// Opens the Acrobat-style Scan to PDF dialog and begins non-blocking device discovery.
    pub(crate) fn open_scan_dialog(&mut self, ctx: Option<&egui::Context>) {
        let can_append = self.can_append_active_doc();
        if let Some(dialog) = self.dialogs.get_mut::<ScanDialogState>() {
            dialog.set_can_append(can_append);
            return;
        }
        let mut state = ScanDialogState::new(can_append);
        state.start_discovery(ctx);
        crate::dialogs::host::open(self, state);
    }

    /// Polls any open Scan dialog background workers cleanly during logic updates.
    pub(crate) fn poll_scan_dialog(&mut self, ctx: &egui::Context) {
        let can_append = self.can_append_active_doc();
        if let Some(dialog) = self.dialogs.get_mut::<ScanDialogState>() {
            dialog.set_can_append(can_append);
            dialog.poll(Some(ctx));
        }
    }

    /// Polls any open Scan dialog background workers and applies completed PDF creation/append.
    pub(crate) fn scan_pass(&mut self, ctx: &egui::Context) {
        self.poll_scan_dialog(ctx);
        let Some(result) = self.dialogs.take::<ScanDialogState>() else { return };
        if let DialogResult::Ok(outcome) = result {
            self.apply_scan_outcome(ctx, outcome);
        }
    }

    fn apply_scan_outcome(&mut self, ctx: &egui::Context, outcome: ScanDialogOutcome) {
        let _ = (outcome.page_count, outcome.ocr_applied);
        match outcome.destination {
            ScanDestination::NewPdf => {
                self.open_scanned_document(&outcome.suggested_name, outcome.pdf_bytes, false);
            }
            ScanDestination::AppendActive => {
                let target = self.active_ids().and_then(|(_, id)| self.session.get(id).filter(|d| d.allows_assembly()).map(|d| d.info.pages.len()));
                self.append_or_fallback(ctx, outcome, target);
            }
        }
    }

    fn append_or_fallback(&mut self, ctx: &egui::Context, outcome: ScanDialogOutcome, target_at: Option<usize>) {
        let appended = target_at.is_some_and(|at| {
            let edit = Edit::InsertPagesFrom {
                name: outcome.suggested_name.clone(),
                bytes: Arc::clone(&outcome.pdf_bytes),
                pages: None,
                at,
                field_conflicts: FieldConflicts::Rename,
            };
            self.apply_edit(ctx, edit)
        });
        if appended {
            self.notify(tl!("Scanned document ready."));
        } else {
            self.open_scanned_document(&outcome.suggested_name, outcome.pdf_bytes, target_at.is_some());
        }
    }

    fn open_scanned_document(&mut self, name: &str, bytes: Arc<Vec<u8>>, fallback_after_append_failure: bool) {
        if let Err(err) = self.open_new_document(name, bytes) {
            self.notify(err);
        } else if fallback_after_append_failure {
            self.notify(tl!("Could not append to the active document; opened scanned pages as a new PDF."));
        } else {
            self.notify(tl!("Scanned document ready."));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    use craft_image_codecs::{EncodeOptions, Image, encode};
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};
    use pdfcraft_scan::{MockBackend, ScanBackendKind, ScanDevice, ScanSource, ScannedPage};

    fn sample_png_page(r: u8, g: u8, b: u8, width: u32, height: u32) -> Result<ScannedPage, String> {
        let pixel_count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .ok_or_else(|| "invalid dimensions".to_owned())?;
        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for _ in 0..pixel_count {
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        let img = Image::from_u8(width, height, ChannelLayout::Rgba, rgba).map_err(|e| e.to_string())?;
        let png_bytes = encode(&img, Format::Png, &EncodeOptions::default()).map_err(|e| e.to_string())?;
        Ok(ScannedPage { png_bytes, width, height, dpi: 150.0, rotation_deg: 0 })
    }

    fn pump_until(state: &mut ScanDialogState, timeout: Duration, mut pred: impl FnMut(&ScanDialogState) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            state.poll(None);
            if pred(state) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        state.poll(None);
        pred(state)
    }

    #[test]
    fn test_scan_dialog_multipage_staging_rotate_reorder_delete() -> Result<(), String> {
        let dev = ScanDevice {
            id: "mock-flatbed".to_owned(),
            name: "Mock Canon Scanner".to_owned(),
            backend: ScanBackendKind::Mock,
            supports_adf: true,
            supports_vendor_ui: false,
        };
        let p1 = sample_png_page(220, 40, 40, 24, 32)?;
        let p2 = sample_png_page(40, 200, 40, 24, 32)?;
        let p3 = sample_png_page(40, 40, 220, 24, 32)?;

        let mock = Arc::new(MockBackend::with_devices(vec![dev]).with_pages("mock-flatbed", vec![p1, p2, p3]));
        let mut mgr = ScanManager::new();
        mgr.register_arc(mock);

        let mut dialog = ScanDialogState::with_manager(Arc::new(mgr), true);
        dialog.start_discovery(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.devices().is_empty()), "discovery should find Mock scanner");

        dialog.set_source(ScanSource::Adf);
        dialog.start_scan(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.is_busy() && d.staged_pages().len() == 3), "ADF batch should stage 3 pages");

        // Flatbed "+ Scan Next Page" flow appends additional scans onto the existing tray.
        dialog.set_source(ScanSource::Flatbed);
        dialog.start_scan(None);
        assert!(
            pump_until(&mut dialog, Duration::from_secs(2), |d| !d.is_busy() && d.staged_pages().len() == 6),
            "second scan should append to staging tray"
        );

        let ids_before: Vec<u64> = dialog.staged_pages().iter().map(|p| p.id).collect();
        dialog.rotate_page_cw(0);
        assert_eq!(dialog.staged_pages()[0].page.rotation_deg, 90);
        dialog.rotate_page_ccw(0);
        assert_eq!(dialog.staged_pages()[0].page.rotation_deg, 0);
        dialog.rotate_page_ccw(1);
        assert_eq!(dialog.staged_pages()[1].page.rotation_deg, 270);

        dialog.move_page_right(0);
        assert_eq!(dialog.staged_pages()[0].id, ids_before[1]);
        assert_eq!(dialog.staged_pages()[1].id, ids_before[0]);

        dialog.move_page_left(1);
        assert_eq!(dialog.staged_pages()[0].id, ids_before[0]);
        assert_eq!(dialog.staged_pages()[1].id, ids_before[1]);

        dialog.delete_page(1);
        assert_eq!(dialog.staged_pages().len(), 5);
        assert_eq!(dialog.staged_pages()[0].id, ids_before[0]);
        assert_eq!(dialog.staged_pages()[1].id, ids_before[2]);

        // Also render the tray inside egui_kittest to verify thumbnail decoding & destination/phase accessors.
        assert!(dialog.can_append());
        dialog.set_destination(ScanDestination::AppendActive);
        assert_eq!(dialog.destination(), ScanDestination::AppendActive);
        assert_eq!(*dialog.phase(), ScanJobPhase::Idle);

        let mut h = Harness::builder().with_size(egui::vec2(1000.0, 720.0)).build_eframe(|cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = crate::PdfCraftApp::for_unit_tests();
            let _ = app.set_option(&cc.egui_ctx, "language", "en");
            crate::dialogs::host::open(&mut app, dialog);
            app
        });
        h.run_steps(2);
        let has_preview = h.state().dialogs.get::<ScanDialogState>().is_some_and(|d| d.staged_pages().iter().all(|p| p.preview.is_some()));
        assert!(has_preview, "every staged scan page should decode into an egui TextureHandle");
        Ok(())
    }

    #[test]
    fn test_scan_dialog_cancel_mid_scan_preserves_prior_pages_and_recovers() -> Result<(), String> {
        let dev = ScanDevice {
            id: "mock-slow".to_owned(),
            name: "Slow Mock Scanner".to_owned(),
            backend: ScanBackendKind::Mock,
            supports_adf: true,
            supports_vendor_ui: false,
        };
        let p = sample_png_page(180, 180, 180, 16, 16)?;
        let initial_mock = Arc::new(MockBackend::with_devices(vec![dev.clone()]).with_pages("mock-slow", vec![p.clone()]));
        let mut mgr = ScanManager::new();
        mgr.register_arc(initial_mock);

        let mut dialog = ScanDialogState::with_manager(Arc::new(mgr), false);
        dialog.start_discovery(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.devices().is_empty()));
        dialog.start_scan(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.is_busy() && d.staged_pages().len() == 1));
        let prior_id = dialog.staged_pages()[0].id;

        // Swap in a slow 8-page backend and cancel mid-scan.
        let slow_mock = Arc::new(MockBackend::with_devices(vec![dev]).with_pages("mock-slow", vec![p; 8]).with_page_delay(Duration::from_millis(90)));
        let mut slow_mgr = ScanManager::new();
        slow_mgr.register_arc(slow_mock);
        dialog.manager = Arc::new(slow_mgr);

        dialog.start_scan(None);
        assert!(dialog.is_busy(), "scan must enter busy Scanning phase");
        std::thread::sleep(Duration::from_millis(60));
        dialog.cancel_active();
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.is_busy()), "dialog must return cleanly to Idle after cancel");
        assert!(!dialog.staged_pages().is_empty(), "prior staged page must be preserved");
        assert_eq!(dialog.staged_pages()[0].id, prior_id);

        // Verify destination remains forced to NewPdf when no document is active.
        dialog.set_destination(ScanDestination::AppendActive);
        assert_eq!(dialog.destination(), ScanDestination::NewPdf);
        Ok(())
    }

    #[test]
    fn test_scan_dialog_append_option_disabled_when_no_document_open() {
        let mgr = Arc::new(ScanManager::new());
        let mut h = Harness::builder().with_size(egui::vec2(1000.0, 720.0)).build_eframe(|cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = crate::PdfCraftApp::for_unit_tests();
            let _ = app.set_option(&cc.egui_ctx, "language", "en");
            crate::dialogs::host::open(&mut app, ScanDialogState::with_manager(mgr, false));
            app
        });
        h.run_steps(2);

        let append_label = crate::i18n::t("Append to active document");
        let node = h.get_by_role_and_label(egui::accesskit::Role::RadioButton, append_label);
        assert!(node.accesskit_node().is_disabled(), "Append to active document must be disabled when no document is open");
    }

    #[test]
    fn test_scan_dialog_finish_new_and_append_and_thai_localization() -> Result<(), String> {
        let dev = ScanDevice {
            id: "mock-finish".to_owned(),
            name: "Finish Mock Scanner".to_owned(),
            backend: ScanBackendKind::Mock,
            supports_adf: true,
            supports_vendor_ui: false,
        };
        let p = sample_png_page(120, 140, 160, 32, 48)?;
        let mock = Arc::new(MockBackend::with_devices(vec![dev]).with_pages("mock-finish", vec![p]));
        let mut mgr = ScanManager::new();
        mgr.register_arc(mock);

        let mut dialog = ScanDialogState::with_manager(Arc::new(mgr), true);
        dialog.set_ocr_choice(ScanOcrChoice::None);
        assert_eq!(dialog.ocr_choice(), ScanOcrChoice::None);
        dialog.set_ocr_choice(ScanOcrChoice::Thai);
        assert_eq!(dialog.ocr_choice(), ScanOcrChoice::Thai);
        dialog.set_ocr_choice(ScanOcrChoice::None);
        dialog.start_discovery(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.devices().is_empty()));
        dialog.start_scan(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.is_busy() && d.staged_pages().len() == 1));
        dialog.set_destination(ScanDestination::NewPdf);
        dialog.start_finish(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(5), |d| !d.is_busy()));
        let outcome_new = dialog.take_outcome().ok_or_else(|| "expected NewPdf outcome".to_owned())?;
        assert_eq!(outcome_new.page_count, 1);
        assert!(!outcome_new.ocr_applied);

        // Build a second AppendActive outcome and apply both through PdfCraftApp.
        dialog.set_destination(ScanDestination::AppendActive);
        dialog.start_finish(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(5), |d| !d.is_busy()));
        let outcome_append = dialog.take_outcome().ok_or_else(|| "expected AppendActive outcome".to_owned())?;

        let mut h = Harness::builder().with_size(egui::vec2(1000.0, 720.0)).build_eframe(|cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = crate::PdfCraftApp::for_unit_tests();
            let _ = app.set_option(&cc.egui_ctx, "language", "en");
            app
        });
        h.run_steps(1);
        let ctx = h.ctx.clone();
        h.state_mut().apply_scan_outcome(&ctx, outcome_new);
        let initial_pages = h.state().active_ids().and_then(|(_, id)| h.state().session.get(id)).map_or(0, |d| d.info.pages.len());
        assert_eq!(initial_pages, 1);

        h.state_mut().apply_scan_outcome(&ctx, outcome_append);
        let appended_pages = h.state().active_ids().and_then(|(_, id)| h.state().session.get(id)).map_or(0, |d| d.info.pages.len());
        assert_eq!(appended_pages, 2);

        // Verify Thai localization helper resolves Scan UI labels thread-safely.
        if let Some(th) = crate::i18n::Lang::from_code("th") {
            assert_eq!(crate::i18n::tr(th, "Append to active document"), "ต่อท้ายไฟล์ที่เปิดอยู่");
            assert_eq!(crate::i18n::tr(th, "Create PDF from Scanner…"), "สร้าง PDF จากเครื่องสแกน…");
        }
        Ok(())
    }

    #[test]
    fn test_scan_dialog_offers_fast_scan_only_for_epson_network_flatbeds() {
        let device = |name: &str| ScanDevice {
            id: name.to_owned(),
            name: name.to_owned(),
            backend: ScanBackendKind::Wsd,
            supports_adf: true,
            supports_vendor_ui: false,
        };
        let devices = vec![device("EPSON123456 (L3250 Series)"), device("Canon G3000 series")];
        let mut mgr = ScanManager::new();
        mgr.register_arc(Arc::new(MockBackend::with_devices(devices.clone())));
        let mut dialog = ScanDialogState::with_manager(Arc::new(mgr), false);
        dialog.devices = devices;
        dialog.selected_device = Some(0);

        let mut h = Harness::builder().with_size(egui::vec2(1000.0, 720.0)).build_eframe(|cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = crate::PdfCraftApp::for_unit_tests();
            let _ = app.set_option(&cc.egui_ctx, "language", "en");
            crate::dialogs::host::open(&mut app, dialog);
            app
        });
        h.run_steps(2);
        let label = "Fast scan (slightly less sharp)";
        h.get_by_role_and_label(egui::accesskit::Role::CheckBox, label).click();
        h.run_steps(2);
        assert!(h.state().dialogs.get::<ScanDialogState>().is_some_and(|d| !d.fast), "fast scanning starts on and the checkbox turns it off");

        for (selected, source, offered) in [(0, ScanSource::Adf, false), (1, ScanSource::Flatbed, false), (0, ScanSource::Flatbed, true)] {
            let d = h.state_mut().dialogs.get_mut::<ScanDialogState>().expect("scan dialog");
            d.selected_device = Some(selected);
            d.source = source;
            h.run_steps(2);
            assert_eq!(h.query_by_label(label).is_some(), offered, "device {selected}, {source:?}");
        }
    }

    #[test]
    fn test_scan_dialog_cancel_button_while_busy_keeps_dialog_and_pages_then_closes_when_idle() -> Result<(), String> {
        let dev = ScanDevice {
            id: "mock-ui-cancel".to_owned(),
            name: "Cancel Mock Scanner".to_owned(),
            backend: ScanBackendKind::Mock,
            supports_adf: true,
            supports_vendor_ui: false,
        };
        let p = sample_png_page(190, 190, 190, 20, 20)?;
        let initial_mock = Arc::new(MockBackend::with_devices(vec![dev.clone()]).with_pages("mock-ui-cancel", vec![p.clone()]));
        let mut mgr = ScanManager::new();
        mgr.register_arc(initial_mock);

        let mut dialog = ScanDialogState::with_manager(Arc::new(mgr), true);
        dialog.start_discovery(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.devices().is_empty()));
        dialog.start_scan(None);
        assert!(pump_until(&mut dialog, Duration::from_secs(2), |d| !d.is_busy() && d.staged_pages().len() == 1));
        let prior_id = dialog.staged_pages()[0].id;

        // Swap in a slow 10-page backend so scanning stays active across UI clicks.
        let slow_mock =
            Arc::new(MockBackend::with_devices(vec![dev]).with_pages("mock-ui-cancel", vec![p; 10]).with_page_delay(Duration::from_millis(120)));
        let mut slow_mgr = ScanManager::new();
        slow_mgr.register_arc(slow_mock);
        dialog.manager = Arc::new(slow_mgr);

        let blank_pdf = Session::new().create_blank(595.0, 842.0, 1).map_err(|e| e.to_string())?;
        let mut h = Harness::builder().with_size(egui::vec2(1000.0, 720.0)).build_eframe(|cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = crate::PdfCraftApp::for_unit_tests();
            let _ = app.set_option(&cc.egui_ctx, "language", "en");
            let _ = app.open_bytes(&cc.egui_ctx, "active.pdf", None, blank_pdf.to_vec());
            crate::dialogs::host::open(&mut app, dialog);
            app
        });
        h.run_steps(2);

        // Start a second Flatbed scan via the UI button.
        h.get_by_role_and_label(egui::accesskit::Role::Button, "+ Scan Next Page").click();
        h.run_steps(2);
        assert!(
            h.state().dialogs.get::<ScanDialogState>().is_some_and(ScanDialogState::is_busy),
            "dialog should be busy scanning after clicking + Scan Next Page"
        );

        // Clicking dialog Cancel while busy must stop the active scan, stay open at Idle, and keep prior pages.
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Cancel").click();
        h.run_steps(2);
        std::thread::sleep(Duration::from_millis(140));
        h.run_steps(2);

        let stayed_open = h.state().dialogs.get::<ScanDialogState>();
        assert!(stayed_open.is_some(), "clicking Cancel while busy must keep the Scan dialog open");
        if let Some(d) = stayed_open {
            assert!(!d.is_busy(), "dialog must return to Idle after Cancel while busy");
            assert!(!d.staged_pages().is_empty(), "prior staged page must be preserved");
            assert_eq!(d.staged_pages()[0].id, prior_id);
        }
        let active_doc = h.state().active_ids().and_then(|(_, id)| h.state().session.get(id));
        assert!(active_doc.is_some_and(|d| d.info.pages.len() == 1 && !d.dirty), "active document must stay unmutated");

        // Clicking Cancel once back in Idle must close the dialog cleanly.
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Cancel").click();
        h.run_steps(2);
        assert!(h.state().dialogs.get::<ScanDialogState>().is_none(), "clicking Cancel while Idle must close the dialog");
        assert!(!h.state().modal_open());
        Ok(())
    }

    #[test]
    fn test_scan_dialog_assembly_restricted_and_apply_edit_fallback() -> Result<(), String> {
        let blank_pdf = Session::new().create_blank(595.0, 842.0, 1).map_err(|e| e.to_string())?;
        let mut cos_doc = pdfcraft_cos::Document::open(blank_pdf).map_err(|e| e.to_string())?;
        cos_doc
            .set_encryption(&pdfcraft_cos::NewEncryption {
                algorithm: pdfcraft_cos::Algorithm::Aes256,
                user_password: "",
                owner_password: "owner",
                permissions: 0b0100, // print only; assemble bit cleared
                encrypt_metadata: true,
                seed: [7; 32],
            })
            .map_err(|e| e.to_string())?;
        let restricted_bytes = pdfcraft_cos::write_full(&cos_doc, &Default::default()).map_err(|e| e.to_string())?;

        // Build valid scanned PDF outcome targeting AppendActive.
        let scanned_bytes = Session::new().create_blank(595.0, 842.0, 1).map_err(|e| e.to_string())?;
        let outcome = ScanDialogOutcome {
            destination: ScanDestination::AppendActive,
            suggested_name: "Scanned.pdf".to_owned(),
            pdf_bytes: scanned_bytes,
            page_count: 1,
            ocr_applied: false,
        };

        let mgr = Arc::new(ScanManager::new());
        let mut h = Harness::builder().with_size(egui::vec2(1000.0, 720.0)).build_eframe(|cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = crate::PdfCraftApp::for_unit_tests();
            let _ = app.set_option(&cc.egui_ctx, "language", "en");
            let _ = app.open_bytes(&cc.egui_ctx, "restricted.pdf", None, restricted_bytes);
            let can_append = app.can_append_active_doc();
            crate::dialogs::host::open(&mut app, ScanDialogState::with_manager(mgr, can_append));
            app
        });
        h.run_steps(2);

        let restricted_doc_id = h.state().active_ids().map(|(_, id)| id).ok_or_else(|| "expected active restricted doc".to_owned())?;
        let restricted_doc = h.state().session.get(restricted_doc_id).ok_or_else(|| "missing restricted doc".to_owned())?;
        assert!(restricted_doc.editable(), "restricted doc is still opened in editor");
        assert!(!restricted_doc.allows_assembly(), "assembly permission must be disallowed");
        assert!(!h.state().can_append_active_doc());

        let append_label = crate::i18n::t("Append to active document");
        let node = h.get_by_role_and_label(egui::accesskit::Role::RadioButton, append_label);
        assert!(node.accesskit_node().is_disabled(), "Append to active document must be disabled for assembly-restricted PDFs");

        // Close dialog, then verify apply_scan_outcome keeps restricted doc intact and opens scanned pages in a new tab.
        h.get_by_role_and_label(egui::accesskit::Role::Button, "Cancel").click();
        h.run_steps(2);
        let ctx = h.ctx.clone();
        h.state_mut().apply_scan_outcome(&ctx, outcome.clone());
        assert_eq!(h.state().views.len(), 2, "restricted doc append must fall back to opening a new PDF tab");
        assert_eq!(h.state().session.get(restricted_doc_id).map_or(0, |d| d.info.pages.len()), 1, "restricted doc page count must stay unchanged");

        // Also exercise append_or_fallback directly when apply_edit returns false on the active restricted tab.
        h.state_mut().active = Some(0);
        h.state_mut().append_or_fallback(&ctx, outcome, Some(1));
        assert_eq!(h.state().views.len(), 3, "apply_edit failure must still preserve scanned PDF as a new tab");
        assert_eq!(h.state().session.get(restricted_doc_id).map_or(0, |d| d.info.pages.len()), 1);
        Ok(())
    }
}
