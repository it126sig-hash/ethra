//! OLE drop targets for Shelf file and selected-text drag-in.

use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;
use std::thread::{self, ThreadId};

use ethra_core::events::{
    EventSink, ShelfDragContent, ShelfDragDropPayload, ShelfDragEnterPayload, ShelfDragPaths,
    ShelfDragText, ShelfPosition, ShellEvent,
};
use windows::Win32::Foundation::{
    DRAGDROP_E_NOTREGISTERED, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, POINTL, S_OK,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CoTaskMemFree, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize,
    RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DragQueryFileW, HDROP, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
    SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, IsWindow};
use windows::core::{BOOL, HRESULT, PCWSTR, Ref, implement};

/// Maximum accepted CF_UNICODETEXT content (~128K UTF-16 code units).
const MAX_TEXT_UNITS: usize = 1 << 17;

struct RegisteredTarget {
    hwnd: HWND,
    #[allow(dead_code)]
    target: IDropTarget,
}

fn should_retain_registration(
    hwnd_is_window: bool,
    revoke_succeeded: bool,
    revoke_error: Option<windows::core::HRESULT>,
    accept_not_registered_revoke: bool,
) -> bool {
    hwnd_is_window
        && !revoke_succeeded
        && !(accept_not_registered_revoke && revoke_error.is_some_and(is_not_registered_error))
}

/// Owns OLE registrations for one STA thread. Keep this value on the thread
/// that called `register_drop_targets`; its `Rc` marker intentionally makes it
/// neither `Send` nor `Sync`.
pub struct ShelfDropTargetRegistration {
    owner_thread: ThreadId,
    ole_initialized: bool,
    accept_not_registered_revoke: bool,
    targets: Vec<RegisteredTarget>,
    registration_errors: Vec<String>,
    _not_send_or_sync: PhantomData<Rc<()>>,
}

impl ShelfDropTargetRegistration {
    /// Failures for individual HWNDs. Registration still succeeds if at least
    /// one target was installed; callers can log these partial failures.
    pub fn registration_errors(&self) -> &[String] {
        &self.registration_errors
    }

    /// Revoke owned targets and balance `OleInitialize`. Failed targets remain
    /// owned so a later call or the Drop fallback can retry revocation.
    pub fn stop(&mut self) -> Result<(), String> {
        if thread::current().id() != self.owner_thread {
            return Err("Shelf drop targets must stop on their registering STA thread".into());
        }

        let mut failures = Vec::new();
        let mut retained = Vec::new();
        for registered in self.targets.drain(..) {
            // DestroyWindow/OLE revokes a drop target automatically. A stale
            // WebView2 child is already gone, so keep no COM reference for it.
            let hwnd_is_window = unsafe { IsWindow(Some(registered.hwnd)).as_bool() };
            if !hwnd_is_window {
                drop(registered);
                continue;
            }
            let revoke = unsafe { RevokeDragDrop(registered.hwnd) };
            let revoke_succeeded = revoke.is_ok();
            let revoke_error = revoke.as_ref().err().map(|error| error.code());
            if should_retain_registration(
                hwnd_is_window,
                revoke_succeeded,
                revoke_error,
                self.accept_not_registered_revoke,
            ) {
                if let Err(error) = revoke {
                    failures.push(format!("revoke {:?}: {error}", registered.hwnd));
                    retained.push(registered);
                }
            } else {
                drop(registered);
            }
        }
        self.targets = retained;

        if self.targets.is_empty() && self.ole_initialized {
            unsafe { OleUninitialize() };
            self.ole_initialized = false;
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }
}

impl Drop for ShelfDropTargetRegistration {
    fn drop(&mut self) {
        let _ = self.stop();
        // If revoke fails, OLE may still own a registered target. Do not
        // uninitialize its apartment underneath that target; the thread's OLE
        // initialization remains active until that UI thread exits.
    }
}

/// Register drop targets on `hwnd` and its current descendants. Each HWND is
/// attempted independently; successful registrations remain owned even when
/// another HWND fails. The returned owner must be kept on this same STA.
pub fn register_drop_targets(
    hwnd: HWND,
    sink: Arc<dyn EventSink>,
) -> Result<ShelfDropTargetRegistration, String> {
    if hwnd.0.is_null() {
        return Err("Cannot register Shelf drop target for a null HWND".into());
    }

    unsafe { OleInitialize(None) }.map_err(|error| format!("initialize OLE STA: {error}"))?;

    let mut owner = ShelfDropTargetRegistration {
        owner_thread: thread::current().id(),
        ole_initialized: true,
        accept_not_registered_revoke: false,
        targets: Vec::new(),
        registration_errors: Vec::new(),
        _not_send_or_sync: PhantomData,
    };
    owner.try_register(hwnd, sink.clone());

    struct EnumContext {
        owner: *mut ShelfDropTargetRegistration,
        sink: Arc<dyn EventSink>,
    }

    unsafe extern "system" fn register_child(child: HWND, data: LPARAM) -> BOOL {
        let context = unsafe { &mut *(data.0 as *mut EnumContext) };
        unsafe { &mut *context.owner }.try_register(child, context.sink.clone());
        BOOL(1)
    }

    let mut context = EnumContext {
        owner: &mut owner,
        sink,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(register_child),
            LPARAM(&mut context as *mut EnumContext as isize),
        );
    }

