//! Custom URL scheme (`githedgehog://`) registration & foreground window activation.
//!
//! - On Windows, registers `HKCU\Software\Classes\githedgehog` (no Administrator rights required).
//! - When launched with a `githedgehog://...` argument while an existing GitHedgehog window
//!   is already running, restores & focuses the existing window and returns `true` so the
//!   secondary process exits cleanly without opening a duplicate window.

/// Returns `true` if the current process was launched via a `githedgehog://` deep link
/// and successfully handed focus off to an already-running GitHedgehog window.
pub fn handle_deeplink_handoff() -> bool {
    let has_deeplink = std::env::args().skip(1).any(|arg| {
        arg.get(..14)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("githedgehog://"))
    });
    if !has_deeplink {
        return false;
    }
    focus_existing_app_window()
}

/// Registers the `githedgehog://` custom URL scheme for the current user (Windows HKCU).
/// Skipped in debug builds so local dev runs do not hijack an installed binary's handler.
/// On macOS (`Info.plist`) and Linux (`.desktop`), scheme registration is handled by app packaging.
pub fn register_url_scheme() {
    #[cfg(all(target_os = "windows", not(debug_assertions)))]
    windows_impl::register_hkcu_scheme();
}

/// Brings an existing `GitHedgehog` window to the foreground (restoring it if minimized).
/// Returns `true` if a running `GitHedgehog` window was found.
pub fn focus_existing_app_window() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows_impl::focus_window()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

#[cfg(target_os = "windows")]
mod windows_impl {
    #[cfg(not(debug_assertions))]
    use std::ffi::OsStr;
    #[cfg(not(debug_assertions))]
    use std::os::windows::ffi::OsStrExt;
    #[cfg(not(debug_assertions))]
    use std::ptr::null;
    use std::ptr::null_mut;

    type Hwnd = *mut core::ffi::c_void;
    #[cfg(not(debug_assertions))]
    type Hkey = *mut core::ffi::c_void;
    type Dword = u32;
    type Bool = i32;

    #[cfg(not(debug_assertions))]
    const HKEY_CURRENT_USER: Hkey = 0x8000_0001usize as Hkey;
    #[cfg(not(debug_assertions))]
    const HKEY_LOCAL_MACHINE: Hkey = 0x8000_0002usize as Hkey;
    #[cfg(not(debug_assertions))]
    const KEY_READ: Dword = 0x0002_0019;
    #[cfg(not(debug_assertions))]
    const KEY_WRITE: Dword = 0x0002_0006;
    #[cfg(not(debug_assertions))]
    const REG_SZ: Dword = 1;
    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;
    const HWND_TOPMOST: Hwnd = (-1isize) as Hwnd;
    const HWND_NOTOPMOST: Hwnd = (-2isize) as Hwnd;
    const SWP_NOMOVE: Dword = 0x0002;
    const SWP_NOSIZE: Dword = 0x0001;
    const SWP_SHOWWINDOW: Dword = 0x0040;

