use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use windows::Win32::Devices::Fax::StiDeviceTypeScanner;
use windows::Win32::Devices::ImageAcquisition::{
    FEED, IWiaDevMgr2, IWiaItem2, IWiaPropertyStorage, IWiaTransfer, IWiaTransferCallback, IWiaTransferCallback_Impl, TYMED_CALLBACK,
    TYMED_MULTIPAGE_CALLBACK, TYMED_MULTIPAGE_FILE, WIA_CATEGORY_AUTO, WIA_CATEGORY_FEEDER, WIA_CATEGORY_FLATBED, WIA_DEVINFO_ENUM_LOCAL,
    WIA_DIP_DEV_DESC, WIA_DIP_DEV_ID, WIA_DIP_DEV_NAME, WIA_DIP_DEV_TYPE, WIA_DIP_UI_CLSID, WIA_DIP_VEND_DESC,
    WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES, WIA_DPS_DOCUMENT_HANDLING_SELECT, WIA_ERROR_PAPER_EMPTY, WIA_FORMAT_INFO, WIA_IPA_DATATYPE,
    WIA_IPA_FORMAT, WIA_IPA_TYMED, WIA_IPS_CUR_INTENT, WIA_IPS_PAGE_SIZE, WIA_IPS_PAGES, WIA_IPS_XEXTENT, WIA_IPS_XPOS, WIA_IPS_XRES,
    WIA_IPS_YEXTENT, WIA_IPS_YPOS, WIA_IPS_YRES, WIA_LIST_COUNT, WIA_LIST_VALUES, WIA_PROP_LIST, WIA_PROP_RANGE, WIA_RANGE_MAX, WIA_RANGE_MIN,
    WIA_RANGE_STEP, WIA_S_NO_DEVICE_AVAILABLE, WIA_TRANSFER_MSG_END_OF_STREAM, WIA_TRANSFER_MSG_END_OF_TRANSFER, WiaDevMgr2, WiaImgFmt_BMP,
    WiaImgFmt_JPEG, WiaImgFmt_MEMORYBMP, WiaImgFmt_PNG, WiaImgFmt_TIFF, WiaItemTypeFile, WiaItemTypeImage, WiaItemTypeProgrammableDataSource,
    WiaItemTypeTransfer, WiaTransferParams,
};
use windows::Win32::Foundation::{
    E_ABORT, ERROR_CANCELLED, ERROR_SERVICE_DISABLED, ERROR_SERVICE_DOES_NOT_EXIST, HGLOBAL, HWND, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, PROPSPEC, PROPSPEC_0, PROPSPEC_KIND, PROPVARIANT, PRSPEC_PROPID, PropVariantClear,
};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IStream, STATFLAG_NONAME,
    STATSTG, STREAM_SEEK_SET, TYMED_FILE,
};
use windows::Win32::System::Variant::{VARENUM, VT_BSTR, VT_CLSID, VT_I4, VT_INT, VT_LPWSTR, VT_UI4, VT_UINT, VT_VECTOR};
use windows::core::{BSTR, Error as WinError, GUID, HRESULT, Interface, implement};

use crate::mapping::{detect_image_format, map_wia_properties, normalize_dib_to_bmp, normalize_wia_dpi, recompute_extents_for_dpi};
use crate::{WiaAcquireOptions, WiaDeviceInfo, WiaError, WiaImageFormat, WiaPage, WiaPropertyMapping, WiaSource};

const DUPLEX_CAP_FLAG: i32 = 0x0000_0004;
const REGDB_E_CLASSNOTREG_HR: HRESULT = HRESULT(0x8004_0154_u32 as i32);
const MAX_WIA_STREAM_BYTES: usize = 512 * 1024 * 1024;
const STREAM_CHUNK_SIZE: usize = 64 * 1024;

/// RAII guard for Single-Threaded Apartment (STA) COM initialization on the current thread.
struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_sta() -> Result<Self, WiaError> {
        // SAFETY: `pvReserved` must be null and `COINIT_APARTMENTTHREADED` initializes STA COM on
        // the calling thread. Every `S_OK` or `S_FALSE` call is paired with `CoUninitialize` in `Drop`.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { should_uninit: false })
        } else {
            Err(WiaError::ComInit(WinError::from(hr).message()))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired 1:1 with a prior `CoInitializeEx` returning `S_OK` or `S_FALSE` on
            // the same thread, after all COM objects created inside `with_sta_com` have dropped.
            unsafe { CoUninitialize() };
        }
    }
}

fn with_sta_com<T>(op: impl FnOnce() -> Result<T, WiaError>) -> Result<T, WiaError> {
    let _guard = ComGuard::init_sta()?;
    op()
}

/// RAII wrapper ensuring `PropVariantClear` runs on every `PROPVARIANT` populated by COM.
struct PropVariantSlots(Vec<PROPVARIANT>);

impl PropVariantSlots {
    fn new(len: usize) -> Self {
        let mut items = Vec::with_capacity(len);
        for _ in 0..len {
            items.push(PROPVARIANT::default());
        }
        Self(items)
    }

    fn as_mut_ptr(&mut self) -> *mut PROPVARIANT {
        self.0.as_mut_ptr()
    }

    fn slice(&self) -> &[PROPVARIANT] {
        &self.0
    }
}

impl Drop for PropVariantSlots {
    fn drop(&mut self) {
        for var in &mut self.0 {
            // SAFETY: Every slot is either zeroed (`VT_EMPTY`) or written by COM `ReadMultiple`
            // / `GetPropertyAttributes`, so `PropVariantClear` frees any COM-owned payload cleanly.
            let _ = unsafe { PropVariantClear(var) };
        }
    }
}

