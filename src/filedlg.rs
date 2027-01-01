//! Native file dialogs. Windows uses the Win32 APIs directly; Linux uses the
//! desktop file chooser portal. The dialogs block, so callers run them on a
//! helper thread and report the result back through the normal message pump.

use std::path::PathBuf;

/// Ask the user for a `.cbz`/`.zip` file. Returns `None` when cancelled.
pub fn pick_cbz() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        imp::pick(&[
            ("Comic archives (*.cbz;*.zip)", "*.cbz;*.zip"),
            ("All files (*.*)", "*.*"),
        ])
    }
    #[cfg(target_os = "linux")]
    {
        rfd::FileDialog::new()
            .add_filter("Comic archives", &["cbz", "zip"])
            .pick_file()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

/// Ask the user for a folder to search recursively for `.cbz`/`.zip` files.
pub fn pick_cbz_folder() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        imp::pick_folder("Choose a folder to search for comic archives")
    }
    #[cfg(target_os = "linux")]
    {
        rfd::FileDialog::new()
            .set_title("Choose a folder to search for comic archives")
            .pick_folder()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

/// Ask the user for a folder to scan for manga folders. `None` when cancelled.
pub fn pick_folder() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        imp::pick_folder("Choose a folder to scan for manga")
    }
    #[cfg(target_os = "linux")]
    {
        rfd::FileDialog::new()
            .set_title("Choose a folder to scan for manga")
            .pick_folder()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: *mut core::ffi::c_void,
        h_instance: *mut core::ffi::c_void,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *mut core::ffi::c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut core::ffi::c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    // OPENFILENAMEW is 152 bytes on 64-bit Windows; a wrong size makes
    // GetOpenFileNameW reject the call.
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<OpenFileNameW>() == 152);

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> *mut core::ffi::c_void;
    }

    #[repr(C)]
    struct BrowseInfoW {
        hwnd_owner: *mut core::ffi::c_void,
        pidl_root: *const core::ffi::c_void,
        psz_display_name: *mut u16,
        lpsz_title: *const u16,
        ul_flags: u32,
        lpfn: *mut core::ffi::c_void,
        l_param: isize,
        i_image: i32,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHBrowseForFolderW(lpbi: *mut BrowseInfoW) -> *mut core::ffi::c_void;
        fn SHGetPathFromIDListW(pidl: *const core::ffi::c_void, path: *mut u16) -> i32;
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut core::ffi::c_void, coinit: u32) -> i32;
        fn CoUninitialize();
        fn CoTaskMemFree(pv: *mut core::ffi::c_void);
    }

    /// Native folder picker (SHBrowseForFolderW). Runs blocking, so callers
    /// execute it on a helper thread.
    pub fn pick_folder(title: &str) -> Option<PathBuf> {
        const BIF_RETURNONLYFSDIRS: u32 = 0x0000_0001;
        const BIF_EDITBOX: u32 = 0x0000_0010;
        const BIF_NEWDIALOGSTYLE: u32 = 0x0000_0040;
        let title_w = wide(title);
        let mut display = [0u16; 512];
        let owner = unsafe { GetForegroundWindow() };
        let mut bi = BrowseInfoW {
            hwnd_owner: owner,
            pidl_root: std::ptr::null(),
            psz_display_name: display.as_mut_ptr(),
            lpsz_title: title_w.as_ptr(),
            ul_flags: BIF_RETURNONLYFSDIRS | BIF_EDITBOX | BIF_NEWDIALOGSTYLE,
            lpfn: std::ptr::null_mut(),
            l_param: 0,
            i_image: 0,
        };
        // SAFETY: all pointers reference live, NUL-terminated buffers for the
        // duration of the call; the returned PIDL is freed with CoTaskMemFree.
        unsafe {
            let com = CoInitializeEx(std::ptr::null_mut(), 0x2);
            let pidl = SHBrowseForFolderW(&mut bi);
            if pidl.is_null() {
                if com >= 0 {
                    CoUninitialize();
                }
                return None;
            }
            let mut path = [0u16; 32768];
            let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr());
            CoTaskMemFree(pidl);
            if com >= 0 {
                CoUninitialize();
            }
            if ok == 0 {
                return None;
            }
            let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
            let text = String::from_utf16_lossy(&path[..end]);
            if text.is_empty() {
                None
            } else {
                Some(PathBuf::from(text))
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn pick(patterns: &[(&str, &str)]) -> Option<PathBuf> {
        const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
        const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
        const OFN_EXPLORER: u32 = 0x0008_0000;
        const OFN_NOCHANGEDIR: u32 = 0x0000_0008;

        let mut filter = String::new();
        for (label, pattern) in patterns {
            filter.push_str(label);
            filter.push('\0');
            filter.push_str(pattern);
            filter.push('\0');
        }
        filter.push('\0');
        let filter_w: Vec<u16> = filter.encode_utf16().collect();
        let title = wide("Add a comic book to the offline library");
        let def_ext = wide("cbz");

        let mut file = [0u16; 4096];
        // SAFETY: returns the active top-level window handle or null.
        let owner = unsafe { GetForegroundWindow() };
        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: owner,
            h_instance: std::ptr::null_mut(),
            lpstr_filter: filter_w.as_ptr(),
            lpstr_custom_filter: std::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file.as_mut_ptr(),
            n_max_file: file.len() as u32,
            lpstr_file_title: std::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: std::ptr::null(),
            lpstr_title: title.as_ptr(),
            flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: def_ext.as_ptr(),
            l_cust_data: 0,
            lpfn_hook: std::ptr::null_mut(),
            lp_template_name: std::ptr::null(),
            pv_reserved: std::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };

        // SAFETY: `ofn` points at live, NUL-terminated buffers that stay in scope
        // for the whole call, and the struct matches the Win32 layout.
        let ok = unsafe { GetOpenFileNameW(&mut ofn) };
        if ok == 0 {
            return None;
        }
        let end = file.iter().position(|&c| c == 0).unwrap_or(file.len());
        let path = String::from_utf16_lossy(&file[..end]);
        if path.is_empty() {
            None
        } else {
            Some(PathBuf::from(path))
        }
    }
}
