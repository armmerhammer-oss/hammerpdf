use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use crate::protocol::{HelperColorMode, HelperDevice, HelperEvent, HelperPaperSize, HelperScanSource};

// TWAIN Data Groups (DG_*)
pub const DG_CONTROL: u32 = 0x0001;
pub const DG_IMAGE: u32 = 0x0002;

// TWAIN Data Argument Types (DAT_*)
pub const DAT_CAPABILITY: u16 = 0x0001;
pub const DAT_EVENT: u16 = 0x0002;
pub const DAT_IDENTITY: u16 = 0x0003;
pub const DAT_PARENT: u16 = 0x0004;
pub const DAT_PENDINGXFERS: u16 = 0x0005;
pub const DAT_STATUS: u16 = 0x0008;
pub const DAT_USERINTERFACE: u16 = 0x0009;
pub const DAT_IMAGEINFO: u16 = 0x0101;
pub const DAT_IMAGENATIVEXFER: u16 = 0x0104;

// TWAIN Messages (MSG_*)
pub const MSG_NULL: u16 = 0x0000;
pub const MSG_GETCURRENT: u16 = 0x0002;
pub const MSG_GETFIRST: u16 = 0x0004;
pub const MSG_GETNEXT: u16 = 0x0005;
pub const MSG_SET: u16 = 0x0006;
pub const MSG_RESET: u16 = 0x0007;
pub const MSG_XFERREADY: u16 = 0x0101;
pub const MSG_CLOSEDSREQ: u16 = 0x0102;
pub const MSG_CLOSEDSOK: u16 = 0x0103;
pub const MSG_OPENDSM: u16 = 0x0301;
pub const MSG_CLOSEDSM: u16 = 0x0302;
pub const MSG_OPENDS: u16 = 0x0401;
pub const MSG_CLOSEDS: u16 = 0x0402;
pub const MSG_DISABLEDS: u16 = 0x0501;
pub const MSG_ENABLEDS: u16 = 0x0502;
pub const MSG_PROCESSEVENT: u16 = 0x0601;
pub const MSG_ENDXFER: u16 = 0x0701;
pub const MSG_GET: u16 = 0x0001;

// TWAIN Return Codes (TWRC_*)
pub const TWRC_SUCCESS: u16 = 0;
pub const TWRC_FAILURE: u16 = 1;
pub const TWRC_CHECKSTATUS: u16 = 2;
pub const TWRC_CANCEL: u16 = 3;
pub const TWRC_DSEVENT: u16 = 4;
pub const TWRC_XFERDONE: u16 = 6;
pub const TWRC_ENDOFLIST: u16 = 7;

// TWAIN Condition Codes (TWCC_*)
pub const TWCC_NODS: u16 = 3;

// Container Types (TWON_*)
pub const TWON_ENUMERATION: u16 = 4;
pub const TWON_ONEVALUE: u16 = 5;
pub const TWON_RANGE: u16 = 6;
pub const TWON_DONTCARE16: u16 = 0xFFFF;

// Item Types (TWTY_*)
pub const TWTY_INT16: u16 = 0x0001;
pub const TWTY_UINT16: u16 = 0x0004;
pub const TWTY_BOOL: u16 = 0x0006;
pub const TWTY_FIX32: u16 = 0x0007;

// Capabilities (CAP_* / ICAP_*)
pub const CAP_XFERCOUNT: u16 = 0x0001;
pub const CAP_FEEDERENABLED: u16 = 0x1002;
pub const CAP_AUTOFEED: u16 = 0x1007;
pub const CAP_INDICATORS: u16 = 0x100B;
pub const CAP_DUPLEXENABLED: u16 = 0x1013;

pub const ICAP_PIXELTYPE: u16 = 0x0101;
pub const ICAP_UNITS: u16 = 0x0102;
pub const ICAP_XFERMECH: u16 = 0x0103;
pub const ICAP_XRESOLUTION: u16 = 0x1118;
pub const ICAP_YRESOLUTION: u16 = 0x1119;
pub const ICAP_SUPPORTEDSIZES: u16 = 0x1122;

// Capability Values
pub const TWUN_INCHES: u32 = 0;
pub const TWSX_NATIVE: u32 = 0;
pub const TWPT_BW: u32 = 0;
pub const TWPT_GRAY: u32 = 1;
pub const TWPT_RGB: u32 = 2;
pub const TWSS_A4: u32 = 1;
pub const TWSS_USLETTER: u32 = 3;
pub const TWSS_USLEGAL: u32 = 4;

pub const TWLG_ENGLISH_USA: u16 = 13;
pub const TWCY_USA: u16 = 1;

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy, Default)]
pub struct TwFix32 {
    pub whole: i16,
    pub frac: u16,
}

impl TwFix32 {
    pub fn from_f64(value: f64) -> Self {
        let clamped = if value.is_finite() { value.clamp(-32768.0, 32767.99) } else { 300.0 };
        let whole_f = clamped.trunc();
        let mut whole = whole_f as i16;
        let frac_raw = ((clamped - whole_f).abs() * 65536.0).round() as u32;
        let frac = if frac_raw >= 65536 {
            whole = whole.saturating_add(1);
            0
        } else {
            frac_raw as u16
        };
        Self { whole, frac }
    }

    pub fn to_u32_item(self) -> u32 {
        u32::from(self.whole as u16) | (u32::from(self.frac) << 16)
    }

    pub fn from_u32_item(item: u32) -> Self {
        Self { whole: (item & 0xFFFF) as i16, frac: ((item >> 16) & 0xFFFF) as u16 }
    }

    pub fn to_f64(self) -> f64 {
        f64::from(self.whole) + f64::from(self.frac) / 65536.0
    }
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy)]
pub struct TwVersion {
    pub major_num: u16,
    pub minor_num: u16,
    pub language: u16,
    pub country: u16,
    pub info: [u8; 34],
}

impl Default for TwVersion {
    fn default() -> Self {
        Self { major_num: 0, minor_num: 0, language: 0, country: 0, info: [0; 34] }
    }
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy)]
pub struct TwIdentity {
    pub id: u32,
    pub version: TwVersion,
    pub protocol_major: u16,
    pub protocol_minor: u16,
    pub supported_groups: u32,
    pub manufacturer: [u8; 34],
    pub product_family: [u8; 34],
    pub product_name: [u8; 34],
}

