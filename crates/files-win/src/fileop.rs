//! Local copy / move / delete through Windows' own file engine
//! (`IFileOperation`): progress dialog, conflict prompts, undo, Recycle Bin.
//! Each operation runs on its own OLE thread, so the UI never waits on it.

use crate::{Result, Sta};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use windows::core::{implement, Interface, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{E_ABORT, HWND, S_OK};
use windows::Win32::System::Com::{
    CoCreateInstance, IDataObject, CLSCTX_ALL, FORMATETC, STGMEDIUM,
};
use windows::Win32::System::DataExchange::{
    GetClipboardSequenceNumber, IsClipboardFormatAvailable,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{OleFlushClipboard, OleGetClipboard, OleSetClipboard, CF_HDROP};
use windows::Win32::UI::Shell::{
    BHID_DataObject, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, IShellItemArray, SHCreateItemFromParsingName,
    SHCreateShellItemArrayFromDataObject, SHCreateShellItemArrayFromIDLists,
    CFSTR_PREFERREDDROPEFFECT, FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMMKDIR,
    FOF_RENAMEONCOLLISION, SICHINT_CANONICAL, SIGDN_FILESYSPATH,
};

const DROPEFFECT_MOVE: u32 = 2;

/// A file operation's progress, shared with the window: Windows' work units
/// done out of the total, a request to cancel (honoured before the next
/// item), and whether it has ended.
#[derive(Default)]
pub struct OpProgress {
    pub total: AtomicU32,
    pub done: AtomicU32,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
}

/// Hears Windows' file engine as it works.
#[implement(IFileOperationProgressSink)]
struct Sink(Arc<OpProgress>);

impl Sink_Impl {
    /// Before each item: stop here when the window asked to cancel.
    fn go_on(&self) -> windows::core::Result<()> {
        if self.0.cancel.load(Ordering::SeqCst) {
            Err(E_ABORT.into())
        } else {
            Ok(())
        }
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        self.go_on()
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        self.go_on()
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        self.go_on()
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Option<&IShellItem>) -> windows::core::Result<()> {
        self.go_on()
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Option<&IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        self.go_on()
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, total: u32, done: u32) -> windows::core::Result<()> {
        self.0.total.store(total, Ordering::Relaxed);
        self.0.done.store(done, Ordering::Relaxed);
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

fn item(path: &Path) -> Result<IShellItem> {
    // SAFETY: valid string for the call.
    Ok(unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)? })
}

/// True when the clipboard holds real paths (`CF_HDROP`): an Explorer copy,
/// NanaZip/7-Zip, or our own Ctrl+C. RDP and zip contents are virtual files
/// and go through `rdppaste` instead.
pub fn clipboard_has_paths() -> bool {
    // SAFETY: a plain query; it does not open the clipboard.
    unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_ok() }
}

/// Changes whenever anything puts something on the clipboard.
pub fn clipboard_sequence() -> u32 {
    // SAFETY: a plain query.
    unsafe { GetClipboardSequenceNumber() }
}

/// The items as one shell item array (they share a folder).
pub(crate) fn item_array(paths: &[PathBuf]) -> Result<IShellItemArray> {
    let pidls = crate::shell::Pidls::parse(paths)?;
    // SAFETY: the PIDLs stay alive until `pidls` drops, after the call.
    Ok(unsafe { SHCreateShellItemArrayFromIDLists(&pidls.as_slice())? })
}

/// Puts `paths` on the clipboard the way Explorer does, so they can be
/// pasted here or in Explorer. `cut` marks them to be moved on paste.
pub fn set_clipboard(_sta: &Sta, paths: &[PathBuf], cut: bool) -> Result<()> {
    // SAFETY: shell data object for the items; HGLOBAL ownership passes to SetData.
    unsafe {
        let data: IDataObject = item_array(paths)?.BindToHandler(None, &BHID_DataObject)?;
        if cut {
            let h = GlobalAlloc(GMEM_MOVEABLE, 4)?;
            *(GlobalLock(h) as *mut u32) = DROPEFFECT_MOVE;
            let _ = GlobalUnlock(h);
            let fmt = FORMATETC {
                cfFormat: crate::clipboard::cf(CFSTR_PREFERREDDROPEFFECT),
                ..crate::clipboard::formatetc(
                    0,
                    -1,
                    windows::Win32::System::Com::TYMED_HGLOBAL.0 as u32,
                )
            };
            let medium = STGMEDIUM {
                tymed: fmt.tymed,
                u: windows::Win32::System::Com::STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            };
            data.SetData(&fmt, &medium, true)?;
        }
        crate::clipboard::retry_open(|| OleSetClipboard(&data))?;
        // Render now, so the clipboard survives this program closing.
        let _ = OleFlushClipboard();
    }
    Ok(())
}

fn wants_move(data: &IDataObject) -> bool {
    let fmt = crate::clipboard::formatetc(
        crate::clipboard::cf(CFSTR_PREFERREDDROPEFFECT),
        -1,
        windows::Win32::System::Com::TYMED_HGLOBAL.0 as u32,
    );
    // SAFETY: reads a 4-byte DWORD from a locked HGLOBAL; the medium is released.
    unsafe {
        if data.QueryGetData(&fmt) != S_OK {
            return false;
        }
        let Ok(mut m) = data.GetData(&fmt) else {
            return false;
        };
        let p = GlobalLock(m.u.hGlobal) as *const u32;
        let effect = if p.is_null() { 0 } else { *p };
        let _ = GlobalUnlock(m.u.hGlobal);
        windows::Win32::System::Ole::ReleaseStgMedium(&mut m);
        effect & DROPEFFECT_MOVE != 0
    }
}

fn operation(
    window: isize,
    flags: FILEOPERATION_FLAGS,
    progress: Option<&Arc<OpProgress>>,
) -> Result<IFileOperation> {
    // SAFETY: standard COM creation on an OLE thread.
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOwnerWindow(HWND(window as *mut _))?;
        op.SetOperationFlags(flags)?;
        if let Some(p) = progress {
            let sink: IFileOperationProgressSink = Sink(p.clone()).into();
            op.Advise(&sink)?;
        }
        Ok(op)
    }
}

