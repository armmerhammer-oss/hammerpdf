//! Flatbed scans over Epson's own network scan service (ESC/I-2 commands on TCP port 1865).
//!
//! Entry-level Epson printers also answer WSD, but their WSD service offers only 100 and 300 dpi
//! and sends gray pages uncompressed. The native service offers every resolution the sensor has and
//! sends JPEG while the carriage is still moving. Measured on an L3250 over Wi-Fi, one A4 page:
//! 300 dpi gray takes 10 s instead of 17 s, and 150 dpi color, which WSD does not offer, 10 s.
//!
//! Every request and reply is wrapped in an `IS` packet. A command is `NAMEx` plus a seven-digit
//! hex payload length; a reply is a 64-byte block of `#tag` fields that states how many data bytes follow.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use craft_image_codecs::Image;

use crate::types::{ColorMode, ScanError};

/// TCP port of the Epson network scan service.
pub(crate) const EPSON_SCAN_PORT: u16 = 1865;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to keep reconnecting when the scanner hangs up during the handshake, as it does while
/// it is still closing the previous session.
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_DELAY: Duration = Duration::from_millis(500);
/// Longest wait for a scanner that reports itself busy. After about six A4 color pages within two
/// minutes, an L3250 rests for 38 s after every page until it has been idle for about two minutes.
const READY_TIMEOUT: Duration = Duration::from_secs(45);
const READY_POLL_DELAY: Duration = Duration::from_millis(500);
/// Longest wait for the first image bytes after the scan command. Usually 2 s, but up to 17 s was
/// seen right after the scanner had been busy.
const FIRST_DATA_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest pause between image blocks once the page has started.
const STALL_TIMEOUT: Duration = Duration::from_secs(20);
const READ_POLL_SLICE: Duration = Duration::from_millis(200);
const IMAGE_POLL_DELAY: Duration = Duration::from_millis(20);
/// Extra time to finish the packet being read after a cancel, so that the scanner can still be told to stop.
const CANCEL_GRACE: Duration = Duration::from_secs(1);

const PACKET_HEADER_LEN: usize = 12;
const REPLY_LEN: usize = 64;
const COMMAND_LEN: usize = 12;
const MAX_REPLY_DATA: usize = 4 * 1024 * 1024;
const MAX_PAGE_BYTES: usize = 256 * 1024 * 1024;

const PASS_THROUGH: u16 = 0x2000;
const LOCK: u16 = 0x2100;
const UNLOCK: u16 = 0x2101;
/// Lock request payload; the last four bytes are the lock lifetime in seconds.
const LOCK_PAYLOAD: [u8; 7] = [0x01, 0xa0, 0x04, 0x00, 0x00, 0x01, 0x2c];
const ENTER_EXTENDED_MODE: &[u8] = b"\x1cX";
const ACK: u8 = 0x06;

/// What to scan: color, requested resolution and page size in thousandths of an inch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageSetup {
    pub(crate) color: ColorMode,
    pub(crate) dpi: u32,
    pub(crate) region_mils: (u32, u32),
    /// Scan fewer lines down the page, which lets the carriage move faster.
    pub(crate) fast: bool,
}

impl PageSetup {
    /// Lines per inch down the page. Only this sets the carriage speed; dots across the page cost no time.
    /// Fast pages keep at least 200 lines so that small print stays readable. One A4 page at 300 dpi across on
    /// an L3250: color takes 23 s at 300 lines and 11 s at 200, gray 10 s at 300 lines and 6.5 s at 200. Gray
    /// goes no faster with fewer lines; color would take 9.4 s at 150.
    fn lines_per_inch(self, dpi: u32) -> u32 {
        if self.fast { (dpi / 2).max(200).min(dpi) } else { dpi }
    }
}

/// One JPEG page and the resolution it was scanned at, across and down the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EpsonPage {
    pub(crate) jpeg: Vec<u8>,
    pub(crate) dpi: u32,
    pub(crate) lines_per_inch: u32,
}

/// A step of the scan that is worth telling the user about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    WaitingForScanner,
    Scanning,
}

/// Why a scan over the native service produced no page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EpsonError {
    /// Nothing was scanned: the service is missing, busy or does not offer the mode. Another channel can still be used.
    Unavailable(String),
    /// The page had started when the scan failed.
    Interrupted(ScanError),
    Cancelled,
}