impl Default for TwIdentity {
    fn default() -> Self {
        Self {
            id: 0,
            version: TwVersion::default(),
            protocol_major: 0,
            protocol_minor: 0,
            supported_groups: 0,
            manufacturer: [0; 34],
            product_family: [0; 34],
            product_name: [0; 34],
        }
    }
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy, Default)]
pub struct TwStatus {
    pub condition_code: u16,
    pub reserved: u16,
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy)]
pub struct TwCapability {
    pub cap: u16,
    pub con_type: u16,
    pub h_container: *mut c_void,
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy)]
pub struct TwOneValue {
    pub item_type: u16,
    pub item: u32,
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy)]
pub struct TwRange {
    pub item_type: u16,
    pub min_value: u32,
    pub max_value: u32,
    pub step_size: u32,
    pub default_value: u32,
    pub current_value: u32,
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy)]
pub struct TwEnumerationHeader {
    pub item_type: u16,
    pub num_items: u32,
    pub current_index: u32,
    pub default_index: u32,
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy)]
pub struct TwUserInterface {
    pub show_ui: u16,
    pub modal_ui: u16,
    pub h_parent: *mut c_void,
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy)]
pub struct TwEvent {
    pub p_event: *mut c_void,
    pub tw_message: u16,
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy, Default)]
pub struct TwPendingXfers {
    pub count: u16,
    pub eoj: u32,
}

#[repr(C, packed(2))]
#[derive(Debug, Clone, Copy, Default)]
pub struct TwImageInfo {
    pub x_resolution: TwFix32,
    pub y_resolution: TwFix32,
    pub image_width: i32,
    pub image_length: i32,
    pub samples_per_pixel: i16,
    pub bits_per_sample: [i16; 8],
    pub bits_per_pixel: i16,
    pub planar: u16,
    pub pixel_type: i16,
    pub compression: u16,
}

/// Parameters for a single TWAIN scan session.
pub struct TwainScanParams {
    pub source_name: String,
    pub dpi: u32,
    pub color: HelperColorMode,
    pub paper: HelperPaperSize,
    pub source: HelperScanSource,
    pub show_vendor_ui: bool,
    pub out_dir: String,
}

/// Terminal state of a TWAIN scan session.
pub enum ScanOutcome {
    Done(usize),
    Cancelled,
}

/// Shared cancellation flag + active message HWND woken on `{"cmd":"cancel"}`.
#[derive(Default)]
pub struct CancelSignal {
    cancelled: AtomicBool,
    hwnd: AtomicIsize,
}

impl CancelSignal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn trigger_cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        #[cfg(windows)]
        {
            let raw = self.hwnd.load(Ordering::Acquire);
            if raw != 0 {
                win::post_cancel_message(raw);
            }
        }
    }

    #[cfg(windows)]
    fn set_hwnd(&self, raw: isize) {
        self.hwnd.store(raw, Ordering::Release);
    }
}

pub fn list_sources() -> Result<Vec<HelperDevice>, String> {
    #[cfg(windows)]
    {
        win::list_sources_win()
    }
    #[cfg(not(windows))]
    {
        Err("TWAIN-32 is only supported on Windows".into())
    }
}

pub fn scan_with_twain(params: &TwainScanParams, cancel: Arc<CancelSignal>, emit: &dyn Fn(&HelperEvent)) -> Result<ScanOutcome, String> {
    #[cfg(windows)]
    {
        win::scan_with_twain_win(params, cancel, emit)
    }
    #[cfg(not(windows))]
    {
        let _ = (params, cancel, emit);
        Err("TWAIN-32 is only supported on Windows".into())
    }
}

#[cfg(windows)]
fn handle_native_xfer_done<C, P, E, R>(ctx: &mut C, has_hdib: bool, process: P, end_xfer: E, reset_xfers: R) -> Result<bool, String>
where
    P: FnOnce() -> Result<(), String>,
    E: FnOnce(&mut C) -> bool,
    R: FnOnce(&mut C),
{
    if has_hdib && let Err(err) = process() {
        reset_xfers(ctx);
        return Err(err);
    }
    Ok(end_xfer(ctx))
}

#[cfg(windows)]
mod win {
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::{FreeLibrary, GlobalFree, HGLOBAL, HMODULE, HWND};
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostMessageW, RegisterClassExW, TranslateMessage,
        UnregisterClassW, WM_APP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    use super::{
        CAP_AUTOFEED, CAP_DUPLEXENABLED, CAP_FEEDERENABLED, CAP_INDICATORS, CAP_XFERCOUNT, CancelSignal, DAT_CAPABILITY, DAT_EVENT, DAT_IDENTITY,
        DAT_IMAGEINFO, DAT_IMAGENATIVEXFER, DAT_PARENT, DAT_PENDINGXFERS, DAT_STATUS, DAT_USERINTERFACE, DG_CONTROL, DG_IMAGE, ICAP_PIXELTYPE,
        ICAP_SUPPORTEDSIZES, ICAP_UNITS, ICAP_XFERMECH, ICAP_XRESOLUTION, ICAP_YRESOLUTION, MSG_CLOSEDS, MSG_CLOSEDSM, MSG_CLOSEDSOK, MSG_CLOSEDSREQ,
        MSG_DISABLEDS, MSG_ENABLEDS, MSG_ENDXFER, MSG_GET, MSG_GETCURRENT, MSG_GETFIRST, MSG_GETNEXT, MSG_NULL, MSG_OPENDS, MSG_OPENDSM,
        MSG_PROCESSEVENT, MSG_RESET, MSG_SET, MSG_XFERREADY, ScanOutcome, TWCC_NODS, TWCY_USA, TWLG_ENGLISH_USA, TWON_DONTCARE16, TWON_ENUMERATION,
        TWON_ONEVALUE, TWON_RANGE, TWPT_BW, TWPT_GRAY, TWPT_RGB, TWRC_CANCEL, TWRC_CHECKSTATUS, TWRC_DSEVENT, TWRC_ENDOFLIST, TWRC_FAILURE,
        TWRC_SUCCESS, TWRC_XFERDONE, TWSS_A4, TWSS_USLEGAL, TWSS_USLETTER, TWSX_NATIVE, TWTY_BOOL, TWTY_FIX32, TWTY_INT16, TWTY_UINT16, TWUN_INCHES,
        TwCapability, TwEnumerationHeader, TwEvent, TwFix32, TwIdentity, TwImageInfo, TwOneValue, TwPendingXfers, TwRange, TwStatus, TwUserInterface,
        TwVersion, TwainScanParams,
    };
    use crate::dib::dib_to_png_with_fallback;
    use crate::protocol::{HelperColorMode, HelperDevice, HelperEvent, HelperPaperSize, HelperScanSource};