    if owner.targets.is_empty() {
        let errors = if owner.registration_errors.is_empty() {
            "no child HWNDs accepted an OLE drop target".to_owned()
        } else {
            owner.registration_errors.join("; ")
        };
        let _ = owner.stop();
        return Err(errors);
    }
    Ok(owner)
}

/// Take over the top-level Notch HWND from the Slint winit backend and install
/// the Shelf target there. Winit registers an OLE target during window creation,
/// so this must run on the same UI STA after the native window exists.
pub fn replace_notch_drop_target(
    hwnd: HWND,
    sink: Arc<dyn EventSink>,
) -> Result<ShelfDropTargetRegistration, String> {
    if hwnd.0.is_null() {
        return Err("Cannot replace Shelf drop target for a null HWND".into());
    }

    unsafe { OleInitialize(None) }.map_err(|error| format!("initialize OLE STA: {error}"))?;

    let mut owner = ShelfDropTargetRegistration {
        owner_thread: thread::current().id(),
        ole_initialized: true,
        accept_not_registered_revoke: true,
        targets: Vec::new(),
        registration_errors: Vec::new(),
        _not_send_or_sync: PhantomData,
    };

    match unsafe { RevokeDragDrop(hwnd) } {
        Ok(()) => {}
        Err(error) if is_not_registered_error(error.code()) => {}
        Err(error) => {
            let message = format!("revoke winit Shelf drop target: {error}");
            let _ = owner.stop();
            return Err(message);
        }
    }

    owner.try_register(hwnd, sink.clone());

    struct ChildReplaceContext {
        owner: *mut ShelfDropTargetRegistration,
        sink: Arc<dyn EventSink>,
    }

    unsafe extern "system" fn replace_child(child: HWND, data: LPARAM) -> BOOL {
        let context = unsafe { &mut *(data.0 as *mut ChildReplaceContext) };
        let owner = unsafe { &mut *context.owner };
        match unsafe { RevokeDragDrop(child) } {
            Ok(()) => {}
            Err(error) if is_not_registered_error(error.code()) => {}
            Err(error) => {
                owner
                    .registration_errors
                    .push(format!("revoke {:?}: {error}", child));
                return BOOL(1);
            }
        }
        owner.try_register(child, context.sink.clone());
        BOOL(1)
    }

    let mut context = ChildReplaceContext {
        owner: &mut owner,
        sink,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(replace_child),
            LPARAM(&mut context as *mut ChildReplaceContext as isize),
        );
    }

    if owner.targets.is_empty() {
        let errors = if owner.registration_errors.is_empty() {
            "no Notch HWNDs accepted an OLE drop target".to_owned()
        } else {
            owner.registration_errors.join("; ")
        };
        let _ = owner.stop();
        return Err(errors);
    }
    Ok(owner)
}

fn is_not_registered_error(code: windows::core::HRESULT) -> bool {
    code == DRAGDROP_E_NOTREGISTERED
}