/// RAII cleanup for the `BSTR` array allocated by `IWiaItem2::DeviceDlg`.
struct DeviceDlgFilePaths {
    ptr: *mut BSTR,
    count: i32,
}

impl DeviceDlgFilePaths {
    fn paths(&self) -> Vec<PathBuf> {
        if self.ptr.is_null() || self.count <= 0 {
            return Vec::new();
        }
        let n = self.count as usize;
        // SAFETY: `DeviceDlg` allocates `count` contiguous `BSTR` entries at `self.ptr` when non-null.
        let slice = unsafe { std::slice::from_raw_parts(self.ptr, n) };
        slice.iter().filter(|b| !b.is_empty()).map(|b| PathBuf::from(String::from_utf16_lossy(b))).collect()
    }
}

impl Drop for DeviceDlgFilePaths {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            let n = self.count.max(0) as usize;
            for i in 0..n {
                // SAFETY: Each slot `0..count` is a `BSTR` allocated by `DeviceDlg`; dropping it
                // calls `SysFreeString` exactly once before freeing the outer task-memory array.
                unsafe { std::ptr::drop_in_place(self.ptr.add(i)) };
            }
            // SAFETY: `self.ptr` was allocated by COM task allocator inside `IWiaItem2::DeviceDlg`.
            unsafe { CoTaskMemFree(Some(self.ptr.cast())) };
        }
    }
}

/// RAII temporary folder for `IWiaItem2::DeviceDlg` file transfers.
struct TempScanDir(PathBuf);