    const WM_APP_CANCEL: u32 = WM_APP + 1;
    const MIN_DPI: u32 = 72;
    const MAX_DPI: u32 = 1200;
    const DEFAULT_DPI: u32 = 300;
    const MAX_DIB_HGLOBAL_BYTES: usize = 512 * 1024 * 1024;

    type DsmEntryFn =
        unsafe extern "system" fn(origin: *mut TwIdentity, dest: *mut TwIdentity, dg: u32, dat: u16, msg: u16, data: *mut c_void) -> u16;

    pub fn post_cancel_message(raw_hwnd: isize) {
        let hwnd = raw_hwnd as HWND;
        // SAFETY: `raw_hwnd` is registered by `MessageWindow` only while the window exists on
        // the message loop thread; `PostMessageW` is thread-safe and wakes `GetMessageW`.
        unsafe {
            let _ = PostMessageW(hwnd, WM_APP_CANCEL, 0, 0);
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn write_tw_str32(dst: &mut [u8; 34], text: &str) {
        dst.fill(0);
        let bytes = text.as_bytes();
        let len = bytes.len().min(32);
        dst[..len].copy_from_slice(&bytes[..len]);
    }

    fn read_tw_str32(buf: &[u8; 34]) -> String {
        let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let raw = &buf[..nul_pos];
        if raw.is_empty() {
            return String::new();
        }
        let Ok(raw_len) = i32::try_from(raw.len()) else {
            return String::from_utf8_lossy(raw).trim().to_owned();
        };
        // SAFETY: Querying required UTF-16 buffer length for valid `raw` slice under `CP_ACP`.
        let needed = unsafe { MultiByteToWideChar(CP_ACP, 0, raw.as_ptr(), raw_len, null_mut(), 0) };
        if needed > 0 {
            let mut wide = vec![0u16; needed as usize];
            // SAFETY: `wide` has length `needed` matching the prior `MultiByteToWideChar` query.
            let written = unsafe { MultiByteToWideChar(CP_ACP, 0, raw.as_ptr(), raw_len, wide.as_mut_ptr(), needed) };
            if written > 0 {
                return String::from_utf16_lossy(&wide[..written as usize]).trim().to_owned();
            }
        }
        String::from_utf8_lossy(raw).trim().to_owned()
    }

    fn default_app_identity() -> TwIdentity {
        let mut id = TwIdentity {
            id: 0,
            version: TwVersion { major_num: 0, minor_num: 23, language: TWLG_ENGLISH_USA, country: TWCY_USA, info: [0; 34] },
            protocol_major: 1,
            protocol_minor: 9,
            supported_groups: DG_CONTROL | DG_IMAGE,
            manufacturer: [0; 34],
            product_family: [0; 34],
            product_name: [0; 34],
        };
        write_tw_str32(&mut id.version.info, "HammerPDF 0.23");
        write_tw_str32(&mut id.manufacturer, "armmerhammer-oss");
        write_tw_str32(&mut id.product_family, "HammerPDF");
        write_tw_str32(&mut id.product_name, "HammerPDF TWAIN Helper");
        id
    }

    struct DsmLibrary {
        module: HMODULE,
        entry: DsmEntryFn,
    }

    impl DsmLibrary {
        fn load() -> Result<Self, String> {
            let mut win_dir = vec![0u16; 260];
            // SAFETY: `win_dir` is writable buffer of `win_dir.len()` UTF-16 elements.
            let len = unsafe { GetWindowsDirectoryW(win_dir.as_mut_ptr(), win_dir.len() as u32) };
            let module = if len > 0 && (len as usize) < win_dir.len() {
                let prefix = String::from_utf16_lossy(&win_dir[..len as usize]);
                let full_path = format!("{}\\twain_32.dll", prefix.trim_end_matches('\\'));
                let wide = to_wide_nul(&full_path);
                // SAFETY: `wide` is a NUL-terminated UTF-16 path string.
                unsafe { LoadLibraryW(wide.as_ptr()) }
            } else {
                null_mut()
            };

            let module = if !module.is_null() {
                module
            } else {
                let fallback = to_wide_nul("twain_32.dll");
                // SAFETY: `fallback` is a NUL-terminated UTF-16 module name.
                unsafe { LoadLibraryW(fallback.as_ptr()) }
            };
            if module.is_null() {
                return Err("failed to load 32-bit twain_32.dll".into());
            }

            // SAFETY: `module` is a valid loaded DLL handle and `"DSM_Entry\0"` is NUL-terminated.
            let proc_addr = unsafe { GetProcAddress(module, c"DSM_Entry".as_ptr().cast()) };
            let Some(func) = proc_addr else {
                // SAFETY: Freeing `module` before returning error so DLL handle never leaks.
                unsafe {
                    let _ = FreeLibrary(module);
                }
                return Err("twain_32.dll does not export DSM_Entry".into());
            };
            // SAFETY: `DSM_Entry` in Windows `twain_32.dll` uses the standard `PASCAL`/`__stdcall`
            // 6-argument TWAIN entry-point ABI matching `DsmEntryFn`.
            let entry: DsmEntryFn = unsafe { std::mem::transmute(func) };
            Ok(Self { module, entry })
        }

        fn call(&self, origin: &mut TwIdentity, dest: Option<&mut TwIdentity>, dg: u32, dat: u16, msg: u16, data: *mut c_void) -> u16 {
            let dest_ptr = dest.map_or(null_mut(), |d| d as *mut TwIdentity);
            // SAFETY: `self.entry` is the valid `DSM_Entry` function pointer from loaded `twain_32.dll`;
            // callers uphold TWAIN state ordering and pointer validity for `data`.
            unsafe { (self.entry)(origin as *mut TwIdentity, dest_ptr, dg, dat, msg, data) }
        }
    }

    impl Drop for DsmLibrary {
        fn drop(&mut self) {
            if !self.module.is_null() {
                // SAFETY: `self.module` was returned by `LoadLibraryW` and all DSM sessions are closed first.
                unsafe {
                    let _ = FreeLibrary(self.module);
                }
            }
        }
    }

    struct MessageWindow {
        hwnd: HWND,
        class_name: Vec<u16>,
        hinstance: HMODULE,
    }

    impl MessageWindow {
        fn create() -> Result<Self, String> {
            let class_name = to_wide_nul("HammerPdfTwain32MsgWin");
            let title = to_wide_nul("HammerPDF TWAIN Helper");
            // SAFETY: Passing null gets the current executable's `HMODULE`.
            let hinstance = unsafe { GetModuleHandleW(null()) };
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(DefWindowProcW),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: null_mut(),
                hCursor: null_mut(),
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: class_name.as_ptr(),
                hIconSm: null_mut(),
            };
            // SAFETY: `wc` has valid `cbSize`, valid `DefWindowProcW`, and NUL-terminated class name.
            let _atom = unsafe { RegisterClassExW(&wc) };
            // SAFETY: Creating a hidden zero-size tool window used purely as TWAIN `hParent` & event pump.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    hinstance,
                    null(),
                )
            };
            if hwnd.is_null() {
                // SAFETY: Cleaning up class registration on window creation failure.
                unsafe {
                    let _ = UnregisterClassW(class_name.as_ptr(), hinstance);
                }
                return Err("CreateWindowExW failed for TWAIN message window".into());
            }
            Ok(Self { hwnd, class_name, hinstance })
        }

