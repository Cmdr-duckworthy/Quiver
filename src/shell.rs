//! Everything that talks to the operating system shell: the real right-click menu,
//! copy/move/delete with the standard progress dialogs, the clipboard, drives and
//! the master file table reader used by the index.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;

use crate::index::Index;

pub struct Drive {
    pub path: PathBuf,
    pub label: String,
    pub total: u64,
    pub free: u64,
}

pub enum FileOp {
    Copy(Vec<PathBuf>, PathBuf),
    Move(Vec<PathBuf>, PathBuf),
    Delete(Vec<PathBuf>, bool),
    Rename(PathBuf, String),
}

pub struct Thumb {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

pub enum MenuResult {
    Done,
    Rename,
}

#[cfg(windows)]
pub use win::*;

#[cfg(not(windows))]
pub use other::*;

#[cfg(windows)]
mod win {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::Ordering;
    use windows::core::{Interface, HSTRING, PCSTR, PCWSTR, PSTR};
    use windows::Win32::Foundation::*;
    use windows::Win32::Storage::FileSystem::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, MFT_ENUM_DATA_V0};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::*;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const CF_HDROP: u32 = 15;

    fn hwnd(h: isize) -> HWND {
        HWND(h as *mut c_void)
    }

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn init() {
        unsafe {
            // Fails harmlessly if the windowing library already set up COM on this thread.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
    }

    // ---------- drives and folders ----------

    fn drive_letters() -> Vec<(PathBuf, u32)> {
        let mask = unsafe { GetLogicalDrives() };
        (0..26)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| {
                let root = format!("{}:\\", (b'A' + i as u8) as char);
                let kind = unsafe { GetDriveTypeW(&HSTRING::from(root.as_str())) };
                (PathBuf::from(root), kind)
            })
            .collect()
    }