impl TempScanDir {
    fn create() -> Result<Self, WiaError> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("hammerpdf-wia-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&path).map_err(|e| WiaError::Io(e.to_string()))?;
        Ok(Self(path))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempScanDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn prop_spec(prop_id: u32) -> PROPSPEC {
    PROPSPEC { ulKind: PROPSPEC_KIND(PRSPEC_PROPID.0), Anonymous: PROPSPEC_0 { propid: prop_id } }
}

fn make_i32_propvar(value: i32) -> PROPVARIANT {
    let mut var = PROPVARIANT::default();
    // SAFETY: Initializing a fresh stack `PROPVARIANT` as `VT_I4` with an inline scalar value.
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    var
}

fn make_clsid_propvar(guid: &mut GUID) -> PROPVARIANT {
    let mut var = PROPVARIANT::default();
    // SAFETY: Initializing a stack-only `PROPVARIANT` with `VT_CLSID` pointing to `guid` for the
    // duration of one `WriteMultiple` call; `PropVariantClear` must never be run on this wrapper.
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_CLSID;
        inner.Anonymous.puuid = guid as *mut GUID;
    }
    var
}

fn prop_to_i32(var: &PROPVARIANT) -> Option<i32> {
    // SAFETY: Reading the `PROPVARIANT` union member matching its `vt` tag.
    unsafe {
        let inner = &var.Anonymous.Anonymous;
        match inner.vt {
            VT_I4 => Some(inner.Anonymous.lVal),
            VT_UI4 => i32::try_from(inner.Anonymous.ulVal).ok(),
            VT_INT => Some(inner.Anonymous.intVal),
            VT_UINT => i32::try_from(inner.Anonymous.uintVal).ok(),
            _ => None,
        }
    }
}

fn prop_to_string(var: &PROPVARIANT) -> Option<String> {
    // SAFETY: Reading `BSTR` or `PWSTR` from `PROPVARIANT` only when `vt` matches and non-null.
    unsafe {
        let inner = &var.Anonymous.Anonymous;
        match inner.vt {
            VT_BSTR => {
                let bstr = &*inner.Anonymous.bstrVal;
                if bstr.is_empty() { None } else { Some(String::from_utf16_lossy(bstr)) }
            }
            VT_LPWSTR => {
                let pwstr = inner.Anonymous.pwszVal;
                if pwstr.is_null() { None } else { pwstr.to_string().ok().filter(|s| !s.is_empty()) }
            }
            _ => None,
        }
    }
}

fn read_props(storage: &IWiaPropertyStorage, prop_ids: &[u32]) -> Result<PropVariantSlots, WinError> {
    let specs: Vec<PROPSPEC> = prop_ids.iter().copied().map(prop_spec).collect();
    let mut vars = PropVariantSlots::new(specs.len());
    let count = u32::try_from(specs.len()).map_err(|_| WinError::from(E_ABORT))?;
    // SAFETY: `specs` and `vars` have identical lengths `count` and valid memory for COM `ReadMultiple`.
    unsafe { storage.ReadMultiple(count, specs.as_ptr(), vars.as_mut_ptr())? };
    Ok(vars)
}

fn write_i32_prop(storage: &IWiaPropertyStorage, prop_id: u32, value: i32) -> Result<(), WinError> {
    let spec = prop_spec(prop_id);
    let var = make_i32_propvar(value);
    // SAFETY: `spec` and `var` point to valid single-element stack structures for `WriteMultiple`.
    unsafe { storage.WriteMultiple(1, &spec, &var, 2) }
}

fn write_guid_prop(storage: &IWiaPropertyStorage, prop_id: u32, mut guid: GUID) -> Result<(), WinError> {
    let spec = prop_spec(prop_id);
    let var = make_clsid_propvar(&mut guid);
    // SAFETY: `var` holds `VT_CLSID` pointing to `guid`, which remains pinned on the stack for the call.
    unsafe { storage.WriteMultiple(1, &spec, &var, 2) }
}

fn clamp_i32_to_attr(storage: &IWiaPropertyStorage, prop_id: u32, desired: i32) -> i32 {
    let spec = prop_spec(prop_id);
    let mut flags = 0u32;
    let mut vars = PropVariantSlots::new(1);
    // SAFETY: `spec`, `flags`, and `vars` are valid single-element buffers for `GetPropertyAttributes`.
    let res = unsafe { storage.GetPropertyAttributes(1, &spec, &mut flags, vars.as_mut_ptr()) };
    if res.is_err() {
        return desired;
    }
    let Some(var) = vars.slice().first() else {
        return desired;
    };
    let vector_i4 = VARENUM(VT_VECTOR.0 | VT_I4.0);
    // SAFETY: Accessing `cal` only after confirming `vt == VT_VECTOR | VT_I4` and non-null pointer.
    unsafe {
        let inner = &var.Anonymous.Anonymous;
        if inner.vt != vector_i4 {
            return desired;
        }
        let cal = inner.Anonymous.cal;
        if cal.pElems.is_null() || cal.cElems == 0 {
            return desired;
        }
        let elems = std::slice::from_raw_parts(cal.pElems, cal.cElems as usize);
        if (flags & WIA_PROP_RANGE) != 0 && elems.len() >= 4 {
            let min = elems[WIA_RANGE_MIN as usize];
            let max = elems[WIA_RANGE_MAX as usize];
            let step = elems[WIA_RANGE_STEP as usize];
            if min <= max {
                return crate::mapping::snap_i32_to_range(desired, min, max, step);
            }
        } else if (flags & WIA_PROP_LIST) != 0 && elems.len() >= 3 {
            let count = elems[WIA_LIST_COUNT as usize].max(0) as usize;
            let start = WIA_LIST_VALUES as usize;
            if let Some(vals) = elems.get(start..start.saturating_add(count))
                && let Some(best) = vals.iter().copied().min_by_key(|v| v.abs_diff(desired))
            {
                return best;
            }
        }
    }
    desired
}

fn is_no_wia_service_or_device(err: &WinError) -> bool {
    let hr = err.code();
    hr == WIA_S_NO_DEVICE_AVAILABLE
        || hr == REGDB_E_CLASSNOTREG_HR
        || hr == HRESULT::from_win32(ERROR_SERVICE_DISABLED.0)
        || hr == HRESULT::from_win32(ERROR_SERVICE_DOES_NOT_EXIST.0)
}

fn create_wia_dev_mgr() -> Result<IWiaDevMgr2, WinError> {
    // SAFETY: COM is initialized via `ComGuard` and `WiaDevMgr2` is an out-of-proc local COM server.
    unsafe { CoCreateInstance(&WiaDevMgr2, None, CLSCTX_LOCAL_SERVER) }
}

fn probe_device_capabilities(mgr: &IWiaDevMgr2, id: &str) -> (bool, bool) {
    let bstr_id = BSTR::from(id);
    // SAFETY: `mgr` is a valid `IWiaDevMgr2` and `bstr_id` is a valid `BSTR`.
    let Ok(root) = (unsafe { mgr.CreateDevice(0, &bstr_id) }) else {
        return (false, false);
    };
    let mut supports_adf = false;
    let mut supports_duplex = false;
    if let Ok(storage) = root.cast::<IWiaPropertyStorage>()
        && let Ok(vars) = read_props(&storage, &[WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES])
        && let Some(caps) = vars.slice().first().and_then(prop_to_i32)
    {
        supports_adf = (caps & FEED as i32) != 0;
        supports_duplex = (caps & DUPLEX_CAP_FLAG) != 0;
    }
    // SAFETY: Enumerating direct feeder child items on a valid `IWiaItem2` root.
    if !supports_adf && let Ok(enum_children) = unsafe { root.EnumChildItems(Some(&WIA_CATEGORY_FEEDER)) } {
        let mut child: Option<IWiaItem2> = None;
        let mut fetched = 0u32;
        // SAFETY: Single-element stack out-pointers for `IEnumWiaItem2::Next`.
        if unsafe { enum_children.Next(1, &mut child, &mut fetched) }.is_ok() && fetched > 0 && child.is_some() {
            supports_adf = true;
        }
    }
    (supports_adf, supports_duplex)
}

pub fn list_wia_scanners_win() -> Result<Vec<WiaDeviceInfo>, WiaError> {
    with_sta_com(|| {
        let mgr = match create_wia_dev_mgr() {
            Ok(m) => m,
            Err(e) if is_no_wia_service_or_device(&e) => return Ok(Vec::new()),
            Err(e) => return Err(WiaError::Backend(e.message())),
        };
        // SAFETY: `mgr` is a valid `IWiaDevMgr2` and `WIA_DEVINFO_ENUM_LOCAL` enumerates local/WSD devices.
        let enum_info = match unsafe { mgr.EnumDeviceInfo(WIA_DEVINFO_ENUM_LOCAL as i32) } {
            Ok(en) => en,
            Err(e) if is_no_wia_service_or_device(&e) => return Ok(Vec::new()),
            Err(e) => return Err(WiaError::Backend(e.message())),
        };

        let mut devices = Vec::new();
        loop {
            let mut storage_opt: Option<IWiaPropertyStorage> = None;
            let mut fetched = 0u32;
            // SAFETY: Single-element out-pointers for `IEnumWIA_DEV_INFO::Next`.
            unsafe { enum_info.Next(1, &mut storage_opt, &mut fetched) }.map_err(|e| WiaError::Backend(e.message()))?;
            let Some(storage) = storage_opt.filter(|_| fetched > 0) else {
                break;
            };
            if let Some(info) = parse_device_info(&mgr, &storage) {
                devices.push(info);
            }
        }
        Ok(devices)
    })
}

fn parse_device_info(mgr: &IWiaDevMgr2, storage: &IWiaPropertyStorage) -> Option<WiaDeviceInfo> {
    let vars =
        read_props(storage, &[WIA_DIP_DEV_ID, WIA_DIP_DEV_NAME, WIA_DIP_DEV_DESC, WIA_DIP_VEND_DESC, WIA_DIP_DEV_TYPE, WIA_DIP_UI_CLSID]).ok()?;
    let slots = vars.slice();
    let dev_type = slots.get(4).and_then(prop_to_i32)?;
    let major_type = ((dev_type as u32) >> 16) & 0xFFFF;
    if major_type != StiDeviceTypeScanner.0 as u32 {
        return None;
    }
    let id = slots.first().and_then(prop_to_string)?;
    let name = slots.get(1).and_then(prop_to_string).or_else(|| slots.get(2).and_then(prop_to_string)).unwrap_or_else(|| "WIA Scanner".to_owned());
    let description = slots.get(2).and_then(prop_to_string).unwrap_or_default();
    let manufacturer = slots.get(3).and_then(prop_to_string).unwrap_or_default();
    let ui_clsid = slots.get(5).and_then(prop_to_string).unwrap_or_default();
    let supports_vendor_ui = !ui_clsid.trim().is_empty() && !ui_clsid.contains("00000000-0000-0000-0000-000000000000");
    let (supports_adf, supports_duplex) = probe_device_capabilities(mgr, &id);

    Some(WiaDeviceInfo { id, name, description, manufacturer, supports_adf, supports_duplex, supports_vendor_ui })
}

fn select_scan_item(root: &IWiaItem2, source: WiaSource) -> Result<IWiaItem2, WiaError> {
    let want_cat = match source {
        WiaSource::Flatbed => WIA_CATEGORY_FLATBED,
        WiaSource::Adf | WiaSource::Duplex => WIA_CATEGORY_FEEDER,
    };
    let mut has_feeder = false;
    let mut flatbed_match: Option<IWiaItem2> = None;
    let mut auto_match: Option<IWiaItem2> = None;
    let mut generic_transfer: Option<IWiaItem2> = None;

    // SAFETY: Enumerating all direct child items of the root WIA device item.
    if let Ok(enum_items) = unsafe { root.EnumChildItems(None) } {
        loop {
            let mut item_opt: Option<IWiaItem2> = None;
            let mut fetched = 0u32;
            // SAFETY: Single-element out-pointers for `IEnumWiaItem2::Next`.
            if unsafe { enum_items.Next(1, &mut item_opt, &mut fetched) }.is_err() || fetched == 0 {
                break;
            }
            let Some(item) = item_opt else { break };
            // SAFETY: Querying standard category GUID and flags of an enumerated `IWiaItem2`.
            let cat = unsafe { item.GetItemCategory() }.unwrap_or_default();
            if cat == WIA_CATEGORY_FEEDER {
                has_feeder = true;
            }
            if cat == want_cat {
                return Ok(item);
            }
            if cat == WIA_CATEGORY_AUTO && auto_match.is_none() {
                auto_match = Some(item.clone());
            } else if cat == WIA_CATEGORY_FLATBED && flatbed_match.is_none() {
                flatbed_match = Some(item.clone());
            } else if cat != WIA_CATEGORY_FLATBED && cat != WIA_CATEGORY_FEEDER {
                // SAFETY: `GetItemType` takes a valid out-pointer inside windows-rs wrapper.
                let item_flags = unsafe { item.GetItemType() }.unwrap_or(0) as u32;
                let transferable_mask = WiaItemTypeImage | WiaItemTypeFile | WiaItemTypeTransfer | WiaItemTypeProgrammableDataSource;
                if (item_flags & transferable_mask) != 0 && generic_transfer.is_none() {
                    generic_transfer = Some(item);
                }
            }
        }
    }

    if matches!(source, WiaSource::Adf | WiaSource::Duplex)
        && !has_feeder
        && auto_match.is_none()
        && let Ok(root_props) = root.cast::<IWiaPropertyStorage>()
        && let Ok(vars) = read_props(&root_props, &[WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES])
        && let Some(caps) = vars.slice().first().and_then(prop_to_i32)
        && (caps & FEED as i32) == 0
    {
        return Err(WiaError::InvalidInput("scanner does not report ADF/feeder capability".into()));
    }

    if let Some(item) = auto_match.or(generic_transfer) {
        return Ok(item);
    }
    if matches!(source, WiaSource::Flatbed)
        && let Some(item) = flatbed_match
    {
        return Ok(item);
    }
    // SAFETY: Inspecting root item flags as final fallback for single-item drivers.
    let root_flags = unsafe { root.GetItemType() }.unwrap_or(0) as u32;
    if (root_flags & (WiaItemTypeImage | WiaItemTypeTransfer)) != 0 {
        return Ok(root.clone());
    }
    Err(WiaError::Backend("no transferable WIA scan item found for requested source".into()))
}

const PREFERRED_FORMATS: [GUID; 5] = [WiaImgFmt_PNG, WiaImgFmt_BMP, WiaImgFmt_MEMORYBMP, WiaImgFmt_TIFF, WiaImgFmt_JPEG];

fn push_tier_candidates(out: &mut Vec<(GUID, i32)>, supported: &[WIA_FORMAT_INFO], filter: impl Fn(i32) -> Option<i32>) {
    for &fmt in &PREFERRED_FORMATS {
        for info in supported {
            if info.guidFormatID == fmt
                && let Some(tymed) = filter(info.lTymed)
                && !out.contains(&(fmt, tymed))
            {
                out.push((fmt, tymed));
            }
        }
    }
}

fn select_format_candidates(supported: &[WIA_FORMAT_INFO]) -> Vec<(GUID, i32)> {
    let mut out = Vec::new();
    let cb = TYMED_CALLBACK as i32;
    let mp = (TYMED_MULTIPAGE_FILE | TYMED_MULTIPAGE_CALLBACK) as i32;

    push_tier_candidates(&mut out, supported, |t| ((t & TYMED_FILE.0) != 0).then_some(TYMED_FILE.0));
    push_tier_candidates(&mut out, supported, |t| ((t & cb) != 0).then_some(cb));
    push_tier_candidates(&mut out, supported, |t| (t != 0 && (t & mp) == 0).then_some(t));
    push_tier_candidates(&mut out, supported, |t| (t != 0).then_some(t));
    out
}

fn write_tymed_and_format_props(storage: &IWiaPropertyStorage, format: GUID, tymed: i32) -> Result<(), WinError> {
    let mut format_guid = format;
    let specs = [prop_spec(WIA_IPA_TYMED), prop_spec(WIA_IPA_FORMAT)];
    let vars = [make_i32_propvar(tymed), make_clsid_propvar(&mut format_guid)];
    // SAFETY: `specs` and `vars` are valid 2-element stack arrays; `vars[1]` holds `VT_CLSID`
    // pointing to `format_guid`, which remains pinned on this stack frame for `WriteMultiple`.
    let batch_res = unsafe { storage.WriteMultiple(2, specs.as_ptr(), vars.as_ptr(), 2) };
    std::mem::drop(vars);
    if batch_res.is_ok() {
        return Ok(());
    }
    write_i32_prop(storage, WIA_IPA_TYMED, tymed)?;
    write_guid_prop(storage, WIA_IPA_FORMAT, format)
}

fn read_actual_resolution(item_props: &IWiaPropertyStorage, fallback_x: i32, fallback_y: i32) -> (i32, i32) {
    let Ok(vars) = read_props(item_props, &[WIA_IPS_XRES, WIA_IPS_YRES]) else {
        return (fallback_x, fallback_y);
    };
    let slots = vars.slice();
    let actual_x = slots.first().and_then(prop_to_i32).filter(|&v| v > 0).unwrap_or(fallback_x);
    let actual_y = slots.get(1).and_then(prop_to_i32).filter(|&v| v > 0).unwrap_or(fallback_y);
    (actual_x, actual_y)
}

fn configure_item_properties(root: &IWiaItem2, item: &IWiaItem2, opts: &WiaAcquireOptions, mapped: &WiaPropertyMapping) -> Result<f64, WiaError> {
    if let Ok(root_props) = root.cast::<IWiaPropertyStorage>() {
        if matches!(opts.source, WiaSource::Duplex)
            && let Ok(vars) = read_props(&root_props, &[WIA_DPS_DOCUMENT_HANDLING_CAPABILITIES])
            && let Some(caps) = vars.slice().first().and_then(prop_to_i32)
            && (caps & DUPLEX_CAP_FLAG) == 0
        {
            return Err(WiaError::InvalidInput("scanner does not report duplex capability".into()));
        }
        let _ = write_i32_prop(&root_props, WIA_DPS_DOCUMENT_HANDLING_SELECT, mapped.document_handling_select);
        let _ = write_i32_prop(&root_props, WIA_IPS_PAGES, mapped.pages);
    }

    let item_props = item.cast::<IWiaPropertyStorage>().map_err(|e| WiaError::Backend(e.message()))?;
    let _ = write_i32_prop(&item_props, WIA_DPS_DOCUMENT_HANDLING_SELECT, mapped.document_handling_select);
    let _ = write_i32_prop(&item_props, WIA_IPS_PAGES, mapped.pages);
    let _ = write_i32_prop(&item_props, WIA_IPS_CUR_INTENT, mapped.cur_intent);
    let _ = write_i32_prop(&item_props, WIA_IPA_DATATYPE, mapped.data_type);

    let x_res = clamp_i32_to_attr(&item_props, WIA_IPS_XRES, mapped.x_res);
    let y_res = clamp_i32_to_attr(&item_props, WIA_IPS_YRES, mapped.y_res);
    let _ = write_i32_prop(&item_props, WIA_IPS_XRES, x_res);
    let _ = write_i32_prop(&item_props, WIA_IPS_YRES, y_res);
    let (actual_x, actual_y) = read_actual_resolution(&item_props, x_res, y_res);

    let _ = write_i32_prop(&item_props, WIA_IPS_PAGE_SIZE, mapped.page_size);
    let _ = write_i32_prop(&item_props, WIA_IPS_XPOS, 0);
    let _ = write_i32_prop(&item_props, WIA_IPS_YPOS, 0);
    if let Some((x_ext, y_ext)) = recompute_extents_for_dpi(opts.paper, mapped, actual_x, actual_y) {
        let clamped_x = clamp_i32_to_attr(&item_props, WIA_IPS_XEXTENT, x_ext);
        let clamped_y = clamp_i32_to_attr(&item_props, WIA_IPS_YEXTENT, y_ext);
        let _ = write_i32_prop(&item_props, WIA_IPS_XEXTENT, clamped_x);
        let _ = write_i32_prop(&item_props, WIA_IPS_YEXTENT, clamped_y);
    }
    let eff_dpi = if actual_x > 0 { f64::from(actual_x) } else { f64::from(normalize_wia_dpi(opts.dpi)) };
    Ok(eff_dpi)
}

fn select_transfer_format(item: &IWiaItem2, transfer: &IWiaTransfer) -> Result<(), WiaError> {
    let item_props = item.cast::<IWiaPropertyStorage>().map_err(|e| WiaError::Backend(e.message()))?;
    let mut supported = Vec::new();
    // SAFETY: Enumerating supported `(guidFormatID, lTymed)` entries for `transfer`.
    if let Ok(enum_fmt) = unsafe { transfer.EnumWIA_FORMAT_INFO() } {
        loop {
            let mut info = Default::default();
            let mut fetched = 0u32;
            // SAFETY: Single-element stack out-pointers for `IEnumWIA_FORMAT_INFO::Next`.
            if unsafe { enum_fmt.Next(1, &mut info, &mut fetched) }.is_err() || fetched == 0 {
                break;
            }
            supported.push(info);
        }
    }

    let candidates = select_format_candidates(&supported);
    for &(fmt, tymed) in &candidates {
        if write_tymed_and_format_props(&item_props, fmt, tymed).is_ok() {
            return Ok(());
        }
    }

    for fallback in [(WiaImgFmt_PNG, TYMED_FILE.0), (WiaImgFmt_BMP, TYMED_FILE.0)] {
        if !candidates.contains(&fallback) && write_tymed_and_format_props(&item_props, fallback.0, fallback.1).is_ok() {
            return Ok(());
        }
    }
    Ok(())
}

fn read_stream_bytes(stream: &IStream) -> Result<Vec<u8>, WiaError> {
    let mut stat = STATSTG::default();
    // SAFETY: `stat` is a valid out-struct for `IStream::Stat`.
    unsafe { stream.Stat(&mut stat, STATFLAG_NONAME) }.map_err(|e| WiaError::Io(e.message()))?;
    let expected = usize::try_from(stat.cbSize).unwrap_or(MAX_WIA_STREAM_BYTES).min(MAX_WIA_STREAM_BYTES);
    // SAFETY: Rewinding the stream to offset 0 before sequential reading.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.map_err(|e| WiaError::Io(e.message()))?;

    let mut out = Vec::with_capacity(expected);
    let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
    loop {
        let mut read_len = 0u32;
        // SAFETY: `buf` is valid writable memory of `buf.len()` bytes; `read_len` receives bytes read.
        let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read_len)) };
        if hr.is_err() {
            return Err(WiaError::Io(WinError::from(hr).message()));
        }
        if read_len == 0 {
            break;
        }
        let n = read_len as usize;
        if out.len().saturating_add(n) > MAX_WIA_STREAM_BYTES {
            return Err(WiaError::InvalidInput(format!("WIA page stream exceeded {MAX_WIA_STREAM_BYTES} bytes")));
        }
        if let Some(chunk) = buf.get(..n) {
            out.extend_from_slice(chunk);
        }
        if hr == S_FALSE && n < buf.len() {
            break;
        }
    }
    Ok(out)
}