impl From<ScanError> for EpsonError {
    fn from(err: ScanError) -> Self {
        match err {
            ScanError::Cancelled => Self::Cancelled,
            other => Self::Unavailable(other.to_string()),
        }
    }
}

/// A 64-byte reply: its `#tag` fields and the number of data bytes that follow.
#[derive(Debug, Default, PartialEq, Eq)]
struct Reply {
    fields: Vec<String>,
    data_len: usize,
}

impl Reply {
    fn parse(raw: &[u8]) -> Result<Self, ScanError> {
        let bad = || ScanError::Protocol("Epson scanner sent a malformed reply".into());
        let head = raw.get(..COMMAND_LEN).ok_or_else(bad)?;
        let len_text = std::str::from_utf8(&head[5..]).map_err(|_| bad())?;
        let data_len = usize::from_str_radix(len_text, 16).map_err(|_| bad())?;
        if head[4] != b'x' || data_len > MAX_REPLY_DATA {
            return Err(bad());
        }
        let fields = String::from_utf8_lossy(&raw[COMMAND_LEN..])
            .split('#')
            .map(|field| field.trim_end_matches(['-', ' ', '\0']))
            .filter(|field| !field.is_empty())
            .map(str::to_owned)
            .collect();
        Ok(Self { fields, data_len })
    }

    fn value(&self, tag: &str) -> Option<&str> {
        self.fields.iter().find_map(|field| field.strip_prefix(tag))
    }
}

/// Modes and limits the flatbed reports.
#[derive(Debug, Default, PartialEq, Eq)]
struct FlatbedCaps {
    dpis: Vec<u32>,
    colors: Vec<String>,
    jpeg: bool,
    /// Largest scan area in hundredths of an inch.
    area: Option<(u32, u32)>,
}

impl FlatbedCaps {
    fn parse(info: &[u8], capabilities: &[u8]) -> Self {
        let info = String::from_utf8_lossy(info);
        let capabilities = String::from_utf8_lossy(capabilities);
        let list = |tag: &str| capabilities.split('#').find_map(|field| field.strip_prefix(tag)).unwrap_or_default();

        let sub_scan = parse_numbers(list("RSSLIST"));
        let dpis = parse_numbers(list("RSMLIST")).into_iter().filter(|dpi| sub_scan.contains(dpi)).collect();
        let colors = list("COLLIST").as_bytes().as_chunks::<4>().0.iter().map(|c| String::from_utf8_lossy(c).into_owned()).collect();
        let area = info.split('#').find_map(|field| field.strip_prefix("FB AREA")).map(parse_numbers).and_then(|n| Some((*n.first()?, *n.get(1)?)));
        Self { dpis, colors, jpeg: list("FMTLIST").contains("JPG"), area }
    }

    /// Resolutions to try, in order: the requested one, then the nearest listed one. The list names
    /// only the native steps; an L3250 also scans at the resolutions in between, such as 200 dpi.
    fn dpis_to_try(&self, requested: u32) -> Vec<u32> {
        let (Some(&low), Some(&high)) = (self.dpis.iter().min(), self.dpis.iter().max()) else { return Vec::new() };
        let exact = requested.clamp(low, high);
        let nearest = self.dpis.iter().copied().min_by_key(|&dpi| (dpi.abs_diff(exact), dpi));
        std::iter::once(exact).chain(nearest.filter(|&dpi| dpi != exact)).collect()
    }
}

/// Reads a run of ESC/I-2 numbers: `d` plus three decimal digits or `i` plus seven.
fn parse_numbers(text: &str) -> Vec<u32> {
    let mut numbers = Vec::new();
    let mut rest = text;
    while let Some(kind) = rest.chars().next() {
        let digits = match kind {
            'd' => 3,
            'i' => 7,
            _ => break,
        };
        let Some(number) = rest.get(1..=digits).and_then(|text| text.parse().ok()) else { break };
        numbers.push(number);
        rest = &rest[digits + 1..];
    }
    numbers
}