fn encode_utf16_null_terminated(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

/// Copy UTF-8 text into the Windows clipboard as `CF_UNICODETEXT`.
pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    let utf16 = encode_utf16_null_terminated(text);
    let byte_len = utf16
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .ok_or_else(|| "Clipboard text is too large".to_owned())?;

    unsafe { OpenClipboard(None) }.map_err(|error| format!("open clipboard: {error}"))?;
    let _guard = ClipboardGuard;

    unsafe { EmptyClipboard() }.map_err(|error| format!("empty clipboard: {error}"))?;

    let hmem: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }
        .map_err(|error| format!("allocate clipboard memory: {error}"))?;
    let ptr = unsafe { GlobalLock(hmem) };
    if ptr.is_null() {
        let _ = unsafe { GlobalFree(Some(hmem)) };
        return Err("lock clipboard memory failed".into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr.cast::<u16>(), utf16.len());
        let _ = GlobalUnlock(hmem);
    }

    if let Err(error) = unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))) } {
        let _ = unsafe { GlobalFree(Some(hmem)) };
        return Err(format!("set clipboard data: {error}"));
    }

    Ok(())
}

struct OwnedPidl(*mut ITEMIDLIST);

impl Drop for OwnedPidl {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

struct DragOleApartment;

impl Drop for DragOleApartment {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

#[implement(IDropSource)]
struct ShelfDragSource;

#[allow(non_snake_case)]
impl IDropSource_Impl for ShelfDragSource_Impl {
    fn QueryContinueDrag(&self, escape_pressed: BOOL, key_state: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape_pressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if key_state.0 & 1 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Start a native shell drag for one or more filesystem paths on the current
/// OLE STA. The Shell data object exposes CF_HDROP for Explorer and applications.
pub fn start_file_drag(hwnd: HWND, paths: &[String]) -> Result<DROPEFFECT, String> {
    if hwnd.0.is_null() || paths.is_empty() {
        return Err("Shelf drag needs a window and at least one file path".into());
    }
    unsafe { OleInitialize(None) }
        .map_err(|error| format!("initialize Shelf drag OLE STA: {error}"))?;
    let _ole = DragOleApartment;

    let data = file_drag_data(paths)?;
    let source: IDropSource = ShelfDragSource.into();
    unsafe {
        SHDoDragDrop(
            Some(hwnd),
            &data,
            &source,
            DROPEFFECT_COPY | DROPEFFECT_MOVE,
        )
        .map_err(|error| format!("Shelf drag failed: {error}"))
    }
}

fn file_drag_data(paths: &[String]) -> Result<IDataObject, String> {
    let mut owned_pidls = Vec::with_capacity(paths.len());
    for path in paths {
        let path_wide = path
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let mut pidl = std::ptr::null_mut();
        unsafe {
            SHParseDisplayName(PCWSTR(path_wide.as_ptr()), None, &mut pidl, 0, None)
                .map_err(|error| format!("Could not prepare Shelf drag path: {error}"))?;
        }
        if pidl.is_null() {
            return Err("Windows returned an empty Shelf drag path".into());
        }
        owned_pidls.push(OwnedPidl(pidl));
    }

    let pidls = owned_pidls
        .iter()
        .map(|pidl| pidl.0.cast_const())
        .collect::<Vec<_>>();
    // Absolute PIDLs may come from different folders. Bind the whole selection
    // through the Shell so it renders CF_HDROP for non-Shell applications.
    let items = unsafe { SHCreateShellItemArrayFromIDLists(&pidls) }
        .map_err(|error| format!("Could not prepare Shelf drag selection: {error}"))?;
    let data: IDataObject = unsafe { items.BindToHandler(None, &BHID_DataObject) }
        .map_err(|error| format!("Could not create Shelf drag data: {error}"))?;
    Ok(data)
}

impl ShelfDropTargetRegistration {
    fn try_register(&mut self, hwnd: HWND, sink: Arc<dyn EventSink>) {
        let target: IDropTarget = ShelfDropTarget {
            sink,
            hwnd,
            enter_valid: UnsafeCell::new(false),
            cursor_effect: UnsafeCell::new(DROPEFFECT_NONE),
        }
        .into();
        match unsafe { RegisterDragDrop(hwnd, &target) } {
            Ok(()) => self.targets.push(RegisteredTarget { hwnd, target }),
            Err(error) => self
                .registration_errors
                .push(format!("register {:?}: {error}", hwnd)),
        }
    }
}

enum DragPayload {
    Files(Vec<String>),
    Text(String),
}

#[implement(IDropTarget)]
struct ShelfDropTarget {
    sink: Arc<dyn EventSink>,
    hwnd: HWND,
    enter_valid: UnsafeCell<bool>,
    cursor_effect: UnsafeCell<DROPEFFECT>,
}

impl ShelfDropTarget {
    unsafe fn extract(data: &IDataObject) -> Option<DragPayload> {
        if let Some(paths) = unsafe { Self::extract_files(data) } {
            return Some(DragPayload::Files(paths));
        }
        unsafe { Self::extract_text(data) }.map(DragPayload::Text)
    }

    unsafe fn extract_files(data: &IDataObject) -> Option<Vec<String>> {
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let mut medium = data.GetData(&format).ok()?;
        let hdrop = HDROP(medium.u.hGlobal.0 as _);
        let count = unsafe { DragQueryFileW(hdrop, 0xFFFFFFFF, None) };
        if count == 0 {
            // IDataObject::GetData transfers an STGMEDIUM whose owner is
            // ReleaseStgMedium; DragFinish is not the release for this medium.
            unsafe { ReleaseStgMedium(&mut medium) };
            return None;
        }
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            let len = unsafe { DragQueryFileW(hdrop, index, None) } as usize;
            let mut buffer = vec![0u16; len + 1];
            unsafe { DragQueryFileW(hdrop, index, Some(&mut buffer)) };
            paths.push(String::from_utf16_lossy(&buffer[..len]));
        }
        unsafe { ReleaseStgMedium(&mut medium) };
        Some(paths)
    }

    unsafe fn extract_text(data: &IDataObject) -> Option<String> {
        let format = FORMATETC {
            cfFormat: CF_UNICODETEXT.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let mut medium = data.GetData(&format).ok()?;
        let global = medium.u.hGlobal;
        let pointer = unsafe { GlobalLock(global) } as *const u16;
        if pointer.is_null() {
            unsafe { ReleaseStgMedium(&mut medium) };
            return None;
        }

        let allocated_units = (unsafe { GlobalSize(global) } / std::mem::size_of::<u16>()) as usize;
        let scan_units = allocated_units.min(MAX_TEXT_UNITS);
        let text = if scan_units == 0 {
            None
        } else {
            let units = unsafe { std::slice::from_raw_parts(pointer, scan_units) };
            text_from_utf16_units(units)
        };
        let _ = unsafe { GlobalUnlock(global) };
        unsafe { ReleaseStgMedium(&mut medium) };
        text
    }

    unsafe fn client_point(&self, point: &POINTL) -> POINT {
        let mut client = POINT {
            x: point.x,
            y: point.y,
        };
        let _ = unsafe { ScreenToClient(self.hwnd, &mut client) };
        client
    }
}

fn paths_content(paths: Vec<String>) -> Option<ShelfDragContent> {
    (!paths.is_empty()).then_some(ShelfDragContent::Paths(ShelfDragPaths { paths }))
}

fn text_content(text: String) -> Option<ShelfDragContent> {
    (!text.trim().is_empty()).then_some(ShelfDragContent::Text(ShelfDragText { text }))
}

fn text_from_utf16_units(units: &[u16]) -> Option<String> {
    let scan_len = units.len().min(MAX_TEXT_UNITS);
    let len = units[..scan_len].iter().position(|unit| *unit == 0)?;
    if len >= MAX_TEXT_UNITS {
        return None;
    }
    let text = String::from_utf16_lossy(&units[..len]);
    (!text.trim().is_empty()).then_some(text)
}

fn drag_enter_event(content: ShelfDragContent, x: i32, y: i32) -> ShellEvent {
    ShellEvent::ShelfDragEnter(ShelfDragEnterPayload {
        content,
        position: ShelfPosition { x, y },
    })
}

fn drag_drop_event(content: ShelfDragContent) -> ShellEvent {
    ShellEvent::ShelfDragDrop(ShelfDragDropPayload { content })
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for ShelfDropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let payload = data
            .as_ref()
            .and_then(|data| unsafe { ShelfDropTarget::extract(data) });
        let Some(payload) = payload else {
            unsafe {
                *self.enter_valid.get() = false;
                *self.cursor_effect.get() = DROPEFFECT_NONE;
                *effect = DROPEFFECT_NONE;
            }
            return Ok(());
        };

        unsafe {
            *self.enter_valid.get() = true;
            *self.cursor_effect.get() = DROPEFFECT_COPY;
            *effect = DROPEFFECT_COPY;
        }
        let position = unsafe { self.client_point(point) };
        let event = match payload {
            DragPayload::Files(paths) => {
                let content = paths_content(paths);
                content.map(|content| drag_enter_event(content, position.x, position.y))
            }
            DragPayload::Text(text) => {
                text_content(text).map(|content| drag_enter_event(content, position.x, position.y))
            }
        };
        if let Some(event) = event {
            let _ = self.sink.emit(event);
        } else {
            unsafe {
                *self.enter_valid.get() = false;
                *self.cursor_effect.get() = DROPEFFECT_NONE;
                *effect = DROPEFFECT_NONE;
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe { *effect = *self.cursor_effect.get() };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if unsafe { *self.enter_valid.get() } {
            unsafe {
                *self.enter_valid.get() = false;
                *self.cursor_effect.get() = DROPEFFECT_NONE;
            }
            let _ = self.sink.emit(ShellEvent::ShelfDragLeave);
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        _effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        if !unsafe { *self.enter_valid.get() } {
            return Ok(());
        }
        unsafe {
            *self.enter_valid.get() = false;
            *self.cursor_effect.get() = DROPEFFECT_NONE;
        }
        let payload = data
            .as_ref()
            .and_then(|data| unsafe { ShelfDropTarget::extract(data) });
        let event = match payload {
            Some(DragPayload::Files(paths)) => {
                let content = paths_content(paths);
                content.map(drag_drop_event)
            }
            Some(DragPayload::Text(text)) => text_content(text).map(drag_drop_event),
            None => None,
        };
        if let Some(event) = event {
            let _ = self.sink.emit(event);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_drag_exposes_single_and_mixed_folder_files_as_hdrop() {
        unsafe { OleInitialize(None) }.unwrap();
        let _ole = DragOleApartment;
        let dir = std::env::temp_dir().join(format!("ethra-shelf-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let nested = dir.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let files = [dir.join("one file.txt"), nested.join("two.txt")];
        for file in &files {
            std::fs::write(file, b"test").unwrap();
        }
        let paths = files.map(|file| file.to_string_lossy().into_owned());
        // The Windows Shell can expand a DOS 8.3 alias to the long path.
        // Compare the actual existing files, preserving their count and order.
        let canonical_paths = |paths: &[String]| {
            paths
                .iter()
                .map(|path| std::fs::canonicalize(path).unwrap())
                .collect::<Vec<_>>()
        };
        let roundtrip = |paths: &[String]| {
            let data = file_drag_data(paths).unwrap();
            let actual = unsafe { ShelfDropTarget::extract_files(&data) }.unwrap();
            canonical_paths(&actual)
        };
        let expected = canonical_paths(&paths);
        let actual = [1, 2].map(|count| roundtrip(&paths[..count]));

        // Exercise explicit short aliases on volumes that support them, without
        // changing system-wide 8.3 settings or skipping the normal roundtrip.
        let short_paths = paths.each_ref().map(|path| {
            use windows::Win32::Storage::FileSystem::GetShortPathNameW;
            let input: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let required = unsafe { GetShortPathNameW(PCWSTR(input.as_ptr()), None) };
            if required == 0 {
                return path.clone();
            }
            let mut buffer = vec![0; required as usize];
            let len = unsafe { GetShortPathNameW(PCWSTR(input.as_ptr()), Some(&mut buffer)) };
            if len == 0 || len as usize >= buffer.len() {
                path.clone()
            } else {
                String::from_utf16(&buffer[..len as usize]).unwrap()
            }
        });
        let short_actual = (short_paths != paths).then(|| roundtrip(&short_paths));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(actual[0], expected[..1]);
        assert_eq!(actual[1], expected);
        if let Some(short_actual) = short_actual {
            assert_eq!(short_actual, expected);
        }
    }

    #[test]
    fn path_and_text_events_keep_typed_legacy_shapes() {
        let paths = paths_content(vec!["C:\\one.txt".into(), "D:\\two.txt".into()]).unwrap();
        let enter = drag_enter_event(paths.clone(), -12, 34);
        assert_eq!(enter.event_name(), "shelf-drag-enter");
        let payload = enter.payload();
        assert_eq!(payload["paths"][0].as_str(), Some("C:\\one.txt"));
        assert_eq!(payload["paths"][1].as_str(), Some("D:\\two.txt"));
        assert_eq!(payload["position"]["x"].as_i64(), Some(-12));
        assert_eq!(payload["position"]["y"].as_i64(), Some(34));
        let drop = drag_drop_event(paths);
        assert_eq!(drop.event_name(), "shelf-drag-drop");
        let payload = drop.payload();
        assert_eq!(payload["paths"][0].as_str(), Some("C:\\one.txt"));
        assert_eq!(payload["paths"][1].as_str(), Some("D:\\two.txt"));

        let text = text_content("selected text".into()).unwrap();
        let enter = drag_enter_event(text.clone(), 7, 9);
        let payload = enter.payload();
        assert_eq!(payload["text"].as_str(), Some("selected text"));
        assert_eq!(payload["position"]["x"].as_i64(), Some(7));
        assert_eq!(payload["position"]["y"].as_i64(), Some(9));
        let drop = drag_drop_event(text);
        assert_eq!(drop.payload()["text"].as_str(), Some("selected text"));
        let leave = ShellEvent::ShelfDragLeave;
        assert_eq!(leave.event_name(), "shelf-drag-leave");
        assert!(leave.payload().is_null());
    }

    #[test]
    fn unicode_text_enforces_bound_and_rejects_empty_or_whitespace() {
        assert_eq!(text_content(String::new()), None);
        assert_eq!(text_content(" \r\n\t".into()), None);
        assert_eq!(
            text_from_utf16_units(&[0xFEFF, b'a' as u16, 0]).as_deref(),
            Some("\u{feff}a")
        );
        assert_eq!(text_from_utf16_units(&[b'a' as u16, b'b' as u16]), None);
        let mut over_limit = vec![b'x' as u16; MAX_TEXT_UNITS + 1];
        over_limit[MAX_TEXT_UNITS] = 0;
        assert_eq!(text_from_utf16_units(&over_limit), None);
        let mut at_limit = vec![b'x' as u16; MAX_TEXT_UNITS];
        at_limit[MAX_TEXT_UNITS - 1] = 0;
        assert_eq!(
            text_from_utf16_units(&at_limit)
                .unwrap()
                .encode_utf16()
                .count(),
            MAX_TEXT_UNITS - 1
        );
    }

    #[test]
    fn empty_path_list_is_not_an_accepted_payload() {
        assert_eq!(paths_content(Vec::new()), None);
    }

    #[test]
    fn destroyed_hwnds_are_considered_revoked_but_live_failures_are_retained() {
        assert!(!should_retain_registration(false, false, None, false));
        assert!(!should_retain_registration(true, true, None, false));
        assert!(should_retain_registration(true, false, None, false));
    }

    #[test]
    fn only_notch_replacement_treats_winit_auto_revoke_as_released() {
        assert!(!is_not_registered_error(S_OK));
        assert!(is_not_registered_error(DRAGDROP_E_NOTREGISTERED));
        assert!(should_retain_registration(
            true,
            false,
            Some(DRAGDROP_E_NOTREGISTERED),
            false,
        ));
        assert!(!should_retain_registration(
            true,
            false,
            Some(DRAGDROP_E_NOTREGISTERED),
            true,
        ));
        assert!(should_retain_registration(
            true,
            false,
            Some(windows::core::HRESULT(0x80004005u32 as _)),
            true,
        ));
    }

    #[test]
    fn utf16_clipboard_encoding_appends_null_and_preserves_surrogates() {
        assert_eq!(encode_utf16_null_terminated(""), vec![0]);
        assert_eq!(
            encode_utf16_null_terminated("hi"),
            vec![b'h' as u16, b'i' as u16, 0]
        );
        assert_eq!(
            encode_utf16_null_terminated("a🌸"),
            vec![b'a' as u16, 0xD83C, 0xDF38, 0]
        );
    }
}