fn build_wia_page(raw: Vec<u8>, dpi: f64) -> WiaPage {
    if let Some(bmp) = normalize_dib_to_bmp(&raw) {
        return WiaPage { bytes: bmp, format: WiaImageFormat::Bmp, dpi };
    }
    let format = detect_image_format(&raw);
    WiaPage { bytes: raw, format, dpi }
}

struct TransferState {
    current_stream: Option<IStream>,
    pages_sent: usize,
    stream_error: Option<WiaError>,
}

#[implement(IWiaTransferCallback)]
struct WiaTransferCallback {
    cancel: Arc<AtomicBool>,
    dpi: f64,
    tx: Mutex<Option<mpsc::Sender<WiaPage>>>,
    state: Mutex<TransferState>,
}

impl WiaTransferCallback {
    fn send_page(&self, page: WiaPage) {
        if let Ok(guard) = self.tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(page);
        }
    }

    fn close_sender(&self) {
        if let Ok(mut guard) = self.tx.lock() {
            guard.take();
        }
    }

    fn flush_current_stream(&self) {
        let stream_opt = match self.state.lock() {
            Ok(mut guard) => guard.current_stream.take(),
            Err(_) => return,
        };
        let Some(stream) = stream_opt else { return };
        match read_stream_bytes(&stream) {
            Ok(bytes) if !bytes.is_empty() => {
                if let Ok(mut guard) = self.state.lock() {
                    guard.pages_sent = guard.pages_sent.saturating_add(1);
                }
                self.send_page(build_wia_page(bytes, self.dpi));
            }
            Ok(_) => {}
            Err(err) => {
                if let Ok(mut guard) = self.state.lock()
                    && guard.stream_error.is_none()
                {
                    guard.stream_error = Some(err);
                }
            }
        }
    }

    fn pages_sent(&self) -> usize {
        self.state.lock().map_or(0, |g| g.pages_sent)
    }

    fn take_error(&self) -> Option<WiaError> {
        self.state.lock().ok().and_then(|mut g| g.stream_error.take())
    }
}