/// Builds the `PARA` payload for scanning `setup` at `dpi`.
fn build_parameters(setup: PageSetup, dpi: u32, caps: &FlatbedCaps) -> Result<String, EpsonError> {
    let color = if setup.color == ColorMode::Color { "C024" } else { "M008" };
    if !caps.jpeg || !caps.colors.iter().any(|c| c == color) {
        return Err(EpsonError::Unavailable(format!("scanner does not offer {color} JPEG")));
    }
    let (max_w, max_h) = caps.area.map_or((u32::MAX, u32::MAX), |(w, h)| (w.saturating_mul(10), h.saturating_mul(10)));
    let lines = setup.lines_per_inch(dpi);
    let pixels = |mils: u32, per_inch: u32| u64::from(mils) * u64::from(per_inch) / 1000;
    let width = pixels(setup.region_mils.0.min(max_w), dpi) / 8 * 8;
    let height = pixels(setup.region_mils.1.min(max_h), lines);
    if width == 0 || height == 0 {
        return Err(EpsonError::Unavailable("scan area is empty".into()));
    }
    Ok(format!("#FB #COL{color}#FMTJPG #JPGd090#RSMi{dpi:07}#RSSi{lines:07}#GMMUG10#CMXUNIT#BSZi0065536#ACQi0000000i0000000i{width:07}i{height:07}"))
}

/// An open, locked connection to the scan service. Dropping it releases the scanner.
#[derive(Debug)]
pub(crate) struct EpsonSession {
    stream: TcpStream,
    caps: FlatbedCaps,
}

impl EpsonSession {
    pub(crate) fn open(host: &str, port: u16, cancel: &AtomicBool) -> Result<Self, EpsonError> {
        let deadline = Instant::now() + RECONNECT_TIMEOUT;
        loop {
            let mut session = Self::connect(host, port)?;
            match session.handshake(cancel) {
                Err(ScanError::Io(_)) if Instant::now() < deadline => pause(RECONNECT_DELAY, cancel)?,
                Err(err) => return Err(err.into()),
                Ok(()) => return Ok(session),
            }
        }
    }