/// Copies (or moves) `items` (a data object or shell items) into `dest` on
/// the calling OLE thread; returns when Windows has finished.
pub fn transfer_now(
    window: isize,
    items: &windows::core::IUnknown,
    dest: &Path,
    mv: bool,
    progress: Option<&Arc<OpProgress>>,
) -> Result<()> {
    // A copy into the folder it comes from is a duplicate ("Name - Copy");
    // elsewhere Windows asks about names already taken.
    let duplicate = !mv && comes_from(items, dest);
    let dest = item(dest)?;
    let mut flags = FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR;
    if duplicate {
        flags |= FOF_RENAMEONCOLLISION;
    }
    let op = operation(window, flags, progress)?;
    // SAFETY: COM calls on this thread's apartment.
    unsafe {
        if mv {
            op.MoveItems(items, &dest)?;
        } else {
            op.CopyItems(items, &dest)?;
        }
        op.PerformOperations()?;
    }
    Ok(())
}

/// Every one of `items` (an `IDataObject` or `IShellItemArray`) lies in
/// folder `dir`. Path text first; then Windows' own comparison (short 8.3
/// names, junctions), but not on a network folder: opening it could wait out
/// an offline share's timeout on the UI thread (drag hover).
// shortcut: a local link (symlink/junction) into an offline share can still stall the hover; check off the UI thread if that shows up.
pub(crate) fn comes_from(items: &windows::core::IUnknown, dir: &Path) -> bool {
    let key = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    let text = key(dir);
    let dir_item = (!is_network(dir)).then(|| item(dir).ok()).flatten();
    // SAFETY: COM calls on this thread's apartment; the name is freed once read.
    unsafe {
        let array = match items.cast::<IShellItemArray>() {
            Ok(a) => a,
            Err(_) => match items
                .cast::<IDataObject>()
                .and_then(|d| SHCreateShellItemArrayFromDataObject(&d))
            {
                Ok(a) => a,
                Err(_) => return false,
            },
        };
        let n = array.GetCount().unwrap_or(0);
        n > 0
            && (0..n).all(|i| {
                let Ok(it) = array.GetItemAt(i) else {
                    return false;
                };
                let by_text = it.GetDisplayName(SIGDN_FILESYSPATH).is_ok_and(|name| {
                    let path = name.to_string();
                    windows::Win32::System::Com::CoTaskMemFree(Some(name.0 as _));
                    path.is_ok_and(|p| Path::new(&p).parent().is_some_and(|f| key(f) == text))
                });
                by_text
                    || dir_item.as_ref().is_some_and(|d| {
                        it.GetParent()
                            .and_then(|f| f.Compare(d, SICHINT_CANONICAL.0 as u32))
                            == Ok(0)
                    })
            })
    }
}