fn map_transfer_hresult(hr: HRESULT, pages_sent: usize) -> Option<WiaError> {
    if !hr.is_err() {
        return None;
    }
    if hr == E_ABORT || hr == HRESULT::from_win32(ERROR_CANCELLED.0) {
        return Some(WiaError::Cancelled);
    }
    if hr == WIA_ERROR_PAPER_EMPTY {
        return if pages_sent > 0 { None } else { Some(WiaError::Backend("scanner document feeder is empty".into())) };
    }
    Some(WiaError::Backend(WinError::from(hr).message()))
}

impl IWiaTransferCallback_Impl for WiaTransferCallback_Impl {
    fn TransferCallback(&self, _lflags: i32, pwiatransferparams: *const WiaTransferParams) -> windows::core::Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            if let Ok(mut guard) = self.state.lock() {
                guard.current_stream.take();
            }
            return Err(WinError::from(E_ABORT));
        }
        if pwiatransferparams.is_null() {
            return Ok(());
        }
        // SAFETY: WIA 2.0 passes a valid `WiaTransferParams` pointer for the callback duration.
        let params = unsafe { *pwiatransferparams };
        let msg = params.lMessage as u32;
        if msg == WIA_TRANSFER_MSG_END_OF_STREAM || msg == WIA_TRANSFER_MSG_END_OF_TRANSFER {
            self.flush_current_stream();
        }
        if msg == WIA_TRANSFER_MSG_END_OF_TRANSFER
            && let Ok(mut guard) = self.state.lock()
            && guard.stream_error.is_none()
            && let Some(err) = map_transfer_hresult(params.hrErrorStatus, guard.pages_sent)
        {
            guard.stream_error = Some(err);
        }
        Ok(())
    }

    fn GetNextStream(&self, _lflags: i32, _bstritemname: &BSTR, _bstrfullitemname: &BSTR) -> windows::core::Result<IStream> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(WinError::from(E_ABORT));
        }
        self.flush_current_stream();
        // SAFETY: `CreateStreamOnHGlobal` with `HGLOBAL::default()` and `fDeleteOnRelease = true`
        // allocates a COM-managed memory stream freed automatically on final `Release`.
        let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true)? };
        if let Ok(mut guard) = self.state.lock() {
            guard.current_stream = Some(stream.clone());
        }
        Ok(stream)
    }
}