    fn connect(host: &str, port: u16) -> Result<Self, EpsonError> {
        let unavailable = |err: std::io::Error| EpsonError::Unavailable(format!("{host}:{port}: {err}"));
        let stream = (host, port)
            .to_socket_addrs()
            .map_err(unavailable)?
            .find_map(|addr| TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).ok())
            .ok_or_else(|| EpsonError::Unavailable(format!("no Epson scan service at {host}:{port}")))?;
        stream.set_nodelay(true).map_err(unavailable)?;
        stream.set_read_timeout(Some(READ_POLL_SLICE)).map_err(unavailable)?;
        stream.set_write_timeout(Some(REPLY_TIMEOUT)).map_err(unavailable)?;
        Ok(Self { stream, caps: FlatbedCaps::default() })
    }

    fn handshake(&mut self, cancel: &AtomicBool) -> Result<(), ScanError> {
        self.read_packet(cancel)?; // greeting
        self.send_packet(LOCK, &LOCK_PAYLOAD)?;
        if self.read_packet(cancel)?.first() != Some(&ACK) {
            return Err(ScanError::Backend("scanner is in use by another device".into()));
        }
        self.send_pass_through(ENTER_EXTENDED_MODE, 1)?;
        if self.read_packet(cancel)?.first() != Some(&ACK) {
            return Err(ScanError::Backend("scanner refused ESC/I-2 commands".into()));
        }
        let (_, info) = self.command("INFO", cancel)?;
        let (_, capabilities) = self.command("CAPA", cancel)?;
        self.caps = FlatbedCaps::parse(&info, &capabilities);
        Ok(())
    }

    /// Scans one flatbed page, waiting first until the scanner is ready.
    pub(crate) fn scan_page(&mut self, setup: PageSetup, cancel: &AtomicBool, on_stage: &dyn Fn(Stage)) -> Result<EpsonPage, EpsonError> {
        let dpi = self.prepare(setup, READY_TIMEOUT, cancel, on_stage)?;
        let (reply, _) = self.command("TRDT", cancel)?;
        if let Some(problem) = reply.value("err") {
            return Err(EpsonError::Unavailable(format!("scanner did not start ({problem})")));
        }
        match self.receive_image(cancel, on_stage) {
            Ok(jpeg) => Ok(EpsonPage { jpeg, dpi, lines_per_inch: setup.lines_per_inch(dpi) }),
            Err(err) => {
                let _ = self.command("CAN ", &AtomicBool::new(false));
                Err(err)
            }
        }
    }

    /// Sends the scan settings until the scanner takes them and is ready, and returns the resolution it took.
    /// A scan command sent to a scanner that is not ready is dropped without an error.
    fn prepare(&mut self, setup: PageSetup, timeout: Duration, cancel: &AtomicBool, on_stage: &dyn Fn(Stage)) -> Result<u32, EpsonError> {
        let deadline = Instant::now() + timeout;
        let mut waiting = false;
        loop {
            let (reply, dpi) = self.set_parameters(setup, cancel)?;
            let Some(reason) = reply.value("nrd") else { return Ok(dpi) };
            if Instant::now() >= deadline {
                return Err(EpsonError::Unavailable(format!("scanner is not ready ({reason})")));
            }
            if !waiting {
                on_stage(Stage::WaitingForScanner);
                waiting = true;
            }
            pause(READY_POLL_DELAY, cancel)?;
        }
    }

    fn set_parameters(&mut self, setup: PageSetup, cancel: &AtomicBool) -> Result<(Reply, u32), EpsonError> {
        for dpi in self.caps.dpis_to_try(setup.dpi) {
            let parameters = build_parameters(setup, dpi, &self.caps)?;
            let reply = self.command_with_payload("PARA", parameters.as_bytes(), cancel)?;
            if reply.value("par") == Some("OK") {
                return Ok((reply, dpi));
            }
        }
        Err(EpsonError::Unavailable("scanner rejected the scan settings".into()))
    }

    fn receive_image(&mut self, cancel: &AtomicBool, on_stage: &dyn Fn(Stage)) -> Result<Vec<u8>, EpsonError> {
        let mut image = Vec::new();
        let mut deadline = Instant::now() + FIRST_DATA_TIMEOUT;
        loop {
            let started = !image.is_empty();
            let fail = |err: ScanError| match err {
                ScanError::Cancelled => EpsonError::Cancelled,
                other if started => EpsonError::Interrupted(other),
                other => EpsonError::Unavailable(other.to_string()),
            };
            if cancel.load(Ordering::Acquire) {
                return Err(EpsonError::Cancelled);
            }
            let (reply, data) = self.command("IMG ", cancel).map_err(fail)?;
            if let Some(problem) = reply.value("err") {
                return Err(fail(ScanError::Backend(format!("scanner stopped the page ({problem})"))));
            }
            if reply.value("atn").is_some() {
                return Err(fail(ScanError::Backend("scan was stopped on the printer".into())));
            }
            if !data.is_empty() {
                if !started {
                    on_stage(Stage::Scanning);
                }
                if image.len() + data.len() > MAX_PAGE_BYTES {
                    return Err(fail(ScanError::Protocol("scanned page is too large".into())));
                }
                image.extend_from_slice(&data);
                deadline = Instant::now() + STALL_TIMEOUT;
            }
            if reply.value("pen").is_some() {
                return if image.is_empty() { Err(fail(ScanError::EmptyPages)) } else { Ok(image) };
            }
            if data.is_empty() {
                if Instant::now() >= deadline {
                    return Err(fail(ScanError::Io("scanner sent no image data".into())));
                }
                std::thread::sleep(IMAGE_POLL_DELAY);
            }
        }
    }

    fn command(&mut self, name: &str, cancel: &AtomicBool) -> Result<(Reply, Vec<u8>), ScanError> {
        self.send_pass_through(format!("{name}x0000000").as_bytes(), REPLY_LEN)?;
        let reply = Reply::parse(&self.read_packet(cancel)?)?;
        let mut data = Vec::with_capacity(reply.data_len);
        while data.len() < reply.data_len {
            self.send_pass_through(&[], reply.data_len - data.len())?;
            let block = self.read_packet(cancel)?;
            if block.is_empty() || data.len() + block.len() > reply.data_len {
                return Err(ScanError::Protocol("Epson scanner sent a data block of the wrong size".into()));
            }
            data.extend_from_slice(&block);
        }
        Ok((reply, data))
    }

    fn command_with_payload(&mut self, name: &str, payload: &[u8], cancel: &AtomicBool) -> Result<Reply, ScanError> {
        self.send_pass_through(format!("{name}x{:07X}", payload.len()).as_bytes(), 0)?;
        self.send_pass_through(payload, REPLY_LEN)?;
        // The scanner acknowledges the header with an empty packet before it answers the payload.
        let mut raw = self.read_packet(cancel)?;
        if raw.is_empty() {
            raw = self.read_packet(cancel)?;
        }
        Reply::parse(&raw)
    }

    /// Sends scanner data, stating how many bytes the scanner should answer with.
    fn send_pass_through(&mut self, data: &[u8], reply_len: usize) -> Result<(), ScanError> {
        let mut body = Vec::with_capacity(8 + data.len());
        body.extend_from_slice(&be_len(data.len())?);
        body.extend_from_slice(&be_len(reply_len)?);
        body.extend_from_slice(data);
        self.send_packet(PASS_THROUGH, &body)
    }

    fn send_packet(&mut self, kind: u16, body: &[u8]) -> Result<(), ScanError> {
        let mut packet = Vec::with_capacity(PACKET_HEADER_LEN + body.len());
        packet.extend_from_slice(b"IS");
        packet.extend_from_slice(&kind.to_be_bytes());
        packet.extend_from_slice(&[0, PACKET_HEADER_LEN as u8]);
        packet.extend_from_slice(&be_len(body.len())?);
        packet.extend_from_slice(&[0, 0]);
        packet.extend_from_slice(body);
        self.stream.write_all(&packet).map_err(|e| ScanError::Io(format!("sending to Epson scanner: {e}")))
    }

    fn read_packet(&mut self, cancel: &AtomicBool) -> Result<Vec<u8>, ScanError> {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        let mut header = [0u8; PACKET_HEADER_LEN];
        self.read_exact_until(&mut header, deadline, cancel)?;
        let body_len = u32::from_be_bytes([header[6], header[7], header[8], header[9]]) as usize;
        if !header.starts_with(b"IS") || usize::from(header[5]) != PACKET_HEADER_LEN || body_len > MAX_REPLY_DATA {
            return Err(ScanError::Protocol("Epson scanner sent an unknown packet".into()));
        }
        let mut body = vec![0u8; body_len];
        self.read_exact_until(&mut body, deadline, cancel)?;
        Ok(body)
    }

    fn read_exact_until(&mut self, mut buf: &mut [u8], mut deadline: Instant, cancel: &AtomicBool) -> Result<(), ScanError> {
        let mut cancelled = false;
        while !buf.is_empty() {
            if !cancelled && cancel.load(Ordering::Acquire) {
                cancelled = true;
                deadline = deadline.min(Instant::now() + CANCEL_GRACE);
            }
            if Instant::now() >= deadline {
                return Err(if cancelled { ScanError::Cancelled } else { ScanError::Io("Epson scanner did not answer in time".into()) });
            }
            match self.stream.read(buf) {
                Ok(0) => return Err(ScanError::Io("Epson scanner closed the connection".into())),
                Ok(n) => buf = &mut buf[n..],
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => return Err(ScanError::Io(format!("reading from Epson scanner: {e}"))),
            }
        }
        Ok(())
    }
}

