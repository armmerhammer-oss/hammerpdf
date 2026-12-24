use pdfcraft_engine::DocId;
use pdfcraft_engine::scan::{
    ColorMode, PaperSize, ScanDevice, ScanPostProcess, ScanRequest, ScanSource, acquire_pages, discover_scanners, find_device, parse_color_mode,
    parse_paper_size, parse_scan_source, validate_ocr_language,
};

use super::error::{Result, ToolError, failed};
use super::json::{Args, summary};
use super::paths::write_atomic;
use super::{Automation, PathBuf, Value, json};

struct ParsedScanCall {
    device: Option<String>,
    escl: Option<String>,
    dpi: u32,
    color: ColorMode,
    source: ScanSource,
    paper: PaperSize,
    fast: bool,
    post: ScanPostProcess,
    target_doc: Option<DocId>,
    out_path: Option<PathBuf>,
}

impl Automation {
    pub(crate) fn doc_scan(&mut self, a: &Args) -> Result<Value> {
        // Always enforce path confinement on `out` before validating or probing scanners.
        let out_path = a.opt_str("out")?.map(|p| self.resolve(p, true)).transpose()?;
        match a.str("action")? {
            "list" => run_list(a, out_path.as_deref()),
            "scan" => self.run_scan(a, out_path),
            other => Err(ToolError::InvalidArgs(format!("unknown action {other:?} (expected `list` or `scan`)"))),
        }
    }

    fn run_scan(&mut self, a: &Args, out_path: Option<PathBuf>) -> Result<Value> {
        let parsed = parse_scan_call(self, a, out_path)?;
        let discovered = discover_scanners(parsed.escl.as_deref()).map_err(failed)?;
        let selected = select_target_device(&discovered.devices, parsed.device.as_deref(), parsed.escl.is_some())?;
        let req = ScanRequest {
            device_id: selected.id.clone(),
            backend: selected.backend,
            source: parsed.source,
            color: parsed.color,
            dpi: parsed.dpi,
            paper: parsed.paper,
            show_vendor_ui: false,
            fast: parsed.fast,
        };
        let pages = acquire_pages(&discovered.manager, &req).map_err(failed)?;
        let pages_scanned = pages.len();

        let (doc_id, pages_added) = match parsed.target_doc {
            Some(id) => {
                let added = self.session.append_scanned_pages(id, &pages, &parsed.post).map_err(failed)?;
                (id, Some(added))
            }
            None => {
                let id = self.session.create_from_scanned_pages(&pages, &parsed.post).map_err(failed)?;
                (id, None)
            }
        };

        let written_path = if let Some(path) = parsed.out_path {
            let bytes = self.session.save_bytes(doc_id).map_err(failed)?;
            write_atomic(&path, &bytes)?;
            Some(path.to_string_lossy().into_owned())
        } else {
            None
        };

        let doc = self.session.get(doc_id).ok_or_else(|| failed("the scanned document vanished"))?;
        let mut resp = summary(doc);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("device".into(), json!(device_json(selected)));
            obj.insert("pages_scanned".into(), json!(pages_scanned));
            if let Some(added) = pages_added {
                obj.insert("pages_added".into(), json!(added));
            }
            if let Some(path) = written_path {
                obj.insert("out".into(), json!(path));
            }
        }
        Ok(resp)
    }
}

fn run_list(a: &Args, out_path: Option<&super::Path>) -> Result<Value> {
    if out_path.is_some() {
        return Err(ToolError::InvalidArgs("`out` is only supported when `action` is `scan`".into()));
    }
    let escl = match a.opt_str("escl")? {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ToolError::InvalidArgs("`escl` cannot be empty".into()));
            }
            Some(trimmed)
        }
        None => None,
    };
    let discovered = discover_scanners(escl).map_err(failed)?;
    let device_list: Vec<Value> = discovered.devices.iter().map(device_json).collect();
    let error_list: Vec<Value> =
        discovered.errors.into_iter().map(|(backend, err)| json!({ "backend": backend.label(), "error": err.to_string() })).collect();
    Ok(json!({ "devices": device_list, "errors": error_list }))
}