fn acquire_via_device_dlg(root: &IWiaItem2, cancel: &AtomicBool, tx: &mpsc::Sender<WiaPage>) -> Result<(), WiaError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WiaError::Cancelled);
    }
    let dir = TempScanDir::create()?;
    let dir_str = dir.path().to_string_lossy().into_owned();
    let mut num_files = 0i32;
    let mut raw_paths: *mut BSTR = std::ptr::null_mut();
    let mut selected_item: Option<IWiaItem2> = None;

    // SAFETY: Valid out-pointers for `IWiaItem2::DeviceDlg` inside STA COM apartment.
    let dlg_res = unsafe {
        root.DeviceDlg(
            0,
            HWND::default(),
            &BSTR::from(dir_str),
            &BSTR::from("hammerpdf-scan"),
            &mut num_files,
            &mut raw_paths,
            Some(&mut selected_item),
        )
    };
    let guard = DeviceDlgFilePaths { ptr: raw_paths, count: num_files };
    if let Err(err) = dlg_res {
        if err.code() == E_ABORT || err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
            return Err(WiaError::Cancelled);
        }
        return Err(WiaError::Backend(err.message()));
    }
    let paths = guard.paths();
    if paths.is_empty() {
        return Err(WiaError::Cancelled);
    }
    for path in paths {
        if cancel.load(Ordering::Acquire) {
            return Err(WiaError::Cancelled);
        }
        let bytes = std::fs::read(&path).map_err(|e| WiaError::Io(e.to_string()))?;
        if !bytes.is_empty() {
            // Pass `0.0` so `wia_page_to_scanned_page` prefers image DPI metadata chosen in the
            // vendor dialog and falls back to the caller's requested DPI when metadata is absent.
            let _ = tx.send(build_wia_page(bytes, 0.0));
        }
    }
    Ok(())
}

