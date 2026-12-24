use pdfcraft_engine::Session;
use pdfcraft_engine::scan::{
    ColorMode, PaperSize, ScanDevice, ScanPostProcess, ScanRequest, ScanSource, acquire_pages, discover_scanners, find_device, parse_color_mode,
    parse_paper_size, parse_scan_source, validate_ocr_language,
};

use super::options::{SCAN_OPTIONS, flag, positional, validate_options};
use super::{CliError, Path, stdout_line};

struct ScanCliArgs<'a> {
    device: Option<&'a str>,
    escl: Option<&'a str>,
    dpi: u32,
    color: ColorMode,
    source: ScanSource,
    paper: PaperSize,
    fast: bool,
    deskew: bool,
    ocr: Option<&'a str>,
    append: Option<&'a str>,
    out: &'a str,
    json: bool,
}

pub(crate) fn run(args: &[String]) -> Result<(), CliError> {
    validate_options("scan", args, SCAN_OPTIONS)?;
    let pos = positional(args, SCAN_OPTIONS);
    if let Some(unexpected) = pos.first() {
        return Err(format!("scan: unexpected positional argument `{unexpected}`").into());
    }
    check_flag_values(args)?;

    let list_mode = args.iter().any(|a| a == "--list");
    let json_output = args.iter().any(|a| a == "--json");
    if list_mode {
        return run_list(args, json_output);
    }

    let parsed = parse_scan_args(args, json_output)?;
    run_acquire(&parsed)
}

fn check_flag_values(args: &[String]) -> Result<(), CliError> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if let Some(spec) = SCAN_OPTIONS.iter().find(|s| s.name == arg.as_str()) {
            if spec.takes_value {
                let Some(value) = args.get(i + 1) else {
                    return Err(format!("scan: {} needs a value", spec.name).into());
                };
                if value.trim().is_empty() {
                    return Err(format!("scan: {} cannot be empty", spec.name).into());
                }
                i += 2;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn run_list(args: &[String], json_output: bool) -> Result<(), CliError> {
    for incompatible in ["--device", "--dpi", "--color", "--source", "--paper", "--fast", "--deskew", "--ocr", "--append", "--out"] {
        if args.iter().any(|a| a == incompatible) {
            return Err(format!("scan: {incompatible} cannot be used with --list").into());
        }
    }
    let escl = flag(args, "--escl");
    let discovered = discover_scanners(escl).map_err(|e| format!("scan: {e}"))?;
    if json_output {
        let payload = serde_json::json!({
            "devices": discovered.devices.iter().map(device_json).collect::<Vec<_>>(),
            "errors": discovered.errors.iter().map(|(b, e)| serde_json::json!({ "backend": b.label(), "error": e.to_string() })).collect::<Vec<_>>(),
        });
        let text = serde_json::to_string_pretty(&payload).map_err(|e| format!("scan: {e}"))?;
        return stdout_line(format_args!("{text}"));
    }

    if discovered.devices.is_empty() {
        stdout_line(format_args!("No scanners found."))?;
    } else {
        for dev in &discovered.devices {
            let adf = if dev.supports_adf { " [ADF]" } else { "" };
            stdout_line(format_args!("{}\t{}\t{}{}", dev.id, dev.name, dev.backend.label(), adf))?;
        }
    }
    for (backend, err) in &discovered.errors {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), "scan warning ({}): {err}", backend.label());
    }
    Ok(())
}