        fn hwnd(&self) -> HWND {
            self.hwnd
        }
    }

    impl Drop for MessageWindow {
        fn drop(&mut self) {
            if !self.hwnd.is_null() {
                // SAFETY: `self.hwnd` was created by `CreateWindowExW` on this thread and DSM is closed.
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                    let _ = UnregisterClassW(self.class_name.as_ptr(), self.hinstance);
                }
            }
        }
    }

    struct GlobalHandleGuard(HGLOBAL);

    impl Drop for GlobalHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an unlocked Win32 global memory handle owned by this wrapper.
                unsafe {
                    let _ = GlobalFree(self.0);
                }
            }
        }
    }

    struct GlobalLockGuard {
        handle: HGLOBAL,
        ptr: *mut c_void,
    }

    impl GlobalLockGuard {
        fn lock(handle: HGLOBAL) -> Option<Self> {
            if handle.is_null() {
                return None;
            }
            // SAFETY: `handle` is a valid Win32 `HGLOBAL`; paired with `GlobalUnlock` in `Drop`.
            let ptr = unsafe { GlobalLock(handle) };
            if ptr.is_null() { None } else { Some(Self { handle, ptr }) }
        }

        fn as_ptr(&self) -> *const c_void {
            self.ptr
        }

        fn as_mut_ptr(&mut self) -> *mut c_void {
            self.ptr
        }
    }

    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            // SAFETY: Paired 1:1 with `GlobalLock(self.handle)` returning non-null.
            unsafe {
                let _ = GlobalUnlock(self.handle);
            }
        }
    }

    fn query_status(dsm: &DsmLibrary, app: &mut TwIdentity, dest: Option<&mut TwIdentity>) -> u16 {
        let mut status = TwStatus::default();
        let rc = dsm.call(app, dest, DG_CONTROL, DAT_STATUS, MSG_GET, (&raw mut status).cast());
        if rc == TWRC_SUCCESS { status.condition_code } else { 0 }
    }

    struct DsmSession<'a> {
        dsm: &'a DsmLibrary,
        app: TwIdentity,
        hwnd: HWND,
        open: bool,
    }

    impl<'a> DsmSession<'a> {
        fn open(dsm: &'a DsmLibrary, mut hwnd: HWND) -> Result<Self, String> {
            let mut app = default_app_identity();
            let rc = dsm.call(&mut app, None, DG_CONTROL, DAT_PARENT, MSG_OPENDSM, (&raw mut hwnd).cast());
            if rc != TWRC_SUCCESS {
                return Err(format!("TWAIN MSG_OPENDSM failed (rc={rc})"));
            }
            Ok(Self { dsm, app, hwnd, open: true })
        }

        fn enumerate_identities(&mut self) -> Result<Vec<TwIdentity>, String> {
            let mut list = Vec::new();
            let mut ds = TwIdentity::default();
            let mut rc = self.dsm.call(&mut self.app, None, DG_CONTROL, DAT_IDENTITY, MSG_GETFIRST, (&raw mut ds).cast());
            if rc == TWRC_FAILURE {
                let cc = query_status(self.dsm, &mut self.app, None);
                if cc == TWCC_NODS {
                    return Ok(list);
                }
                return Err(format!("TWAIN MSG_GETFIRST failed (rc={rc}, cc={cc})"));
            }
            while rc == TWRC_SUCCESS {
                list.push(ds);
                ds = TwIdentity::default();
                rc = self.dsm.call(&mut self.app, None, DG_CONTROL, DAT_IDENTITY, MSG_GETNEXT, (&raw mut ds).cast());
                if rc == TWRC_ENDOFLIST {
                    break;
                }
                if rc != TWRC_SUCCESS {
                    let cc = query_status(self.dsm, &mut self.app, None);
                    return Err(format!("TWAIN MSG_GETNEXT failed (rc={rc}, cc={cc})"));
                }
            }
            Ok(list)
        }
    }

    impl Drop for DsmSession<'_> {
        fn drop(&mut self) {
            if self.open {
                let mut hwnd = self.hwnd;
                let _ = self.dsm.call(&mut self.app, None, DG_CONTROL, DAT_PARENT, MSG_CLOSEDSM, (&raw mut hwnd).cast());
                self.open = false;
            }
        }
    }

    struct DsSession<'a, 'b> {
        dsm_sess: &'a mut DsmSession<'b>,
        ds: TwIdentity,
        open: bool,
    }

    impl<'a, 'b> DsSession<'a, 'b> {
        fn open(dsm_sess: &'a mut DsmSession<'b>, mut ds: TwIdentity) -> Result<Self, String> {
            let rc = dsm_sess.dsm.call(&mut dsm_sess.app, None, DG_CONTROL, DAT_IDENTITY, MSG_OPENDS, (&raw mut ds).cast());
            if rc != TWRC_SUCCESS {
                let cc = query_status(dsm_sess.dsm, &mut dsm_sess.app, None);
                return Err(format!("TWAIN MSG_OPENDS failed for '{}' (rc={rc}, cc={cc})", read_tw_str32(&ds.product_name)));
            }
            Ok(Self { dsm_sess, ds, open: true })
        }

        fn set_cap_onevalue(&mut self, cap: u16, item_type: u16, item: u32) -> Result<(), (u16, u16)> {
            // SAFETY: Allocating 6-byte moveable global memory for a single `TW_ONEVALUE`.
            let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, std::mem::size_of::<TwOneValue>()) };
            if hmem.is_null() {
                return Err((TWRC_FAILURE, 0));
            }
            let hguard = GlobalHandleGuard(hmem);
            {
                let Some(mut lock) = GlobalLockGuard::lock(hmem) else {
                    return Err((TWRC_FAILURE, 0));
                };
                // SAFETY: `hmem` was allocated for `size_of::<TwOneValue>()` bytes and is locked.
                unsafe {
                    std::ptr::write_unaligned(lock.as_mut_ptr().cast::<TwOneValue>(), TwOneValue { item_type, item });
                }
            }
            let mut tw_cap = TwCapability { cap, con_type: TWON_ONEVALUE, h_container: hguard.0 };
            let rc =
                self.dsm_sess.dsm.call(&mut self.dsm_sess.app, Some(&mut self.ds), DG_CONTROL, DAT_CAPABILITY, MSG_SET, (&raw mut tw_cap).cast());
            drop(hguard);
            if rc == TWRC_SUCCESS || rc == TWRC_CHECKSTATUS {
                Ok(())
            } else {
                let cc = query_status(self.dsm_sess.dsm, &mut self.dsm_sess.app, Some(&mut self.ds));
                Err((rc, cc))
            }
        }

        fn get_cap_current_u32(&mut self, cap: u16) -> Option<(u16, u32)> {
            let mut tw_cap = TwCapability { cap, con_type: TWON_DONTCARE16, h_container: null_mut() };
            let rc = self.dsm_sess.dsm.call(
                &mut self.dsm_sess.app,
                Some(&mut self.ds),
                DG_CONTROL,
                DAT_CAPABILITY,
                MSG_GETCURRENT,
                (&raw mut tw_cap).cast(),
            );
            let hguard = GlobalHandleGuard(tw_cap.h_container);
            if rc != TWRC_SUCCESS || hguard.0.is_null() {
                return None;
            }
            let lock = GlobalLockGuard::lock(hguard.0)?;
            // SAFETY: `hContainer` is locked and sized per Win32 TWAIN container layout.
            let size = unsafe { GlobalSize(hguard.0) };
            let con_type = tw_cap.con_type;
            match con_type {
                TWON_ONEVALUE if size >= std::mem::size_of::<TwOneValue>() => {
                    // SAFETY: Verified `size >= size_of::<TwOneValue>()` and locked pointer.
                    let one = unsafe { std::ptr::read_unaligned(lock.as_ptr().cast::<TwOneValue>()) };
                    Some((one.item_type, one.item))
                }
                TWON_RANGE if size >= std::mem::size_of::<TwRange>() => {
                    // SAFETY: Verified `size >= size_of::<TwRange>()` and locked pointer.
                    let range = unsafe { std::ptr::read_unaligned(lock.as_ptr().cast::<TwRange>()) };
                    Some((range.item_type, range.current_value))
                }
                TWON_ENUMERATION if size >= std::mem::size_of::<TwEnumerationHeader>() => {
                    // SAFETY: Verified header size; reading index and item bytes within `GlobalSize`.
                    let hdr = unsafe { std::ptr::read_unaligned(lock.as_ptr().cast::<TwEnumerationHeader>()) };
                    let elem_size = tw_item_size(hdr.item_type)?;
                    let idx = hdr.current_index as usize;
                    let off = std::mem::size_of::<TwEnumerationHeader>().checked_add(idx.checked_mul(elem_size)?)?;
                    if off.checked_add(elem_size)? > size || idx >= hdr.num_items as usize {
                        return None;
                    }
                    // SAFETY: Verified `off + elem_size <= size` within locked `HGLOBAL`.
                    let item_ptr = unsafe { lock.as_ptr().cast::<u8>().add(off) };
                    // SAFETY: `elem_size` bytes are valid at `item_ptr`.
                    let bytes = unsafe { std::slice::from_raw_parts(item_ptr, elem_size) };
                    let val = match elem_size {
                        1 => u32::from(bytes[0]),
                        2 => u32::from(u16::from_le_bytes([bytes[0], bytes[1]])),
                        4 => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                        _ => return None,
                    };
                    Some((hdr.item_type, val))
                }
                _ => None,
            }
        }
    }

    impl Drop for DsSession<'_, '_> {
        fn drop(&mut self) {
            if self.open {
                let mut ds = self.ds;
                let _ = self.dsm_sess.dsm.call(&mut self.dsm_sess.app, None, DG_CONTROL, DAT_IDENTITY, MSG_CLOSEDS, (&raw mut ds).cast());
                self.open = false;
            }
        }
    }

    struct EnabledDs<'a, 'b, 'c> {
        ds_sess: &'a mut DsSession<'b, 'c>,
        enabled: bool,
        ui: TwUserInterface,
    }

    impl<'a, 'b, 'c> EnabledDs<'a, 'b, 'c> {
        fn enable(ds_sess: &'a mut DsSession<'b, 'c>, show_ui: bool, hwnd: HWND) -> Result<Self, String> {
            let mut ui = TwUserInterface { show_ui: u16::from(show_ui), modal_ui: u16::from(show_ui), h_parent: hwnd };
            let rc = ds_sess.dsm_sess.dsm.call(
                &mut ds_sess.dsm_sess.app,
                Some(&mut ds_sess.ds),
                DG_CONTROL,
                DAT_USERINTERFACE,
                MSG_ENABLEDS,
                (&raw mut ui).cast(),
            );
            if rc == TWRC_CANCEL {
                return Err("CANCELLED".into());
            }
            if rc != TWRC_SUCCESS {
                let cc = query_status(ds_sess.dsm_sess.dsm, &mut ds_sess.dsm_sess.app, Some(&mut ds_sess.ds));
                return Err(format!("TWAIN MSG_ENABLEDS failed (rc={rc}, cc={cc})"));
            }
            Ok(Self { ds_sess, enabled: true, ui })
        }
    }

    impl Drop for EnabledDs<'_, '_, '_> {
        fn drop(&mut self) {
            if self.enabled {
                let _ = self.ds_sess.dsm_sess.dsm.call(
                    &mut self.ds_sess.dsm_sess.app,
                    Some(&mut self.ds_sess.ds),
                    DG_CONTROL,
                    DAT_USERINTERFACE,
                    MSG_DISABLEDS,
                    (&raw mut self.ui).cast(),
                );
                self.enabled = false;
            }
        }
    }

    fn tw_item_size(item_type: u16) -> Option<usize> {
        match item_type {
            0 | 3 => Some(1),
            1 | 4 | 6 => Some(2),
            2 | 5 | 7 => Some(4),
            _ => None,
        }
    }

    fn normalize_dpi(dpi: u32) -> u32 {
        if dpi == 0 { DEFAULT_DPI } else { dpi.clamp(MIN_DPI, MAX_DPI) }
    }

    fn negotiate_capabilities(ds_sess: &mut DsSession<'_, '_>, params: &TwainScanParams) -> Result<f64, String> {
        let _ = ds_sess.set_cap_onevalue(ICAP_XFERMECH, TWTY_UINT16, TWSX_NATIVE);
        let _ = ds_sess.set_cap_onevalue(ICAP_UNITS, TWTY_UINT16, TWUN_INCHES);

        let pixel_type = match params.color {
            HelperColorMode::Color => TWPT_RGB,
            HelperColorMode::Gray => TWPT_GRAY,
            HelperColorMode::Bw => TWPT_BW,
        };
        let _ = ds_sess.set_cap_onevalue(ICAP_PIXELTYPE, TWTY_UINT16, pixel_type);

        let req_dpi = normalize_dpi(params.dpi);
        let fix_dpi = TwFix32::from_f64(f64::from(req_dpi)).to_u32_item();
        let _ = ds_sess.set_cap_onevalue(ICAP_XRESOLUTION, TWTY_FIX32, fix_dpi);
        let _ = ds_sess.set_cap_onevalue(ICAP_YRESOLUTION, TWTY_FIX32, fix_dpi);

        match params.source {
            HelperScanSource::Flatbed => {
                let _ = ds_sess.set_cap_onevalue(CAP_FEEDERENABLED, TWTY_BOOL, 0);
                let _ = ds_sess.set_cap_onevalue(CAP_DUPLEXENABLED, TWTY_BOOL, 0);
                let _ = ds_sess.set_cap_onevalue(CAP_XFERCOUNT, TWTY_INT16, 1);
            }
            HelperScanSource::Adf => {
                if ds_sess.set_cap_onevalue(CAP_FEEDERENABLED, TWTY_BOOL, 1).is_err()
                    && !matches!(ds_sess.get_cap_current_u32(CAP_FEEDERENABLED), Some((_, 1)))
                {
                    return Err("TWAIN source does not support ADF feeder".into());
                }
                let _ = ds_sess.set_cap_onevalue(CAP_AUTOFEED, TWTY_BOOL, 1);
                let _ = ds_sess.set_cap_onevalue(CAP_DUPLEXENABLED, TWTY_BOOL, 0);
                let _ = ds_sess.set_cap_onevalue(CAP_XFERCOUNT, TWTY_INT16, u32::from(0xFFFFu16));
            }
            HelperScanSource::Duplex => {
                if ds_sess.set_cap_onevalue(CAP_FEEDERENABLED, TWTY_BOOL, 1).is_err()
                    && !matches!(ds_sess.get_cap_current_u32(CAP_FEEDERENABLED), Some((_, 1)))
                {
                    return Err("TWAIN source does not support ADF feeder".into());
                }
                if ds_sess.set_cap_onevalue(CAP_DUPLEXENABLED, TWTY_BOOL, 1).is_err()
                    && !matches!(ds_sess.get_cap_current_u32(CAP_DUPLEXENABLED), Some((_, 1)))
                {
                    return Err("TWAIN source does not support duplex scanning".into());
                }
                let _ = ds_sess.set_cap_onevalue(CAP_AUTOFEED, TWTY_BOOL, 1);
                let _ = ds_sess.set_cap_onevalue(CAP_XFERCOUNT, TWTY_INT16, u32::from(0xFFFFu16));
            }
        }

        let paper_cap = match params.paper {
            HelperPaperSize::A4 => Some(TWSS_A4),
            HelperPaperSize::Letter => Some(TWSS_USLETTER),
            HelperPaperSize::Legal => Some(TWSS_USLEGAL),
            HelperPaperSize::Auto => None,
        };
        if let Some(sz) = paper_cap {
            let _ = ds_sess.set_cap_onevalue(ICAP_SUPPORTEDSIZES, TWTY_UINT16, sz);
        }
        if !params.show_vendor_ui {
            let _ = ds_sess.set_cap_onevalue(CAP_INDICATORS, TWTY_BOOL, 0);
        }

        let eff_dpi = ds_sess
            .get_cap_current_u32(ICAP_XRESOLUTION)
            .and_then(|(ty, val)| (ty == TWTY_FIX32).then(|| TwFix32::from_u32_item(val).to_f64()))
            .filter(|&d| d.is_finite() && d > 0.0)
            .unwrap_or_else(|| f64::from(req_dpi));
        Ok(eff_dpi)
    }

    fn process_transferred_hdib(
        hdib: HGLOBAL,
        out_dir: &Path,
        page_idx: usize,
        page_dpi: f64,
        fallback_dpi: f64,
        emit: &dyn Fn(&HelperEvent),
    ) -> Result<(), String> {
        let hguard = GlobalHandleGuard(hdib);
        // SAFETY: `hguard.0` is a valid `HGLOBAL` DIB transferred via `DAT_IMAGENATIVEXFER`.
        let raw_size = unsafe { GlobalSize(hguard.0) };
        if raw_size == 0 || raw_size > MAX_DIB_HGLOBAL_BYTES {
            return Err(format!("invalid DIB HGLOBAL size: {raw_size}"));
        }
        let encoded = {
            let lock = GlobalLockGuard::lock(hguard.0).ok_or_else(|| "GlobalLock failed on TWAIN DIB handle".to_owned())?;
            // SAFETY: `lock` holds `hguard.0` pinned and `raw_size` is its valid byte extent.
            let dib_bytes = unsafe { std::slice::from_raw_parts(lock.as_ptr().cast::<u8>(), raw_size) };
            dib_to_png_with_fallback(dib_bytes, page_dpi, fallback_dpi)?
        };
        drop(hguard);

        let filename = format!("page-{page_idx:04}.png");
        let path = out_dir.join(filename);
        std::fs::write(&path, &encoded.png_bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
        emit(&HelperEvent::Progress { message: format!("Acquired TWAIN page {page_idx}") });
        emit(&HelperEvent::Page { path: path.to_string_lossy().into_owned(), width: encoded.width, height: encoded.height, dpi: encoded.dpi });
        Ok(())
    }

    fn reset_pending_xfers(enabled: &mut EnabledDs<'_, '_, '_>) {
        let mut pending = TwPendingXfers::default();
        let _ = enabled.ds_sess.dsm_sess.dsm.call(
            &mut enabled.ds_sess.dsm_sess.app,
            Some(&mut enabled.ds_sess.ds),
            DG_CONTROL,
            DAT_PENDINGXFERS,
            MSG_RESET,
            (&raw mut pending).cast(),
        );
    }

    fn transfer_pending_pages(
        enabled: &mut EnabledDs<'_, '_, '_>,
        params: &TwainScanParams,
        negotiated_dpi: f64,
        pages: &mut usize,
        cancel: &CancelSignal,
        emit: &dyn Fn(&HelperEvent),
    ) -> Result<bool, String> {
        let out_dir = Path::new(&params.out_dir);
        loop {
            if cancel.is_cancelled() {
                reset_pending_xfers(enabled);
                return Ok(true);
            }
            let mut img_info = TwImageInfo::default();
            let info_rc = enabled.ds_sess.dsm_sess.dsm.call(
                &mut enabled.ds_sess.dsm_sess.app,
                Some(&mut enabled.ds_sess.ds),
                DG_IMAGE,
                DAT_IMAGEINFO,
                MSG_GET,
                (&raw mut img_info).cast(),
            );
            let x_res = img_info.x_resolution;
            let info_dpi = x_res.to_f64();
            let page_dpi = if info_rc == TWRC_SUCCESS && info_dpi.is_finite() && info_dpi > 0.0 {
                info_dpi
            } else if params.show_vendor_ui {
                0.0
            } else {
                negotiated_dpi
            };

            let mut hdib: HGLOBAL = null_mut();
            let xfer_rc = enabled.ds_sess.dsm_sess.dsm.call(
                &mut enabled.ds_sess.dsm_sess.app,
                Some(&mut enabled.ds_sess.ds),
                DG_IMAGE,
                DAT_IMAGENATIVEXFER,
                MSG_GET,
                (&raw mut hdib).cast(),
            );

            match xfer_rc {
                TWRC_XFERDONE => {
                    let has_more = super::handle_native_xfer_done(
                        enabled,
                        !hdib.is_null(),
                        || {
                            *pages = pages.saturating_add(1);
                            process_transferred_hdib(hdib, out_dir, *pages, page_dpi, negotiated_dpi, emit)
                        },
                        |en| {
                            let mut pending = TwPendingXfers::default();
                            let end_rc = en.ds_sess.dsm_sess.dsm.call(
                                &mut en.ds_sess.dsm_sess.app,
                                Some(&mut en.ds_sess.ds),
                                DG_CONTROL,
                                DAT_PENDINGXFERS,
                                MSG_ENDXFER,
                                (&raw mut pending).cast(),
                            );
                            end_rc == TWRC_SUCCESS && pending.count != 0
                        },
                        |en| reset_pending_xfers(en),
                    )?;
                    if !has_more {
                        return Ok(false);
                    }
                }
                TWRC_CANCEL => {
                    if !hdib.is_null() {
                        drop(GlobalHandleGuard(hdib));
                    }
                    reset_pending_xfers(enabled);
                    return Ok(true);
                }
                _ => {
                    if !hdib.is_null() {
                        drop(GlobalHandleGuard(hdib));
                    }
                    let cc = query_status(enabled.ds_sess.dsm_sess.dsm, &mut enabled.ds_sess.dsm_sess.app, Some(&mut enabled.ds_sess.ds));
                    reset_pending_xfers(enabled);
                    return Err(format!("TWAIN native transfer failed (rc={xfer_rc}, cc={cc})"));
                }
            }
        }
    }

    fn run_message_loop(
        enabled: &mut EnabledDs<'_, '_, '_>,
        params: &TwainScanParams,
        negotiated_dpi: f64,
        cancel: &CancelSignal,
        emit: &dyn Fn(&HelperEvent),
    ) -> Result<ScanOutcome, String> {
        let mut msg = MSG::default();
        let mut pages = 0usize;

        loop {
            if cancel.is_cancelled() {
                return Ok(ScanOutcome::Cancelled);
            }
            // SAFETY: `msg` is a stack `MSG` structure; null HWND retrieves all messages for this thread.
            let got = unsafe { GetMessageW(&raw mut msg, null_mut(), 0, 0) };
            if got <= 0 || cancel.is_cancelled() || msg.message == WM_APP_CANCEL {
                return Ok(if cancel.is_cancelled() || msg.message == WM_APP_CANCEL { ScanOutcome::Cancelled } else { ScanOutcome::Done(pages) });
            }

            let mut tw_event = TwEvent { p_event: (&raw mut msg).cast(), tw_message: MSG_NULL };
            let rc = enabled.ds_sess.dsm_sess.dsm.call(
                &mut enabled.ds_sess.dsm_sess.app,
                Some(&mut enabled.ds_sess.ds),
                DG_CONTROL,
                DAT_EVENT,
                MSG_PROCESSEVENT,
                (&raw mut tw_event).cast(),
            );
            if rc == TWRC_DSEVENT {
                match tw_event.tw_message {
                    MSG_XFERREADY => {
                        let xfer_cancelled = transfer_pending_pages(enabled, params, negotiated_dpi, &mut pages, cancel, emit)?;
                        if xfer_cancelled {
                            return Ok(ScanOutcome::Cancelled);
                        }
                        if !params.show_vendor_ui {
                            return Ok(ScanOutcome::Done(pages));
                        }
                    }
                    MSG_CLOSEDSREQ | MSG_CLOSEDSOK => {
                        return Ok(if pages == 0 { ScanOutcome::Cancelled } else { ScanOutcome::Done(pages) });
                    }
                    _ => {}
                }
            } else {
                // SAFETY: Standard Win32 message dispatch for messages not consumed by the TWAIN DS.
                unsafe {
                    let _ = TranslateMessage(&raw const msg);
                    let _ = DispatchMessageW(&raw const msg);
                }
            }
        }
    }

    pub fn list_sources_win() -> Result<Vec<HelperDevice>, String> {
        let dsm = DsmLibrary::load()?;
        let msg_win = MessageWindow::create()?;
        let mut dsm_sess = DsmSession::open(&dsm, msg_win.hwnd())?;
        let identities = dsm_sess.enumerate_identities()?;

        let mut seen = HashSet::new();
        let mut devices = Vec::with_capacity(identities.len());
        for ident in identities {
            let name = read_tw_str32(&ident.product_name);
            if name.is_empty() || !seen.insert(name.clone()) {
                continue;
            }
            devices.push(HelperDevice {
                id: name.clone(),
                name,
                manufacturer: read_tw_str32(&ident.manufacturer),
                product_family: read_tw_str32(&ident.product_family),
                supports_adf: false,
                supports_vendor_ui: true,
            });
        }
        Ok(devices)
    }

    fn find_matching_identity(identities: &[TwIdentity], source_name: &str) -> Option<TwIdentity> {
        let target = source_name.trim();
        identities
            .iter()
            .copied()
            .find(|id| read_tw_str32(&id.product_name) == target)
            .or_else(|| identities.iter().copied().find(|id| read_tw_str32(&id.product_name).eq_ignore_ascii_case(target)))
    }

    struct HwndCancelGuard<'a>(&'a CancelSignal);
    impl Drop for HwndCancelGuard<'_> {
        fn drop(&mut self) {
            self.0.set_hwnd(0);
        }
    }

    pub fn scan_with_twain_win(params: &TwainScanParams, cancel: Arc<CancelSignal>, emit: &dyn Fn(&HelperEvent)) -> Result<ScanOutcome, String> {
        if cancel.is_cancelled() {
            return Ok(ScanOutcome::Cancelled);
        }
        if params.source_name.trim().is_empty() {
            return Err("source_name must not be empty".into());
        }
        std::fs::create_dir_all(&params.out_dir).map_err(|e| format!("failed to create out_dir '{}': {e}", params.out_dir))?;

        emit(&HelperEvent::Progress { message: format!("Opening TWAIN source {}...", params.source_name) });
        let dsm = DsmLibrary::load()?;
        let msg_win = MessageWindow::create()?;
        cancel.set_hwnd(msg_win.hwnd() as isize);
        let _hwnd_guard = HwndCancelGuard(&cancel);

        let mut dsm_sess = DsmSession::open(&dsm, msg_win.hwnd())?;
        let identities = dsm_sess.enumerate_identities()?;
        let target =
            find_matching_identity(&identities, &params.source_name).ok_or_else(|| format!("TWAIN source not found: {}", params.source_name))?;

        let mut ds_sess = DsSession::open(&mut dsm_sess, target)?;
        let negotiated_dpi = negotiate_capabilities(&mut ds_sess, params)?;
        if cancel.is_cancelled() {
            return Ok(ScanOutcome::Cancelled);
        }

        let mut enabled = match EnabledDs::enable(&mut ds_sess, params.show_vendor_ui, msg_win.hwnd()) {
            Ok(en) => en,
            Err(err) if err == "CANCELLED" => return Ok(ScanOutcome::Cancelled),
            Err(err) => return Err(err),
        };
        emit(&HelperEvent::Progress { message: format!("Scanning with {}...", params.source_name) });
        run_message_loop(&mut enabled, params, negotiated_dpi, &cancel, emit)
    }
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use super::{TwCapability, TwEvent, TwFix32, TwIdentity, TwImageInfo, TwOneValue, TwPendingXfers, TwRange, TwStatus, TwUserInterface, TwVersion};

    #[test]
    fn test_twain_abi_struct_sizes_match_win32_pack2() {
        assert_eq!(size_of::<TwFix32>(), 4);
        assert_eq!(size_of::<TwVersion>(), 42);
        assert_eq!(size_of::<TwIdentity>(), 156);
        assert_eq!(size_of::<TwStatus>(), 4);
        assert_eq!(size_of::<TwCapability>(), 8);
        assert_eq!(size_of::<TwOneValue>(), 6);
        assert_eq!(size_of::<TwRange>(), 22);
        assert_eq!(size_of::<TwUserInterface>(), 8);
        assert_eq!(size_of::<TwEvent>(), 6);
        assert_eq!(size_of::<TwPendingXfers>(), 6);
        assert_eq!(size_of::<TwImageInfo>(), 42);
    }

    #[test]
    fn test_tw_fix32_roundtrip() {
        let fix = TwFix32::from_f64(300.0);
        let packed = fix.to_u32_item();
        let unpacked = TwFix32::from_u32_item(packed);
        assert!((unpacked.to_f64() - 300.0).abs() < 0.001);
    }

    #[cfg(windows)]
    #[test]
    fn test_native_xfer_done_calls_msg_reset_on_process_failure() {
        let mut state = (false, false);
        let res = super::handle_native_xfer_done(
            &mut state,
            true,
            || Err("bad dib".to_owned()),
            |s| {
                s.1 = true;
                false
            },
            |s| {
                s.0 = true;
            },
        );
        assert_eq!(res, Err("bad dib".to_owned()));
        assert!(state.0, "MSG_RESET must run before propagating transfer decode failure");
        assert!(!state.1, "MSG_ENDXFER should not run after failed decode reset");

        let mut ok_state = (false, false);
        let ok_res = super::handle_native_xfer_done(
            &mut ok_state,
            true,
            || Ok(()),
            |s| {
                s.1 = true;
                true
            },
            |s| {
                s.0 = true;
            },
        );
        assert_eq!(ok_res, Ok(true));
        assert!(ok_state.1);
        assert!(!ok_state.0);
    }
}