    type Lparam = isize;
    type EnumWindowsProc = unsafe extern "system" fn(Hwnd, Lparam) -> Bool;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(lp_enum_func: EnumWindowsProc, l_param: Lparam) -> Bool;
        fn IsWindowVisible(h_wnd: Hwnd) -> Bool;
        fn IsIconic(h_wnd: Hwnd) -> Bool;
        fn ShowWindow(h_wnd: Hwnd, n_cmd_show: i32) -> Bool;
        fn SetForegroundWindow(h_wnd: Hwnd) -> Bool;
        fn BringWindowToTop(h_wnd: Hwnd) -> Bool;
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindowThreadProcessId(h_wnd: Hwnd, lpdw_process_id: *mut Dword) -> Dword;
        fn AttachThreadInput(id_attach: Dword, id_attach_to: Dword, f_attach: Bool) -> Bool;
        fn SetWindowPos(
            h_wnd: Hwnd,
            h_wnd_insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: Dword,
        ) -> Bool;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> Dword;
    }

    #[cfg(not(debug_assertions))]
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            h_key: Hkey,
            lp_sub_key: *const u16,
            ul_options: Dword,
            sam_desired: Dword,
            phk_result: *mut Hkey,
        ) -> i32;
        fn RegQueryValueExW(
            h_key: Hkey,
            lp_value_name: *const u16,
            lp_reserved: *mut Dword,
            lp_type: *mut Dword,
            lp_data: *mut u8,
            lpcb_data: *mut Dword,
        ) -> i32;
        fn RegCreateKeyExW(
            h_key: Hkey,
            lp_sub_key: *const u16,
            reserved: Dword,
            lp_class: *const u16,
            dw_options: Dword,
            sam_desired: Dword,
            lp_security_attributes: *const core::ffi::c_void,
            phk_result: *mut Hkey,
            lpdw_disposition: *mut Dword,
        ) -> i32;
        fn RegSetValueExW(
            h_key: Hkey,
            lp_value_name: *const u16,
            reserved: Dword,
            dw_type: Dword,
            lp_data: *const u8,
            cb_data: Dword,
        ) -> i32;
        fn RegCloseKey(h_key: Hkey) -> i32;
    }

    #[cfg(not(debug_assertions))]
    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    #[cfg(not(debug_assertions))]
    fn read_hklm_reg_sz(subkey: &str) -> Option<String> {
        let subkey_w = to_wide(subkey);
        let mut hkey: Hkey = null_mut();
        let rc = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != 0 || hkey.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut byte_len = (buf.len() * 2) as Dword;
        let mut val_type: Dword = 0;
        let qrc = unsafe {
            RegQueryValueExW(
                hkey,
                null(),
                null_mut(),
                &mut val_type,
                buf.as_mut_ptr() as *mut u8,
                &mut byte_len,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        if qrc != 0 || val_type != REG_SZ || byte_len < 2 {
            return None;
        }
        let u16_len = (byte_len as usize / 2).min(buf.len());
        let slice = &buf[..u16_len];
        let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
        Some(String::from_utf16_lossy(trimmed))
    }

    #[cfg(not(debug_assertions))]
    fn set_reg_sz(subkey: &str, value_name: Option<&str>, data: &str) {
        let subkey_w = to_wide(subkey);
        let mut hkey: Hkey = null_mut();
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey_w.as_ptr(),
                0,
                null(),
                0,
                KEY_WRITE,
                null(),
                &mut hkey,
                null_mut(),
            )
        };
        if rc != 0 || hkey.is_null() {
            return;
        }
        let val_w = value_name.map(to_wide);
        let val_ptr = val_w.as_ref().map_or(null(), |v| v.as_ptr());
        let data_w = to_wide(data);
        let byte_len = (data_w.len() * 2) as Dword;
        unsafe {
            RegSetValueExW(hkey, val_ptr, 0, REG_SZ, data_w.as_ptr() as *const u8, byte_len);
            RegCloseKey(hkey);
        }
    }

    #[cfg(not(debug_assertions))]
    pub fn register_hkcu_scheme() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let exe_str = exe.display().to_string();
        let expected_cmd = format!("\"{exe_str}\" \"%1\"");
        // If an all-users installer already registered this executable under HKLM, avoid writing a
        // shadowing HKCU override that would outlive an all-users uninstall.
        if let Some(hklm_cmd) = read_hklm_reg_sz(r"Software\Classes\githedgehog\shell\open\command")
            && hklm_cmd.eq_ignore_ascii_case(&expected_cmd)
        {
            return;
        }
        set_reg_sz(r"Software\Classes\githedgehog", None, "URL:GitHedgehog Protocol");
        set_reg_sz(r"Software\Classes\githedgehog", Some("URL Protocol"), "");
        set_reg_sz(
            r"Software\Classes\githedgehog\DefaultIcon",
            None,
            &format!("\"{exe_str}\",0"),
        );
        set_reg_sz(
            r"Software\Classes\githedgehog\shell\open\command",
            None,
            &expected_cmd,
        );
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(dw_desired_access: Dword, b_inherit_handle: Bool, dw_process_id: Dword) -> Hwnd;
        fn QueryFullProcessImageNameW(
            h_process: Hwnd,
            dw_flags: Dword,
            lp_exe_name: *mut u16,
            lpdw_size: *mut Dword,
        ) -> Bool;
        fn CloseHandle(h_object: Hwnd) -> Bool;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: Dword = 0x1000;

    fn is_hedgehog_window(hwnd: Hwnd) -> bool {
        let mut pid: Dword = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if pid == 0 {
            return false;
        }
        let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if proc_handle.is_null() {
            return false;
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as Dword;
        let ok = unsafe { QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &mut len) };
        unsafe {
            CloseHandle(proc_handle);
        }
        if ok == 0 || len == 0 {
            return false;
        }
        let exe_path = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
        exe_path.ends_with("\\git-hedgehog.exe") || exe_path.ends_with("/git-hedgehog.exe")
    }

    unsafe extern "system" fn find_hedgehog_enum_proc(hwnd: Hwnd, lparam: Lparam) -> Bool {
        if unsafe { IsWindowVisible(hwnd) } != 0 && is_hedgehog_window(hwnd) {
            let slot = lparam as *mut Hwnd;
            if !slot.is_null() {
                unsafe {
                    *slot = hwnd;
                }
            }
            return 0; // Stop enumerating
        }
        1
    }

    pub fn focus_window() -> bool {
        let mut hwnd: Hwnd = null_mut();
        unsafe {
            EnumWindows(find_hedgehog_enum_proc, (&mut hwnd as *mut Hwnd) as Lparam);
        }
        if hwnd.is_null() {
            return false;
        }

        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }

            let fg = GetForegroundWindow();
            let fg_tid = if !fg.is_null() {
                GetWindowThreadProcessId(fg, null_mut())
            } else {
                0
            };
            let cur_tid = GetCurrentThreadId();
            let target_tid = GetWindowThreadProcessId(hwnd, null_mut());

            let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, 1) != 0;

            // Momentarily toggle topmost so Windows reliably surfaces the window above the browser
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);

            if attached_target {
                AttachThreadInput(cur_tid, target_tid, 0);
            }
            if attached_fg {
                AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }
        true
    }
}
