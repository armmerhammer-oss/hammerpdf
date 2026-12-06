use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

const BIN: &str = env!("CARGO_BIN_EXE_hammerpdf-cli");

struct MockEsclServer {
    url: String,
    stop: Arc<AtomicBool>,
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

fn sample_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut img =
        craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, vec![240u8; (width * height) as usize]).unwrap();
    img.meta.dpi = Some((300.0, 300.0));
    let opts =
        craft_image_codecs::EncodeOptions { png_compression: craft_image_codecs::PngCompression::Fast, embed_metadata: true, ..Default::default() };
    craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).unwrap()
}

fn spawn_mock_escl(png: Vec<u8>) -> MockEsclServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{}/eSCL", addr);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let job_served = Arc::new(AtomicUsize::new(0));
    let handle = thread::spawn(move || {
        let caps_xml = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<scan:ScannerCapabilities xmlns:scan="http://schemas.hp.com/imaging/escl/2011/05/03" xmlns:pwg="http://www.pwg.org/schemas/2010/12/sm">"#,
            r#"<pwg:Version>2.63</pwg:Version><pwg:MakeAndModel>CLI Mock Scanner</pwg:MakeAndModel>"#,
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
                    let header = format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len());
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

#[test]
fn scan_help_and_validation_errors() {
    let help = Command::new(BIN).args(["scan", "--help"]).output().unwrap();
    assert!(help.status.success(), "scan --help failed: {}", String::from_utf8_lossy(&help.stderr));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("scan") && help_text.contains("--deskew") && help_text.contains("--ocr"));

    for bad_args in [
        vec!["scan"],
        vec!["scan", "--bogus"],
        vec!["scan", "--list", "--out", "out.pdf"],
        vec!["scan", "--device", "x"],
        vec!["scan", "--device", "x", "--out", "out.pdf", "--dpi", "10"],
        vec!["scan", "--device", "x", "--out", "out.pdf", "--color", "sepia"],
        vec!["scan", "--device", "x", "--out", "out.pdf", "--source", "tray"],
        vec!["scan", "--device", "x", "--out", "out.pdf", "--ocr", "zz"],
        vec!["scan", "--device", "x", "--out", "--other"],
    ] {
        let out = Command::new(BIN).args(&bad_args).output().unwrap();
        assert!(!out.status.success(), "expected failure for {bad_args:?}");
        assert!(!out.stderr.is_empty(), "expected error on stderr for {bad_args:?}");
    }
}

#[test]
fn scan_list_create_and_append_via_loopback_escl() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-cli-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let server = spawn_mock_escl(sample_png_bytes(120, 160));

    let list_out = Command::new(BIN).current_dir(&dir).args(["scan", "--list", "--escl", &server.url, "--json"]).output().unwrap();
    assert!(list_out.status.success(), "scan --list failed: {}", String::from_utf8_lossy(&list_out.stderr));
    let listed: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(listed["devices"].as_array().unwrap().len(), 1);
    assert_eq!(listed["devices"][0]["name"], "CLI Mock Scanner");

    let first_pdf = dir.join("first.pdf");
    let create_out = Command::new(BIN)
        .current_dir(&dir)
        .args(["scan", "--escl", &server.url, "--dpi", "300", "--color", "gray", "--deskew", "--out", "first.pdf", "--json"])
        .output()
        .unwrap();
    assert!(create_out.status.success(), "scan create failed: {}", String::from_utf8_lossy(&create_out.stderr));
    let created: serde_json::Value = serde_json::from_slice(&create_out.stdout).unwrap();
    assert_eq!(created["pages_scanned"], 1);
    assert_eq!(created["pages"], 1);
    assert!(first_pdf.is_file());

    let append_out = Command::new(BIN)
        .current_dir(&dir)
        .args(["scan", "--escl", &server.url, "--append", "first.pdf", "--out", "combined.pdf", "--json"])
        .output()
        .unwrap();
    assert!(append_out.status.success(), "scan append failed: {}", String::from_utf8_lossy(&append_out.stderr));
    let appended: serde_json::Value = serde_json::from_slice(&append_out.stdout).unwrap();
    assert_eq!(appended["pages_scanned"], 1);
    assert_eq!(appended["pages"], 2);
    assert_eq!(appended["appended"], true);

    let info_out = Command::new(BIN).current_dir(&dir).args(["info", "combined.pdf"]).output().unwrap();
    assert!(info_out.status.success());
    let info: serde_json::Value = serde_json::from_slice(&info_out.stdout).unwrap();
    assert_eq!(info["pages"], 2);

    let _ = std::fs::remove_dir_all(&dir);
}