fn acquire_via_transfer(root: &IWiaItem2, opts: &WiaAcquireOptions, cancel: Arc<AtomicBool>, tx: mpsc::Sender<WiaPage>) -> Result<(), WiaError> {
    let mapped = map_wia_properties(opts.source, opts.color, opts.dpi, opts.paper);
    let item = select_scan_item(root, opts.source)?;
    let eff_dpi = configure_item_properties(root, &item, opts, &mapped)?;

    let transfer = item.cast::<IWiaTransfer>().map_err(|e| WiaError::Backend(e.message()))?;
    select_transfer_format(&item, &transfer)?;

    let callback_obj = WiaTransferCallback {
        cancel: Arc::clone(&cancel),
        dpi: eff_dpi,
        tx: Mutex::new(Some(tx)),
        state: Mutex::new(TransferState { current_stream: None, pages_sent: 0, stream_error: None }),
    };
    let callback: windows::core::ComObject<WiaTransferCallback> = callback_obj.into();
    let callback_iface: IWiaTransferCallback = callback.to_interface();

    // SAFETY: `transfer` and `callback_iface` are valid STA COM interfaces for `Download`.
    let dl_res = unsafe { transfer.Download(0, &callback_iface) };
    callback.get().flush_current_stream();
    callback.get().close_sender();

    if cancel.load(Ordering::Acquire) {
        return Err(WiaError::Cancelled);
    }
    if let Some(stream_err) = callback.get().take_error() {
        return Err(stream_err);
    }
    match dl_res {
        Ok(()) => Ok(()),
        Err(err) => match map_transfer_hresult(err.code(), callback.get().pages_sent()) {
            None => Ok(()),
            Some(mapped_err) => Err(mapped_err),
        },
    }
}

