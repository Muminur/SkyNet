//! The Windows clipboard for `copy`: the picture as CF_DIBV5 (every app
//! that pastes pictures; Windows makes CF_DIB and CF_BITMAP from it) and
//! as "PNG" (apps that keep transparency and the exact bytes).

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::core::w;

const CF_DIBV5: u32 = 17;

pub struct WinClipboard;

/// `bytes` in movable global memory, as the clipboard takes it.
///
/// SAFETY: plain allocation and copy into the locked block; the caller
/// hands it to SetClipboardData or frees it.
unsafe fn global(bytes: &[u8]) -> Result<HGLOBAL, String> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).map_err(|e| e.to_string())?;
        let dst = GlobalLock(mem) as *mut u8;
        if dst.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err("the clipboard memory could not be locked".into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let _ = GlobalUnlock(mem);
        Ok(mem)
    }
}

impl skynet_client_core::clip::Clipboard for WinClipboard {
    fn put_picture(&mut self, png: &[u8], dib: &[u8]) -> Result<(), String> {
        // SAFETY: the clipboard is opened, emptied and filled with blocks
        // made here; a block the clipboard did not take is freed; the
        // clipboard is always closed again.
        unsafe {
            OpenClipboard(None).map_err(|e| format!("the clipboard is busy: {e}"))?;
            let put = (|| -> Result<(), String> {
                EmptyClipboard().map_err(|e| e.to_string())?;
                let png_format = RegisterClipboardFormatW(w!("PNG"));
                for (format, bytes) in [(CF_DIBV5, dib), (png_format, png)] {
                    if format == 0 {
                        continue;
                    }
                    let mem = global(bytes)?;
                    if let Err(e) = SetClipboardData(format, Some(HANDLE(mem.0))) {
                        let _ = GlobalFree(Some(mem));
                        return Err(e.to_string());
                    }
                }
                Ok(())
            })();
            let _ = CloseClipboard();
            put
        }
    }
}
