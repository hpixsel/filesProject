//! Files dropped on the window (from Explorer, NanaZip, 7-Zip…) are copied
//! into the current folder by Windows' file engine; Shift moves instead.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::core::{implement, IUnknown, Interface, Result};
use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY,
    DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};

type OnDrop = Box<dyn Fn(crate::Result<()>)>;

#[implement(IDropTarget)]
struct DropTarget {
    window: isize,
    dir: Arc<Mutex<PathBuf>>,
    on_drop: OnDrop,
    /// The dragged items already lie in the current folder (set on enter).
    home: Cell<bool>,
}

/// Like Explorer: into the folder they come from is nothing, unless Ctrl
/// asks for a duplicate; Shift moves.
fn effect(keys: MODIFIERKEYS_FLAGS, home: bool) -> DROPEFFECT {
    if home && keys.0 & MK_CONTROL.0 == 0 {
        DROPEFFECT_NONE
    } else if keys.0 & MK_SHIFT.0 != 0 {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Option<&IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        eff: *mut DROPEFFECT,
    ) -> Result<()> {
        let dir = self.dir.lock().unwrap().clone();
        let home = data
            .and_then(|d| d.cast::<IUnknown>().ok())
            .is_some_and(|items| crate::fileop::comes_from(&items, &dir));
        self.home.set(home);
        // SAFETY: OLE passes a valid out pointer.
        unsafe { *eff = effect(keys, home) };
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, _: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: as above.
        unsafe { *eff = effect(keys, self.home.get()) };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        Ok(())
    }

    /// Runs the copy before returning: some sources (7-Zip, NanaZip) extract
    /// to a temporary folder and delete it once the drop returns.
    fn Drop(
        &self,
        data: Option<&IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        eff: *mut DROPEFFECT,
    ) -> Result<()> {
        let effect = effect(keys, self.home.get());
        // SAFETY: as above.
        unsafe { *eff = effect };
        let Some(data) = data else { return Ok(()) };
        if effect == DROPEFFECT_NONE {
            return Ok(());
        }
        let mv = effect == DROPEFFECT_MOVE;
        let dir = self.dir.lock().unwrap().clone();
        let items: IUnknown = data.cast()?;
        let r = crate::fileop::transfer_now(self.window, &items, &dir, mv, None);
        (self.on_drop)(r);
        Ok(())
    }
}

/// Replaces the UI toolkit's drop handling on `window` with ours. `dir` is
/// read at drop time, so the caller keeps it pointing at the current folder.
/// Must be called on the window's (OLE-initialised) UI thread.
pub fn register(
    window: isize,
    dir: Arc<Mutex<PathBuf>>,
    on_drop: impl Fn(crate::Result<()>) + 'static,
) -> crate::Result<()> {
    let hwnd = HWND(window as *mut _);
    let target: IDropTarget = DropTarget {
        window,
        dir,
        on_drop: Box::new(on_drop),
        home: Cell::new(false),
    }
    .into();
    // SAFETY: valid window handle owned by this thread.
    unsafe {
        let _ = RevokeDragDrop(hwnd);
        RegisterDragDrop(hwnd, &target)?;
    }
    Ok(())
}