    pub fn drives() -> Vec<Drive> {
        drive_letters()
            .into_iter()
            // 2 removable, 3 fixed, 4 network, 5 CD, 6 RAM disk
            .filter(|(_, k)| matches!(k, 2..=6))
            .map(|(path, kind)| {
                let root = HSTRING::from(path.as_os_str());
                let mut label = [0u16; 261];
                unsafe {
                    let _ = GetVolumeInformationW(&root, Some(&mut label), None, None, None, None);
                }
                let label = String::from_utf16_lossy(
                    &label[..label.iter().position(|&c| c == 0).unwrap_or(0)],
                );
                let (mut free, mut total) = (0u64, 0u64);
                unsafe {
                    let _ = GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), None);
                }
                let fallback = match kind {
                    2 => "USB drive",
                    4 => "Network drive",
                    5 => "CD drive",
                    _ => "Local Disk",
                };
                let letter = path
                    .display()
                    .to_string()
                    .trim_end_matches('\\')
                    .to_string();
                let name = if label.is_empty() {
                    fallback.to_string()
                } else {
                    label
                };
                Drive {
                    label: format!("{name} ({letter})"),
                    path,
                    total,
                    free,
                }
            })
            .collect()
    }

    pub fn quick_folders() -> Vec<(String, PathBuf)> {
        let list = [
            ("Home", FOLDERID_Profile),
            ("Desktop", FOLDERID_Desktop),
            ("Documents", FOLDERID_Documents),
            ("Downloads", FOLDERID_Downloads),
            ("Pictures", FOLDERID_Pictures),
            ("Music", FOLDERID_Music),
            ("Videos", FOLDERID_Videos),
        ];
        list.iter()
            .filter_map(|(name, id)| unsafe {
                let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as *const c_void));
                Some((name.to_string(), PathBuf::from(s?)))
            })
            .collect()
    }

    pub fn index_roots() -> Vec<PathBuf> {
        drive_letters()
            .into_iter()
            .filter(|(_, k)| *k == 3)
            .map(|(p, _)| p)
            .collect()
    }

    pub fn skip_when_walking(_p: &Path) -> bool {
        false
    }

    /// Reads every file record on an NTFS volume. Needs administrator rights.
    pub fn mft_enumerate(
        root: &Path,
        index: &mut Index,
        root_idx: u32,
        progress: &AtomicUsize,
    ) -> Result<(), ()> {
        let letter = root.to_string_lossy().chars().next().ok_or(())?;
        let volume = HSTRING::from(format!("\\\\.\\{letter}:"));
        let handle = unsafe {
            CreateFileW(
                &volume,
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .map_err(|_| ())?;

        const MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
        let start = index.node_count();
        let mut frns: Vec<(u64, u64)> = Vec::new(); // (own, parent) per pushed node
        let mut med = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: 0,
            LowUsn: 0,
            HighUsn: i64::MAX,
        };
        let mut buf = vec![0u8; 1 << 20];
        let mut ok_once = false;
        loop {
            let mut got = 0u32;
            let r = unsafe {
                DeviceIoControl(
                    handle,
                    FSCTL_ENUM_USN_DATA,
                    Some(&med as *const _ as *const c_void),
                    std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                    Some(buf.as_mut_ptr() as *mut c_void),
                    buf.len() as u32,
                    Some(&mut got),
                    None,
                )
            };
            if r.is_err() || got <= 8 {
                break;
            }
            ok_once = true;
            let got = got as usize;
            let rd16 = |o: usize| u16::from_le_bytes([buf[o], buf[o + 1]]);
            let rd32 = |o: usize| u32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
            let rd64 = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
            let next = rd64(0);
            let mut off = 8;
            let before = frns.len();
            while off + 60 <= got {
                let len = rd32(off) as usize;
                if len == 0 || off + len > got {
                    break;
                }
                if rd16(off + 4) == 2 {
                    let attrs = rd32(off + 52);
                    let nlen = rd16(off + 56) as usize;
                    let noff = rd16(off + 58) as usize;
                    let units: Vec<u16> = buf[off + noff..off + noff + nlen]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    let name = String::from_utf16_lossy(&units);
                    let mut flags = 0;
                    if attrs & 0x10 != 0 {
                        flags |= crate::index::DIR;
                    }
                    if attrs & 0x2 != 0 {
                        flags |= crate::index::HIDDEN;
                    }
                    if attrs & 0x4 != 0 {
                        flags |= crate::index::SYSTEM;
                    }
                    if attrs & 0x400 != 0 {
                        flags |= crate::index::LINK;
                    }
                    index.push(0, &name, flags);
                    frns.push((rd64(off + 8) & MASK, rd64(off + 16) & MASK));
                }
                off += len;
            }
            progress.fetch_add(frns.len() - before, Ordering::Relaxed);
            med.StartFileReferenceNumber = next;
        }
        unsafe {
            let _ = CloseHandle(handle);
        }
        if !ok_once {
            return Err(());
        }
        // Link each record to its parent. The volume root directory is record 5.
        let lookup: std::collections::HashMap<u64, u32> = frns
            .iter()
            .enumerate()
            .map(|(k, (own, _))| (*own, (start + k) as u32))
            .collect();
        for (k, (_, parent)) in frns.iter().enumerate() {
            let i = (start + k) as u32;
            match lookup.get(parent) {
                Some(&p) if p != i => index.set_parent(i, p),
                _ if *parent == 5 => index.set_parent(i, root_idx),
                _ => {
                    index.set_parent(i, root_idx);
                    index.mark_skip(i);
                }
            }
        }
        Ok(())
    }

    // ---------- opening things ----------

    pub fn open(h: isize, path: &Path) {
        let file = HSTRING::from(path.as_os_str());
        let dir = path
            .parent()
            .map(|d| HSTRING::from(d.as_os_str()))
            .unwrap_or_default();
        unsafe {
            ShellExecuteW(
                Some(hwnd(h)),
                &HSTRING::from("open"),
                &file,
                PCWSTR::null(),
                &dir,
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn properties(h: isize, path: &Path) {
        unsafe {
            let _ = SHObjectProperties(
                Some(hwnd(h)),
                SHOP_FILEPATH,
                &HSTRING::from(path.as_os_str()),
                PCWSTR::null(),
            );
        }
    }

    pub fn open_terminal(path: &Path) {
        use std::os::windows::process::CommandExt;
        let wt = std::process::Command::new("wt.exe")
            .arg("-d")
            .arg(path)
            .spawn();
        if wt.is_err() {
            const CREATE_NEW_CONSOLE: u32 = 0x10;
            let _ = std::process::Command::new("cmd.exe")
                .current_dir(path)
                .creation_flags(CREATE_NEW_CONSOLE)
                .spawn();
        }
    }

    // ---------- the real Explorer right-click menu ----------

    thread_local! {
        static ACTIVE_MENU: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
    }

    // Forwards menu messages so submenus like "Send to" and "Open with" fill in.
    unsafe extern "system" fn menu_proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if matches!(
            msg,
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
        ) {
            let handled = ACTIVE_MENU.with(|m| {
                m.borrow().as_ref().and_then(|cm| {
                    let mut out = LRESULT(0);
                    cm.HandleMenuMsg2(msg, wp, lp, Some(&mut out))
                        .ok()
                        .map(|_| out)
                })
            });
            if let Some(r) = handled {
                return r;
            }
        }
        DefWindowProcW(w, msg, wp, lp)
    }

    fn helper_window() -> windows::core::Result<HWND> {
        static CLASS: std::sync::Once = std::sync::Once::new();
        let class = windows::core::w!("QuiverMenuHost");
        unsafe {
            let inst = GetModuleHandleW(None)?;
            CLASS.call_once(|| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(menu_proc),
                    hInstance: inst.into(),
                    lpszClassName: class,
                    ..Default::default()
                };
                RegisterClassW(&wc);
            });
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(inst.into()),
                None,
            )
        }
    }

    /// Shows Explorer's own right-click menu for items that share one folder.
    ///
    /// The menu runs its own modal loop, so it gets a thread and window of its own;
    /// running it on the UI thread stalls the app's drawing and freezes the window.
    pub fn context_menu(
        _h: isize,
        paths: Vec<PathBuf>,
        done: impl FnOnce(MenuResult) + Send + 'static,
    ) {
        std::thread::spawn(move || {
            let r = unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                show_menu(&paths)
            };
            done(r.unwrap_or(MenuResult::Done));
        });
    }

    unsafe fn show_menu(paths: &[PathBuf]) -> windows::core::Result<MenuResult> {
        let owner = helper_window()?;
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        let result = (|| {
            for p in paths {
                let mut pidl = std::ptr::null_mut();
                SHParseDisplayName(PCWSTR(wide(p).as_ptr()), None, &mut pidl, 0, None)?;
                pidls.push(pidl);
            }
            let mut children: Vec<*const ITEMIDLIST> = Vec::new();
            let mut folder: Option<IShellFolder> = None;
            for &pidl in &pidls {
                let mut child = std::ptr::null_mut();
                let f: IShellFolder = SHBindToParent(pidl, Some(&mut child))?;
                folder.get_or_insert(f);
                children.push(child);
            }
            let folder = folder.ok_or(windows::core::Error::from(E_FAIL))?;
            let cm: IContextMenu = folder.GetUIObjectOf(owner, &children, None)?;

            let menu = CreatePopupMenu()?;
            let shift = GetKeyState(0x10) < 0;
            let flags = CMF_NORMAL
                | CMF_EXPLORE
                | CMF_CANRENAME
                | if shift { CMF_EXTENDEDVERBS } else { 0 };
            cm.QueryContextMenu(menu, 0, 1, 0x7FFF, flags).ok()?;

            let host = owner;
            ACTIVE_MENU.with(|m| *m.borrow_mut() = cm.cast::<IContextMenu3>().ok());
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(host);
            let cmd = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
                pt.x,
                pt.y,
                host,
                None,
            )
            .0 as u32;
            // Lets the menu close properly the next time (documented TrackPopupMenu quirk).
            let _ = PostMessageW(Some(host), WM_NULL, WPARAM(0), LPARAM(0));
            ACTIVE_MENU.with(|m| *m.borrow_mut() = None);

            let mut outcome = MenuResult::Done;
            if cmd > 0 {
                let mut verb = [0u8; 64];
                let _ = cm.GetCommandString(
                    (cmd - 1) as usize,
                    GCS_VERBA,
                    None,
                    PSTR(verb.as_mut_ptr()),
                    verb.len() as u32,
                );
                let verb = String::from_utf8_lossy(
                    &verb[..verb.iter().position(|&b| b == 0).unwrap_or(0)],
                )
                .to_lowercase();
                if verb == "rename" {
                    outcome = MenuResult::Rename;
                } else {
                    let info = CMINVOKECOMMANDINFOEX {
                        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                        fMask: 0x4000 | CMIC_MASK_PTINVOKE, // CMIC_MASK_UNICODE
                        hwnd: owner,
                        lpVerb: PCSTR((cmd - 1) as usize as *const u8),
                        lpVerbW: PCWSTR((cmd - 1) as usize as *const u16),
                        nShow: SW_SHOWNORMAL.0,
                        ptInvoke: pt,
                        ..Default::default()
                    };
                    let _ = cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO);
                }
            }
            let _ = DestroyMenu(menu);
            Ok(outcome)
        })();
        let _ = DestroyWindow(owner);
        for p in pidls {
            CoTaskMemFree(Some(p as *const c_void));
        }
        result
    }

    // ---------- copy, move, delete, rename through the shell ----------

    pub fn run_op(h: isize, op: FileOp, done: impl FnOnce(Result<(), String>) + Send + 'static) {
        std::thread::spawn(move || {
            let r = unsafe { perform(hwnd(h), op) }.map_err(|e| e.message().to_string());
            done(r);
        });
    }

    unsafe fn item(p: &Path) -> windows::core::Result<IShellItem> {
        SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None)
    }

    unsafe fn perform(owner: HWND, op: FileOp) -> windows::core::Result<()> {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let fo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        fo.SetOwnerWindow(owner)?;
        let mut flags = FOF_ALLOWUNDO.0 | FOF_NOCONFIRMMKDIR.0 | FOFX_ADDUNDORECORD.0;
        match op {
            FileOp::Copy(src, dst) | FileOp::Move(src, dst)
                if src.is_empty() || dst.as_os_str().is_empty() =>
            {
                return Ok(());
            }
            FileOp::Copy(src, dst) => {
                let d = item(&dst)?;
                for s in &src {
                    fo.CopyItem(&item(s)?, &d, PCWSTR::null(), None)?;
                }
                // Pasting into the same folder makes "name - Copy" like Explorer does.
                flags |= FOF_RENAMEONCOLLISION.0
                    * src.iter().all(|s| s.parent() == Some(dst.as_path())) as u32;
            }
            FileOp::Move(src, dst) => {
                let d = item(&dst)?;
                for s in &src {
                    fo.MoveItem(&item(s)?, &d, PCWSTR::null(), None)?;
                }
            }
            FileOp::Delete(src, permanent) => {
                if permanent {
                    flags &= !FOF_ALLOWUNDO.0;
                } else {
                    flags |= FOFX_RECYCLEONDELETE.0;
                }
                for s in &src {
                    fo.DeleteItem(&item(s)?, None)?;
                }
            }
            FileOp::Rename(src, name) => {
                fo.RenameItem(&item(&src)?, &HSTRING::from(name), None)?;
            }
        }
        fo.SetOperationFlags(FILEOPERATION_FLAGS(flags))?;
        fo.PerformOperations()
    }

    // ---------- clipboard, shared with Explorer ----------

    fn drop_effect_format() -> u32 {
        unsafe { RegisterClipboardFormatW(windows::core::w!("Preferred DropEffect")) }
    }

    unsafe fn global_with(bytes: &[u8]) -> Option<HANDLE> {
        let g = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(g);
        Some(HANDLE(g.0))
    }

    pub fn set_clipboard(paths: &[PathBuf], cut: bool) {
        // DROPFILES header followed by a double-null-terminated wide string list.
        let mut data: Vec<u8> = Vec::new();
        data.extend_from_slice(&20u32.to_le_bytes()); // pFiles
        data.extend_from_slice(&[0u8; 8]); // pt
        data.extend_from_slice(&0u32.to_le_bytes()); // fNC
        data.extend_from_slice(&1u32.to_le_bytes()); // fWide
        for p in paths {
            for u in wide(p) {
                data.extend_from_slice(&u.to_le_bytes());
            }
        }
        data.extend_from_slice(&[0, 0]);
        let effect: u32 = if cut { 2 } else { 1 };
        unsafe {
            if OpenClipboard(None).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            if let Some(h) = global_with(&data) {
                let _ = SetClipboardData(CF_HDROP, Some(h));
            }
            if let Some(h) = global_with(&effect.to_le_bytes()) {
                let _ = SetClipboardData(drop_effect_format(), Some(h));
            }
            let _ = CloseClipboard();
        }
    }

    pub fn get_clipboard() -> Option<(Vec<PathBuf>, bool)> {
        unsafe {
            OpenClipboard(None).ok()?;
            let out = (|| {
                let h = GetClipboardData(CF_HDROP).ok()?;
                let drop = HDROP(h.0);
                let count = DragQueryFileW(drop, u32::MAX, None);
                let mut files = Vec::new();
                for i in 0..count {
                    let len = DragQueryFileW(drop, i, None) as usize;
                    let mut buf = vec![0u16; len + 1];
                    DragQueryFileW(drop, i, Some(&mut buf));
                    files.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
                }
                let cut = GetClipboardData(drop_effect_format())
                    .ok()
                    .is_some_and(|e| {
                        let p = GlobalLock(HGLOBAL(e.0)) as *const u32;
                        let v = if p.is_null() { 0 } else { *p };
                        let _ = GlobalUnlock(HGLOBAL(e.0));
                        v & 2 != 0
                    });
                Some((files, cut))
            })();
            let _ = CloseClipboard();
            out
        }
    }

    /// egui does not report Ctrl+V when the clipboard holds files rather than text.
    pub fn paste_keys_down() -> bool {
        unsafe { GetKeyState(0x11) < 0 && GetKeyState(0x56) < 0 }
    }

    // ---------- thumbnails ----------

    /// Thumbnail (or the shell icon when a file has none) as RGBA pixels.
    pub fn thumbnail(path: &Path, size: u32) -> Option<Thumb> {
        use windows::Win32::Graphics::Gdi::*;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let f: IShellItemImageFactory =
                SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
            let hbm = f
                .GetImage(
                    SIZE {
                        cx: size as i32,
                        cy: size as i32,
                    },
                    SIIGBF_BIGGERSIZEOK,
                )
                .ok()?;
            let mut bm = BITMAP::default();
            GetObjectW(
                hbm.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut c_void),
            );
            let (w, h) = (
                bm.bmWidth.max(0) as usize,
                bm.bmHeight.unsigned_abs() as usize,
            );
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; w * h * 4];
            let dc = GetDC(None);
            let lines = GetDIBits(
                dc,
                hbm,
                0,
                h as u32,
                Some(px.as_mut_ptr() as *mut c_void),
                &mut info,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, dc);
            let _ = DeleteObject(hbm.into());
            if lines == 0 || w == 0 {
                return None;
            }
            let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
            for p in px.chunks_exact_mut(4) {
                p.swap(0, 2);
                if !has_alpha {
                    p[3] = 255;
                }
            }
            Some(Thumb { w, h, rgba: px })
        }
    }

    // ---------- drag files out ----------

    /// Starts a shell drag with the given items on a worker thread, then calls `done`.
    pub fn drag_out(h: isize, paths: Vec<PathBuf>, done: impl FnOnce() + Send + 'static) {
        use windows::Win32::System::Ole::{
            OleInitialize, OleUninitialize, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
        };
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        let ui_thread = unsafe { GetWindowThreadProcessId(hwnd(h), None) };
        std::thread::spawn(move || unsafe {
            let _ = OleInitialize(None);
            // Share mouse state with the UI thread so the drag sees the button that is held down.
            let me = GetCurrentThreadId();
            let _ = AttachThreadInput(me, ui_thread, true);
            let mut pidls = Vec::new();
            let _ = (|| -> windows::core::Result<()> {
                let mut children: Vec<*const ITEMIDLIST> = Vec::new();
                let mut folder: Option<IShellFolder> = None;
                for p in &paths {
                    let mut pidl = std::ptr::null_mut();
                    SHParseDisplayName(PCWSTR(wide(p).as_ptr()), None, &mut pidl, 0, None)?;
                    pidls.push(pidl);
                    let mut child = std::ptr::null_mut();
                    let f: IShellFolder = SHBindToParent(pidl, Some(&mut child))?;
                    folder.get_or_insert(f);
                    children.push(child);
                }
                let folder = folder.ok_or(windows::core::Error::from(E_FAIL))?;
                let data: windows::Win32::System::Com::IDataObject =
                    folder.GetUIObjectOf(HWND::default(), &children, None)?;
                SHDoDragDrop(
                    None,
                    &data,
                    None,
                    DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
                )?;
                Ok(())
            })();
            for p in pidls {
                CoTaskMemFree(Some(p as *const c_void));
            }
            let _ = AttachThreadInput(me, ui_thread, false);
            OleUninitialize();
            done();
        });
    }

    // ---------- recycle bin ----------

    pub fn recycle_bin() -> (u64, u64) {
        let mut info = SHQUERYRBINFO {
            cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let _ = SHQueryRecycleBinW(PCWSTR::null(), &mut info);
        }
        (info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64)
    }

    pub fn empty_recycle_bin() {
        unsafe {
            let _ = SHEmptyRecycleBinW(
                None,
                PCWSTR::null(),
                SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
            );
        }
    }

    pub fn open_url(url: &str) {
        unsafe {
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &HSTRING::from(url),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn sha256(data: &[u8]) -> [u8; 32] {
        use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
        let mut out = [0u8; 32];
        unsafe {
            let _ = BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out);
        }
        out
    }

    /// Runs a console tool without flashing a window.
    pub fn quiet(cmd: &mut std::process::Command) -> &mut std::process::Command {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
    }
}