fn parse_scan_call(automation: &Automation, a: &Args, out_path: Option<PathBuf>) -> Result<ParsedScanCall> {
    let device = a.opt_str("device")?.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let escl = a.opt_str("escl")?.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    if device.is_none() && escl.is_none() {
        return Err(ToolError::InvalidArgs("`scan` requires `device` or `escl`".into()));
    }
    let dpi = match a.opt_int("dpi")? {
        Some(v) => u32::try_from(v)
            .ok()
            .filter(|d| (72..=1200).contains(d))
            .ok_or_else(|| ToolError::InvalidArgs("`dpi` must be between 72 and 1200".into()))?,
        None => 300,
    };
    let color = match a.opt_str("color")? {
        Some(c) => parse_color_mode(c).map_err(|e| ToolError::InvalidArgs(e.to_string()))?,
        None => ColorMode::Color,
    };
    let source = match a.opt_str("source")? {
        Some(s) => parse_scan_source(s).map_err(|e| ToolError::InvalidArgs(e.to_string()))?,
        None => ScanSource::Flatbed,
    };
    let paper = match a.opt_str("paper")? {
        Some(p) => parse_paper_size(p).map_err(|e| ToolError::InvalidArgs(e.to_string()))?,
        None => PaperSize::A4,
    };
    let fast = a.opt_bool("fast")?.unwrap_or(false);
    let auto_deskew = a.opt_bool("deskew")?.unwrap_or(false);
    let auto_ocr_language = a.opt_str("ocr")?.map(str::to_owned);
    validate_ocr_language(auto_ocr_language.as_deref()).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;

    let target_doc = if a.get("doc").is_some() {
        let doc = automation.doc(a)?;
        if let Some(reason) = &doc.read_only_reason {
            return Err(failed(reason));
        }
        Some(doc.id)
    } else {
        None
    };

    Ok(ParsedScanCall {
        device,
        escl,
        dpi,
        color,
        source,
        paper,
        fast,
        post: ScanPostProcess { auto_deskew, auto_ocr_language },
        target_doc,
        out_path,
    })
}

fn select_target_device<'a>(devices: &'a [ScanDevice], device: Option<&str>, explicit_escl: bool) -> Result<&'a ScanDevice> {
    if explicit_escl && device.is_none() {
        return devices.first().ok_or_else(|| failed("no eSCL scanner responded"));
    }
    let query = device.ok_or_else(|| ToolError::InvalidArgs("`scan` requires `device` or `escl`".into()))?;
    find_device(devices, query).map_err(failed)
}