fn run_acquire_worker(opts: &WiaAcquireOptions, cancel: Arc<AtomicBool>, tx: mpsc::Sender<WiaPage>) -> Result<(), WiaError> {
    with_sta_com(|| {
        let mgr = match create_wia_dev_mgr() {
            Ok(m) => m,
            Err(e) if is_no_wia_service_or_device(&e) => return Err(WiaError::DeviceNotFound(opts.device_id.clone())),
            Err(e) => return Err(WiaError::Backend(e.message())),
        };
        let bstr_id = BSTR::from(opts.device_id.as_str());
        // SAFETY: Opening the WIA 2.0 device item tree for `opts.device_id`.
        let root = unsafe { mgr.CreateDevice(0, &bstr_id) }.map_err(|e| {
            if e.code() == WIA_S_NO_DEVICE_AVAILABLE || e.code() == HRESULT::from_win32(ERROR_SERVICE_DISABLED.0) {
                WiaError::DeviceNotFound(opts.device_id.clone())
            } else {
                WiaError::Backend(e.message())
            }
        })?;

        if opts.show_vendor_ui { acquire_via_device_dlg(&root, &cancel, &tx) } else { acquire_via_transfer(&root, opts, cancel, tx) }
    })
}

pub fn acquire_wia_pages_win(opts: &WiaAcquireOptions, cancel: Arc<AtomicBool>, on_page: &mut dyn FnMut(WiaPage)) -> Result<(), WiaError> {
    if opts.device_id.trim().is_empty() {
        return Err(WiaError::DeviceNotFound(opts.device_id.clone()));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(WiaError::Cancelled);
    }

    let (tx, rx) = mpsc::channel::<WiaPage>();
    let worker_cancel = Arc::clone(&cancel);
    let worker_res = std::thread::scope(|scope| {
        let handle = scope.spawn(move || run_acquire_worker(opts, worker_cancel, tx));
        let mut on_page_cb = RefCell::new(on_page);
        while let Ok(page) = rx.recv() {
            (on_page_cb.get_mut())(page);
        }
        match handle.join() {
            Ok(res) => res,
            Err(_) => Err(WiaError::Backend("WIA scan worker panicked".into())),
        }
    });

    if cancel.load(Ordering::Acquire) && worker_res.is_ok() {
        return Err(WiaError::Cancelled);
    }
    worker_res
}

#[cfg(test)]
mod tests {
    use windows::Win32::Devices::ImageAcquisition::{
        TYMED_CALLBACK, TYMED_MULTIPAGE_FILE, WIA_ERROR_PAPER_EMPTY, WIA_FORMAT_INFO, WiaImgFmt_BMP, WiaImgFmt_JPEG, WiaImgFmt_MEMORYBMP,
        WiaImgFmt_PNG, WiaImgFmt_TIFF,
    };
    use windows::Win32::Foundation::{E_ABORT, ERROR_CANCELLED, S_OK};
    use windows::Win32::System::Com::TYMED_FILE;
    use windows::core::HRESULT;

    use super::{WiaError, map_transfer_hresult, select_format_candidates};

    #[test]
    fn test_select_format_candidates_prefers_tymed_file_and_png_order() {
        let supported = [
            WIA_FORMAT_INFO { guidFormatID: WiaImgFmt_TIFF, lTymed: TYMED_MULTIPAGE_FILE as i32 },
            WIA_FORMAT_INFO { guidFormatID: WiaImgFmt_PNG, lTymed: TYMED_CALLBACK as i32 },
            WIA_FORMAT_INFO { guidFormatID: WiaImgFmt_JPEG, lTymed: TYMED_FILE.0 },
            WIA_FORMAT_INFO { guidFormatID: WiaImgFmt_BMP, lTymed: TYMED_FILE.0 },
            WIA_FORMAT_INFO { guidFormatID: WiaImgFmt_PNG, lTymed: TYMED_FILE.0 },
            WIA_FORMAT_INFO { guidFormatID: WiaImgFmt_MEMORYBMP, lTymed: TYMED_FILE.0 },
        ];
        let ranked = select_format_candidates(&supported);
        assert_eq!(
            ranked,
            vec![
                (WiaImgFmt_PNG, TYMED_FILE.0),
                (WiaImgFmt_BMP, TYMED_FILE.0),
                (WiaImgFmt_MEMORYBMP, TYMED_FILE.0),
                (WiaImgFmt_JPEG, TYMED_FILE.0),
                (WiaImgFmt_PNG, TYMED_CALLBACK as i32),
                (WiaImgFmt_TIFF, TYMED_MULTIPAGE_FILE as i32),
            ]
        );

        // When PNG is only offered via TYMED_CALLBACK and BMP offers TYMED_FILE, TYMED_FILE wins.
        let file_vs_cb = [
            WIA_FORMAT_INFO { guidFormatID: WiaImgFmt_PNG, lTymed: TYMED_CALLBACK as i32 },
            WIA_FORMAT_INFO { guidFormatID: WiaImgFmt_BMP, lTymed: TYMED_FILE.0 },
        ];
        assert_eq!(select_format_candidates(&file_vs_cb), vec![(WiaImgFmt_BMP, TYMED_FILE.0), (WiaImgFmt_PNG, TYMED_CALLBACK as i32)]);
    }

    #[test]
    fn test_map_transfer_hresult_cancellation_and_paper_empty() {
        assert_eq!(map_transfer_hresult(S_OK, 0), None);
        assert_eq!(map_transfer_hresult(E_ABORT, 0), Some(WiaError::Cancelled));
        assert_eq!(map_transfer_hresult(E_ABORT, 2), Some(WiaError::Cancelled));
        assert_eq!(map_transfer_hresult(HRESULT::from_win32(ERROR_CANCELLED.0), 0), Some(WiaError::Cancelled));
        assert_eq!(map_transfer_hresult(WIA_ERROR_PAPER_EMPTY, 1), None);
        assert!(matches!(map_transfer_hresult(WIA_ERROR_PAPER_EMPTY, 0), Some(WiaError::Backend(_))));
        assert!(matches!(map_transfer_hresult(HRESULT(0x8000_4005_u32 as i32), 0), Some(WiaError::Backend(_))));
    }
}
