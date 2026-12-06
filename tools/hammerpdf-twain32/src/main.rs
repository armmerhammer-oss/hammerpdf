#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable,
    clippy::cognitive_complexity,
    clippy::too_many_arguments,
    clippy::wildcard_imports,
    unsafe_op_in_unsafe_fn
)]

mod dib;
mod protocol;
mod twain_ffi;

use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::mpsc;

use protocol::{HelperCommand, HelperEvent};
use twain_ffi::{CancelSignal, ScanOutcome, TwainScanParams};

fn emit_event(ev: &HelperEvent) {
    if let Ok(line) = serde_json::to_string(ev) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn spawn_stdin_reader(cancel: Arc<CancelSignal>) -> mpsc::Receiver<HelperCommand> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line_res in stdin.lock().lines() {
            let Ok(line) = line_res else { break };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<HelperCommand>(trimmed) {
                Ok(HelperCommand::Cancel) => {
                    cancel.trigger_cancel();
                }
                Ok(cmd) => {
                    if tx.send(cmd).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    emit_event(&HelperEvent::Error { message: format!("invalid helper command: {err}") });
                }
            }
        }
    });
    rx
}

fn main() {
    let cancel = Arc::new(CancelSignal::new());
    let rx = spawn_stdin_reader(Arc::clone(&cancel));

    while let Ok(cmd) = rx.recv() {
        match cmd {
            HelperCommand::ListSources => match twain_ffi::list_sources() {
                Ok(devices) => emit_event(&HelperEvent::Sources { devices }),
                Err(message) => emit_event(&HelperEvent::Error { message }),
            },
            HelperCommand::Scan { source_name, dpi, color, paper, source, show_vendor_ui, out_dir } => {
                let params = TwainScanParams { source_name, dpi, color, paper, source, show_vendor_ui, out_dir };
                match twain_ffi::scan_with_twain(&params, Arc::clone(&cancel), &emit_event) {
                    Ok(ScanOutcome::Done(pages)) => emit_event(&HelperEvent::Done { pages }),
                    Ok(ScanOutcome::Cancelled) => emit_event(&HelperEvent::Cancelled),
                    Err(message) => emit_event(&HelperEvent::Error { message }),
                }
                break;
            }
            HelperCommand::Cancel => {
                cancel.trigger_cancel();
            }
        }
    }
}