fn device_json(dev: &ScanDevice) -> Value {
    json!({
        "id": dev.id,
        "name": dev.name,
        "backend": dev.backend.label(),
        "supports_adf": dev.supports_adf,
        "supports_vendor_ui": dev.supports_vendor_ui,
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::*;

    fn sample_png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut img =
            craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, vec![240u8; (width * height) as usize])
                .unwrap();
        img.meta.dpi = Some((300.0, 300.0));
        let opts = craft_image_codecs::EncodeOptions {
            png_compression: craft_image_codecs::PngCompression::Fast,
            embed_metadata: true,
            ..Default::default()
        };
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).unwrap()
    }

    struct MockEsclServer {
        url: String,
        stop: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl Drop for MockEsclServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn spawn_mock_escl(png: Vec<u8>) -> MockEsclServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{}/eSCL", addr);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let job_served = Arc::new(AtomicUsize::new(0));
        let handle = thread::spawn(move || {
            let caps_xml = concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">"#,
                r#"<pwg:Version>2.63</pwg:Version><pwg:MakeAndModel>Mock Scan Jet</pwg:MakeAndModel>"#,
                r#"<scan:Platen><scan:PlatenInputCaps><scan:MinWidth>1</scan:MinWidth><scan:MaxWidth>2550</scan:MaxWidth>"#,
                r#"<scan:MinHeight>1</scan:MinHeight><scan:MaxHeight>3508</scan:MaxHeight>"#,
                r#"<scan:SettingProfiles><scan:SettingProfile><scan:ColorModes><scan:ColorMode>RGB24</scan:ColorMode><scan:ColorMode>Grayscale8</scan:ColorMode></scan:ColorModes>"#,
                r#"<scan:DocumentFormats><scan:DocumentFormat>image/png</scan:DocumentFormat></scan:DocumentFormats>"#,
                r#"<scan:SupportedResolutions><scan:DiscreteResolutions><scan:DiscreteResolution><scan:XResolution>300</scan:XResolution><scan:YResolution>300</scan:YResolution></scan:DiscreteResolution></scan:DiscreteResolutions></scan:SupportedResolutions>"#,
                r#"</scan:SettingProfile></scan:SettingProfiles></scan:PlatenInputCaps></scan:Platen>"#,
                r#"</scan:ScannerCapabilities>"#
            );
            while !stop_srv.load(Ordering::Acquire) {
                let mut stream = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_nonblocking(false);
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                if first_line.starts_with("GET /eSCL/ScannerCapabilities") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        caps_xml.len(),
                        caps_xml
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if first_line.starts_with("POST /eSCL/ScanJobs") {
                    job_served.store(0, Ordering::SeqCst);
                    let resp = "HTTP/1.1 201 Created\r\nLocation: /eSCL/ScanJobs/1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                } else if first_line.starts_with("GET /eSCL/ScanJobs/1/NextDocument") {
                    if job_served.fetch_add(1, Ordering::SeqCst) == 0 {
                        let header =
                            format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len());
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&png);
                    } else {
                        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        });
        MockEsclServer { url, stop, handle: Some(handle) }
    }

    fn call_json(a: &mut Automation, args: Value) -> Value {
        let out = a.call("doc_scan", &args).unwrap();
        match &out[0] {
            crate::Content::Json(v) => v.clone(),
            other => panic!("expected Json content, got {other:?}"),
        }
    }

    #[test]
    fn doc_scan_validates_args_and_confinement_before_hardware() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Automation::new().with_root(dir.path()).unwrap();

        assert!(matches!(a.call("doc_scan", &json!({})), Err(ToolError::InvalidArgs(_))));
        assert!(matches!(a.call("doc_scan", &json!({ "action": "bogus" })), Err(ToolError::InvalidArgs(_))));
        assert!(matches!(a.call("doc_scan", &json!({ "action": "scan" })), Err(ToolError::InvalidArgs(_))));
        assert!(matches!(a.call("doc_scan", &json!({ "action": "scan", "device": "x", "dpi": 10 })), Err(ToolError::InvalidArgs(_))));
        assert!(matches!(a.call("doc_scan", &json!({ "action": "scan", "device": "x", "color": "sepia" })), Err(ToolError::InvalidArgs(_))));
        assert!(matches!(a.call("doc_scan", &json!({ "action": "scan", "device": "x", "ocr": "zz" })), Err(ToolError::InvalidArgs(_))));
        let escape = a.call("doc_scan", &json!({ "action": "scan", "device": "x", "out": "../escape.pdf" }));
        assert!(matches!(escape, Err(ToolError::Failed(ref m)) if m.contains("outside")), "got {escape:?}");
    }

    #[test]
    fn doc_scan_list_and_scan_with_loopback_escl_creates_and_appends() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = Automation::new().with_root(dir.path()).unwrap();
        let server = spawn_mock_escl(sample_png_bytes(120, 160));

        let listed = call_json(&mut a, json!({ "action": "list", "escl": &server.url }));
        assert_eq!(listed["devices"].as_array().unwrap().len(), 1);
        assert_eq!(listed["devices"][0]["backend"], "eSCL");

        let created =
            call_json(&mut a, json!({ "action": "scan", "escl": &server.url, "dpi": 300, "color": "gray", "deskew": true, "out": "scanned.pdf" }));
        assert_eq!(created["pages"], 1);
        assert_eq!(created["pages_scanned"], 1);
        assert!(dir.path().join("scanned.pdf").is_file());

        let doc_id = created["doc"].as_u64().unwrap();
        let appended = call_json(&mut a, json!({ "action": "scan", "escl": &server.url, "doc": doc_id }));
        assert_eq!(appended["pages_added"], 1);
        assert_eq!(appended["pages"], 2);

        a.call("edit_undo", &json!({ "doc": doc_id })).unwrap();
        let info = match &a.call("doc_info", &json!({ "doc": doc_id })).unwrap()[0] {
            crate::Content::Json(v) => v.clone(),
            other => panic!("expected Json content, got {other:?}"),
        };
        assert_eq!(info["pages"].as_array().unwrap().len(), 1);

        a.call("edit_redo", &json!({ "doc": doc_id })).unwrap();
        let info2 = match &a.call("doc_info", &json!({ "doc": doc_id })).unwrap()[0] {
            crate::Content::Json(v) => v.clone(),
            other => panic!("expected Json content, got {other:?}"),
        };
        assert_eq!(info2["pages"].as_array().unwrap().len(), 2);
    }
}