impl Drop for EpsonSession {
    fn drop(&mut self) {
        // Closing with an unread reply resets the connection, and the scanner could then miss the unlock.
        let closing = AtomicBool::new(true);
        let _ = self.send_pass_through(b"FIN x0000000", REPLY_LEN).and_then(|()| self.read_packet(&closing));
        let _ = self.send_packet(UNLOCK, &[]).and_then(|()| self.read_packet(&closing));
    }
}

fn pause(duration: Duration, cancel: &AtomicBool) -> Result<(), EpsonError> {
    if crate::escl::native::sleep_unless_cancelled(duration, cancel) { Ok(()) } else { Err(EpsonError::Cancelled) }
}

/// Resamples the rows of an 8-bit image to `height` with a Catmull-Rom filter, for pages scanned with
/// fewer lines down than dots across.
pub(crate) fn stretch_rows(image: &Image, height: u32) -> Result<Image, ScanError> {
    let bad = || ScanError::Image("scanned page has an unexpected pixel layout".into());
    let samples = image.as_u8().ok_or_else(bad)?;
    let source_rows = image.height() as usize;
    let stride = samples.len().checked_div(source_rows).filter(|&stride| stride > 0).ok_or_else(bad)?;
    let row = |index: isize| {
        let start = index.clamp(0, source_rows as isize - 1) as usize * stride;
        samples.get(start..start + stride).ok_or_else(bad)
    };
    let step = f64::from(image.height()) / f64::from(height);
    let mut out = Vec::with_capacity(stride * height as usize);
    for y in 0..height {
        let position = (f64::from(y) + 0.5) * step - 0.5;
        let base = position.floor();
        let t = position - base;
        let weights =
            [((2.0 - t) * t - 1.0) * t / 2.0, ((3.0 * t - 5.0) * t * t + 2.0) / 2.0, ((4.0 - 3.0 * t) * t + 1.0) * t / 2.0, (t - 1.0) * t * t / 2.0]
                .map(|weight| (weight * 4096.0).round() as i32);
        let first = base as isize - 1;
        let (a, b, c, d) = (row(first)?, row(first + 1)?, row(first + 2)?, row(first + 3)?);
        out.extend(a.iter().zip(b).zip(c).zip(d).map(|(((&a, &b), &c), &d)| {
            let sum = weights[0] * i32::from(a) + weights[1] * i32::from(b) + weights[2] * i32::from(c) + weights[3] * i32::from(d);
            ((sum + 2048) >> 12).clamp(0, 255) as u8
        }));
    }
    let mut stretched = Image::from_u8(image.width(), height, image.layout(), out).map_err(|e| ScanError::Image(e.to_string()))?;
    stretched.meta = image.meta.clone();
    Ok(stretched)
}