#[cfg(not(windows))]
mod other {
    use super::*;

    pub fn init() {}

    pub fn drives() -> Vec<Drive> {
        vec![Drive {
            path: "/".into(),
            label: "File system (/)".into(),
            total: 0,
            free: 0,
        }]
    }

    pub fn quick_folders() -> Vec<(String, PathBuf)> {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()));
        let mut v = vec![("Home".to_string(), home.clone())];
        for n in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Music",
            "Videos",
        ] {
            if home.join(n).is_dir() {
                v.push((n.to_string(), home.join(n)));
            }
        }
        v
    }

    pub fn index_roots() -> Vec<PathBuf> {
        vec![PathBuf::from(
            std::env::var("HOME").unwrap_or_else(|_| "/".into()),
        )]
    }

    pub fn skip_when_walking(p: &Path) -> bool {
        ["/proc", "/sys", "/dev", "/run"]
            .iter()
            .any(|s| p == Path::new(s))
    }

    pub fn mft_enumerate(_: &Path, _: &mut Index, _: u32, _: &AtomicUsize) -> Result<(), ()> {
        Err(())
    }

    pub fn open(_: isize, path: &Path) {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }

    pub fn properties(_: isize, _: &Path) {}

    pub fn open_terminal(path: &Path) {
        let _ = std::process::Command::new("x-terminal-emulator")
            .current_dir(path)
            .spawn();
    }

    pub fn context_menu(_: isize, _: Vec<PathBuf>, done: impl FnOnce(MenuResult) + Send + 'static) {
        done(MenuResult::Done)
    }

    pub fn run_op(_: isize, op: FileOp, done: impl FnOnce(Result<(), String>) + Send + 'static) {
        std::thread::spawn(move || {
            let r = match op {
                FileOp::Copy(src, dst) => src.iter().try_for_each(|s| {
                    std::fs::copy(s, dst.join(s.file_name().unwrap_or_default())).map(|_| ())
                }),
                FileOp::Move(src, dst) => src.iter().try_for_each(|s| {
                    std::fs::rename(s, dst.join(s.file_name().unwrap_or_default()))
                }),
                FileOp::Delete(src, _) => src.iter().try_for_each(|s| {
                    if s.is_dir() {
                        std::fs::remove_dir_all(s)
                    } else {
                        std::fs::remove_file(s)
                    }
                }),
                FileOp::Rename(src, name) => std::fs::rename(&src, src.with_file_name(name)),
            };
            done(r.map_err(|e| e.to_string()));
        });
    }

    pub fn set_clipboard(_: &[PathBuf], _: bool) {}

    pub fn get_clipboard() -> Option<(Vec<PathBuf>, bool)> {
        None
    }

    pub fn paste_keys_down() -> bool {
        false
    }

    pub fn thumbnail(_: &Path, _: u32) -> Option<Thumb> {
        None
    }

    pub fn drag_out(_: isize, _: Vec<PathBuf>, done: impl FnOnce() + Send + 'static) {
        done()
    }

    pub fn recycle_bin() -> (u64, u64) {
        (0, 0)
    }

    pub fn empty_recycle_bin() {}

    pub fn open_url(url: &str) {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }

    pub fn sha256(_: &[u8]) -> [u8; 32] {
        [0; 32]
    }

    pub fn quiet(cmd: &mut std::process::Command) -> &mut std::process::Command {
        cmd
    }
}