/// A UNC path or a mapped network drive (asks Windows, not the server).
fn is_network(dir: &Path) -> bool {
    use std::path::{Component, Prefix};
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    match dir.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let root = HSTRING::from(format!("{}:\\", letter as char));
                // SAFETY: a valid root path string.
                unsafe { GetDriveTypeW(&root) == DRIVE_REMOTE }
            }
            _ => true, // \\server\share and its verbatim forms
        },
        _ => false,
    }
}

/// Runs `f` on a new OLE thread, then marks `progress` finished and calls
/// `done`.
fn on_ole_thread(
    progress: Arc<OpProgress>,
    f: impl FnOnce(&Sta) -> Result<()> + Send + 'static,
    done: impl FnOnce(Result<()>) + Send + 'static,
) {
    std::thread::spawn(move || {
        let r = Sta::new().and_then(|sta| f(&sta));
        progress.finished.store(true, Ordering::SeqCst);
        done(r);
    });
}

/// Pastes the paths on the clipboard into `target`: moves them if they were
/// cut, copies otherwise. Windows shows progress and asks about conflicts.
pub fn paste_paths(
    window: isize,
    target: PathBuf,
    progress: Arc<OpProgress>,
    done: impl FnOnce(Result<()>) + Send + 'static,
) {
    let sink = progress.clone();
    on_ole_thread(
        progress,
        move |_sta| {
            // Windows' engine opens the clipboard itself while reading the
            // items; if another process holds it, nothing was copied yet, so
            // the whole operation is retried.
            crate::clipboard::retry_open(|| {
                // SAFETY: called on this thread's apartment.
                let data = unsafe { OleGetClipboard()? };
                match transfer_now(
                    window,
                    &data.cast()?,
                    &target,
                    wants_move(&data),
                    Some(&sink),
                ) {
                    Err(crate::Error::Win(e)) => Err(e),
                    Err(other) => Ok(Err(other)),
                    Ok(()) => Ok(Ok(())),
                }
            })?
        },
        done,
    );
}

/// Deletes `paths`: to the Recycle Bin, or for good when `permanent`.
pub fn delete(
    window: isize,
    paths: Vec<PathBuf>,
    permanent: bool,
    progress: Arc<OpProgress>,
    done: impl FnOnce(Result<()>) + Send + 'static,
) {
    let sink = progress.clone();
    on_ole_thread(
        progress,
        move |_sta| {
            let flags = if permanent {
                FILEOPERATION_FLAGS(0)
            } else {
                FOF_ALLOWUNDO
            };
            // SAFETY: COM calls on this thread's apartment.
            unsafe {
                let op = operation(window, flags, Some(&sink))?;
                op.DeleteItems(&item_array(&paths)?)?;
                op.PerformOperations()?;
            }
            Ok(())
        },
        done,
    );
}

/// Copies (or moves) `paths` (all in one folder) into `dest` on an OLE
/// thread; Windows shows progress and asks about conflicts.
pub fn transfer(
    window: isize,
    paths: Vec<PathBuf>,
    dest: PathBuf,
    mv: bool,
    progress: Arc<OpProgress>,
    done: impl FnOnce(Result<()>) + Send + 'static,
) {
    let sink = progress.clone();
    on_ole_thread(
        progress,
        move |_sta| transfer_now(window, &item_array(&paths)?.cast()?, &dest, mv, Some(&sink)),
        done,
    );
}