fn be_len(len: usize) -> Result<[u8; 4], ScanError> {
    u32::try_from(len).map(u32::to_be_bytes).map_err(|_| ScanError::InvalidInput("scanner command is too long".into()))
}

/// A loopback ESC/I-2 scanner that answers one connection at a time, for tests of this module and the WSD backend.
#[cfg(test)]
pub(crate) mod fake {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    const INFO: &[u8] = b"#FB AREAd850i0001170#FB RESOi0001200#PRDh010PID 118A        ";
    const CAPA: &[u8] = b"#FB RSMSLISTd075d150d300d600i0001200#COLLISTC024M008#FMTLISTRAW JPG #JPGRANGd001d100\
        #RSMLISTd075d150d300d600i0001200#RSSLISTd075d150d300d400d600i0001200i0002400";

    pub(crate) struct FakeScanner {
        pub(crate) port: u16,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl FakeScanner {
        /// Serves `page` for every scan and reports itself busy for the first `busy_replies` settings requests.
        /// It accepts any resolution except 200 dpi, and hangs up on the first connection like a scanner that is
        /// still closing its previous session.
        pub(crate) fn start(page: Vec<u8>, mut busy_replies: usize) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let log = Arc::new(Mutex::new(Vec::new()));
            let server_log = Arc::clone(&log);
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten().skip(1) {
                    let _ = serve(stream, &page, &mut busy_replies, &server_log);
                }
            });
            Self { port, log }
        }

        /// Commands received so far, with the payload of `PARA`.
        pub(crate) fn commands(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    fn serve(mut stream: TcpStream, page: &[u8], busy_replies: &mut usize, log: &Mutex<Vec<String>>) -> std::io::Result<()> {
        let mut blocks: Vec<&[u8]> = Vec::new();
        let mut pending: &[u8] = b"";
        // The real scanner sets flag bits next to the header length in its greeting.
        stream.write_all(b"IS\x80\x00\x30\x0c\x00\x00\x00\x05\x00\x00\x01\x04\x00\x00\x00")?;
        loop {
            let mut header = [0u8; 12];
            stream.read_exact(&mut header)?;
            let mut body = vec![0u8; u32::from_be_bytes([header[6], header[7], header[8], header[9]]) as usize];
            stream.read_exact(&mut body)?;
            match header[3] {
                0x00 if header[2] == 0x21 => {
                    answer(&mut stream, b"\x06")?;
                    continue;
                }
                0x01 => {
                    log.lock().unwrap().push("unlock".into());
                    return answer(&mut stream, b"");
                }
                _ => {}
            }
            let reply_len = u32::from_be_bytes([body[4], body[5], body[6], body[7]]) as usize;
            let sent = String::from_utf8_lossy(&body[8..]).into_owned();
            if sent == "\x1cX" {
                answer(&mut stream, b"\x06")?;
            } else if sent.is_empty() {
                // Hand data over in two parts, as the scanner does over a slow link.
                let part = reply_len.min(pending.len()).div_ceil(2);
                let (now, later) = pending.split_at(part);
                pending = later;
                answer(&mut stream, now)?;
            } else if sent.starts_with('#') {
                log.lock().unwrap().push(format!("PARA {sent}"));
                let flags = match (*busy_replies, sent.contains("#RSMi0000200")) {
                    (_, true) => "#parFAIL",
                    (0, _) => "#parOK  ",
                    _ => {
                        *busy_replies -= 1;
                        "#nrdBUSY#parOK  "
                    }
                };
                answer(&mut stream, &reply("PARA", 0, flags))?;
            } else if sent.starts_with("PARA") {
                answer(&mut stream, b"")?;
            } else {
                let name = sent[..4].to_owned();
                log.lock().unwrap().push(name.clone());
                let (data, fields): (&[u8], &str) = match name.as_str() {
                    "INFO" => (INFO, ""),
                    "CAPA" => (CAPA, ""),
                    "TRDT" => {
                        blocks = page.chunks(page.len().div_ceil(3)).rev().collect();
                        blocks.push(b"");
                        (b"", "")
                    }
                    "IMG " => match blocks.pop() {
                        Some([]) => (b"", "#nrdBUSY"),
                        Some(block) => (block, "#typIMGA"),
                        None => (b"", "#peni0000016i0000024#typIMGA"),
                    },
                    _ => (b"", ""),
                };
                pending = data;
                answer(&mut stream, &reply(&name, data.len(), fields))?;
            }
        }
    }

    fn reply(name: &str, data_len: usize, fields: &str) -> Vec<u8> {
        let mut block = format!("{name}x{data_len:07X}{fields}").into_bytes();
        while block.len() < super::REPLY_LEN {
            block.extend_from_slice(b"#---");
        }
        block.truncate(super::REPLY_LEN);
        block
    }

    fn answer(stream: &mut TcpStream, body: &[u8]) -> std::io::Result<()> {
        let mut packet = b"IS\xa0\x00\x00\x0c".to_vec();
        packet.extend_from_slice(&(body.len() as u32).to_be_bytes());
        packet.extend_from_slice(&[0, 0]);
        packet.extend_from_slice(body);
        stream.write_all(&packet)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::fake::FakeScanner;
    use super::*;

    const A4_COLOR_150: PageSetup = PageSetup { color: ColorMode::Color, dpi: 150, region_mils: (8268, 11693), fast: false };

    #[test]
    fn scans_a_jpeg_page_and_releases_the_scanner() {
        let jpeg: Vec<u8> = (0..=255).cycle().take(1000).collect();
        let scanner = FakeScanner::start(jpeg.clone(), 0);
        let idle = AtomicBool::new(false);
        let stages = RefCell::new(Vec::new());

        let mut session = EpsonSession::open("127.0.0.1", scanner.port, &idle).unwrap();
        let page = session.scan_page(A4_COLOR_150, &idle, &|stage| stages.borrow_mut().push(stage)).unwrap();
        assert_eq!(page, EpsonPage { jpeg, dpi: 150, lines_per_inch: 150 });
        assert_eq!(stages.into_inner(), [Stage::Scanning]);

        drop(session);
        // The fake serves a second connection only after the first one was released.
        let _ = EpsonSession::open("127.0.0.1", scanner.port, &idle).unwrap();
        let commands = scanner.commands();
        // 8.268 in at 150 dpi is 1240 px, 11.693 in is 1753 px.
        assert!(commands[2].contains("#COLC024#FMTJPG #JPGd090#RSMi0000150#RSSi0000150"), "{commands:?}");
        assert!(commands[2].ends_with("#ACQi0000000i0000000i0001240i0001753"), "{commands:?}");
        assert!(commands.windows(2).any(|pair| pair == ["FIN ", "unlock"]), "{commands:?}");
    }

    #[test]
    fn waits_until_a_busy_scanner_is_ready_before_scanning() {
        let scanner = FakeScanner::start(vec![7; 10], 2);
        let idle = AtomicBool::new(false);
        let stages = RefCell::new(Vec::new());
        let mut session = EpsonSession::open("127.0.0.1", scanner.port, &idle).unwrap();
        session.scan_page(A4_COLOR_150, &idle, &|stage| stages.borrow_mut().push(stage)).unwrap();
        assert_eq!(stages.into_inner(), [Stage::WaitingForScanner, Stage::Scanning]);
        let commands = scanner.commands();
        let settings_sent = commands.iter().take_while(|command| *command != "TRDT").filter(|command| command.starts_with("PARA")).count();
        assert_eq!(settings_sent, 3, "{commands:?}");
    }

    #[test]
    fn a_scanner_that_stays_busy_is_unavailable_and_never_told_to_scan() {
        let scanner = FakeScanner::start(vec![7; 10], usize::MAX);
        let idle = AtomicBool::new(false);
        let mut session = EpsonSession::open("127.0.0.1", scanner.port, &idle).unwrap();
        let err = session.prepare(A4_COLOR_150, Duration::ZERO, &idle, &|_| {}).unwrap_err();
        assert!(matches!(&err, EpsonError::Unavailable(reason) if reason.contains("BUSY")), "{err:?}");
        assert!(!scanner.commands().iter().any(|command| command == "TRDT"));
    }

    #[test]
    fn cancelling_a_started_page_tells_the_scanner_to_stop() {
        let scanner = FakeScanner::start(vec![7; 300], 0);
        let cancel = AtomicBool::new(false);
        let mut session = EpsonSession::open("127.0.0.1", scanner.port, &cancel).unwrap();
        let err = session.scan_page(A4_COLOR_150, &cancel, &|_| cancel.store(true, Ordering::Release)).unwrap_err();
        assert_eq!(err, EpsonError::Cancelled);
        assert_eq!(scanner.commands().last().map(String::as_str), Some("CAN "));
    }

    #[test]
    fn a_resolution_the_scanner_rejects_becomes_the_nearest_listed_one() {
        let scanner = FakeScanner::start(vec![7; 10], 0);
        let idle = AtomicBool::new(false);
        let mut session = EpsonSession::open("127.0.0.1", scanner.port, &idle).unwrap();
        let page = session.scan_page(PageSetup { dpi: 200, ..A4_COLOR_150 }, &idle, &|_| {}).unwrap();
        assert_eq!(page.dpi, 150);
        assert!(scanner.commands().iter().any(|command| command.contains("#RSMi0000200#RSSi0000200")));
    }

    #[test]
    fn asks_for_the_requested_resolution_first_and_rejects_modes_without_jpeg() {
        let caps = FlatbedCaps { dpis: vec![75, 150, 300, 600, 1200], colors: vec!["C024".into()], jpeg: true, area: Some((850, 1170)) };
        assert_eq!([caps.dpis_to_try(100), caps.dpis_to_try(300), caps.dpis_to_try(9600)], [vec![100, 75], vec![300], vec![1200]]);
        assert!(FlatbedCaps::default().dpis_to_try(300).is_empty());
        let gray = PageSetup { color: ColorMode::Grayscale, ..A4_COLOR_150 };
        assert!(matches!(build_parameters(gray, 150, &caps), Err(EpsonError::Unavailable(_))));
    }

    #[test]
    fn fast_pages_keep_the_dots_across_and_at_least_200_lines_down() {
        let fast = PageSetup { dpi: 300, fast: true, ..A4_COLOR_150 };
        assert_eq!([100, 200, 300, 600].map(|dpi| fast.lines_per_inch(dpi)), [100, 200, 200, 300]);

        let caps = FlatbedCaps { colors: vec!["C024".into()], jpeg: true, ..Default::default() };
        let parameters = build_parameters(fast, 300, &caps).unwrap();
        assert!(parameters.contains("#RSMi0000300#RSSi0000200"), "{parameters}");
        assert!(parameters.ends_with("#ACQi0000000i0000000i0002480i0002338"), "{parameters}");
    }

    #[test]
    fn stretching_keeps_flat_areas_and_puts_edges_where_they_were() {
        // Two pixels per row; the left one steps from black to white halfway down, the right one is constant.
        let rows = (0..10).flat_map(|y| [if y < 5 { 0 } else { 255 }, 90]).collect();
        let image = Image::from_u8(2, 10, craft_image_codecs::ChannelLayout::Gray, rows).unwrap();
        let stretched = stretch_rows(&image, 20).unwrap();
        assert_eq!((stretched.width(), stretched.height()), (2, 20));
        let (left, right): (Vec<u8>, Vec<u8>) = stretched.as_u8().unwrap().as_chunks::<2>().0.iter().map(|px| (px[0], px[1])).unzip();
        assert!(right.iter().all(|&value| value == 90), "{right:?}");
        assert!(left[..9].iter().all(|&value| value < 30) && left[11..].iter().all(|&value| value > 225), "{left:?}");
        assert!(left[9] < 128 && left[10] > 127, "{left:?}");
    }

    #[test]
    fn malformed_replies_are_errors() {
        for raw in [&b""[..], b"IMG x00000", b"IMG xZZZZZZZ#---", b"IMG xFFFFFFF#---", b"IMG y0000000#---"] {
            assert!(Reply::parse(raw).is_err(), "{raw:?}");
        }
    }
}