fn parse_scan_args<'a>(args: &'a [String], json_output: bool) -> Result<ScanCliArgs<'a>, CliError> {
    let device = flag(args, "--device");
    let escl = flag(args, "--escl");
    if device.is_none() && escl.is_none() {
        return Err("scan: provide --list, --device NAME, or --escl HOST".into());
    }
    let out = flag(args, "--out").ok_or("scan: --out FILE is required")?;

    let dpi = match flag(args, "--dpi") {
        Some(raw) => raw
            .parse::<u32>()
            .ok()
            .filter(|d| (72..=1200).contains(d))
            .ok_or_else(|| format!("scan: bad --dpi: expected an integer from 72 to 1200, got {raw:?}"))?,
        None => 300,
    };
    let color = match flag(args, "--color") {
        Some(raw) => parse_color_mode(raw).map_err(|e| format!("scan: {e}"))?,
        None => ColorMode::Color,
    };
    let source = match flag(args, "--source") {
        Some(raw) => parse_scan_source(raw).map_err(|e| format!("scan: {e}"))?,
        None => ScanSource::Flatbed,
    };
    let paper = match flag(args, "--paper") {
        Some(raw) => parse_paper_size(raw).map_err(|e| format!("scan: {e}"))?,
        None => PaperSize::A4,
    };
    let fast = args.iter().any(|a| a == "--fast");
    let deskew = args.iter().any(|a| a == "--deskew");
    let ocr = flag(args, "--ocr");
    validate_ocr_language(ocr).map_err(|e| format!("scan: {e}"))?;
    let append = flag(args, "--append");

    Ok(ScanCliArgs { device, escl, dpi, color, source, paper, fast, deskew, ocr, append, out, json: json_output })
}

fn run_acquire(parsed: &ScanCliArgs<'_>) -> Result<(), CliError> {
    let mut session = Session::new();
    let existing_doc = if let Some(path) = parsed.append {
        let bytes = super::commands::read(path)?;
        let id = session.open(path, None, bytes, None).map_err(|e| format!("scan: {e}"))?;
        if let Some(reason) = session.get(id).and_then(|d| d.read_only_reason.as_deref()) {
            return Err(format!("scan: cannot append to {path}: {reason}").into());
        }
        Some(id)
    } else {
        None
    };

    let discovered = discover_scanners(parsed.escl).map_err(|e| format!("scan: {e}"))?;
    let selected = if parsed.escl.is_some() && parsed.device.is_none() {
        discovered.devices.first().ok_or("scan: no eSCL scanner responded")?
    } else {
        let query = parsed.device.ok_or("scan: --device or --escl is required")?;
        find_device(&discovered.devices, query).map_err(|e| format!("scan: {e}"))?
    };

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
    let pages = acquire_pages(&discovered.manager, &req).map_err(|e| format!("scan: {e}"))?;
    let post = ScanPostProcess { auto_deskew: parsed.deskew, auto_ocr_language: parsed.ocr.map(str::to_owned) };

    let doc_id = match existing_doc {
        Some(id) => {
            session.append_scanned_pages(id, &pages, &post).map_err(|e| format!("scan: {e}"))?;
            id
        }
        None => session.create_from_scanned_pages(&pages, &post).map_err(|e| format!("scan: {e}"))?,
    };

    let pdf_bytes = session.save_bytes(doc_id).map_err(|e| format!("scan: {e}"))?;
    craft::atomic::atomic_write(Path::new(parsed.out), &pdf_bytes).map_err(|e| format!("{}: {e}", parsed.out))?;

    let total_pages = session.get(doc_id).map_or(pages.len(), |d| d.info.pages.len());
    if parsed.json {
        let payload = serde_json::json!({
            "out": parsed.out,
            "device": device_json(selected),
            "pages_scanned": pages.len(),
            "pages": total_pages,
            "appended": existing_doc.is_some(),
        });
        let text = serde_json::to_string_pretty(&payload).map_err(|e| format!("scan: {e}"))?;
        stdout_line(format_args!("{text}"))
    } else {
        stdout_line(format_args!(
            "Wrote {} ({} scanned page{}, {} total page{})",
            parsed.out,
            pages.len(),
            if pages.len() == 1 { "" } else { "s" },
            total_pages,
            if total_pages == 1 { "" } else { "s" }
        ))
    }
}

fn device_json(dev: &ScanDevice) -> serde_json::Value {
    serde_json::json!({
        "id": dev.id,
        "name": dev.name,
        "backend": dev.backend.label(),
        "supports_adf": dev.supports_adf,
        "supports_vendor_ui": dev.supports_vendor_ui,
    })
}
