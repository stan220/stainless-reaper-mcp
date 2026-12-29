use serde::Serialize;

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct ModalDialogInfo {
    pub title: String,
    pub class_name: String,
    pub buttons: Vec<String>,
    pub pid: u32,
    #[serde(default)]
    pub message_text: String,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::ModalDialogInfo;
    use std::ffi::c_void;

    type Handle = *mut c_void;
    type Hwnd = *mut c_void;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> Handle;
        fn Process32FirstW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> Handle;
        fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut u32) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(
            lp_enum_func: Option<extern "system" fn(Hwnd, isize) -> i32>,
            lparam: isize,
        ) -> i32;
        fn EnumChildWindows(
            h_wnd_parent: Hwnd,
            lp_enum_func: Option<extern "system" fn(Hwnd, isize) -> i32>,
            lparam: isize,
        ) -> i32;
        fn IsWindowVisible(h_wnd: Hwnd) -> i32;
        fn GetWindowThreadProcessId(h_wnd: Hwnd, lpdw_process_id: *mut u32) -> u32;
        fn GetWindowTextW(h_wnd: Hwnd, lp_string: *mut u16, n_max_count: i32) -> i32;
        fn GetClassNameW(h_wnd: Hwnd, lp_class_name: *mut u16, n_max_count: i32) -> i32;
        fn GetWindowLongW(h_wnd: Hwnd, n_index: i32) -> i32;
        fn PostMessageW(h_wnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    fn wide_to_string(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    pub fn process_is_running(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut exit_code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut exit_code);
            CloseHandle(handle);
            ok != 0 && exit_code == STILL_ACTIVE
        }
    }

    pub fn process_ids_by_name(exe_name: &str) -> Vec<u32> {
        let mut ids = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap as isize == -1 {
                return ids;
            }
            let mut entry: ProcessEntry32W = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            let want = exe_name.to_ascii_lowercase();
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    let name = wide_to_string(&entry.sz_exe_file).to_ascii_lowercase();
                    if name == want {
                        ids.push(entry.th32_process_id);
                    }
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
        ids
    }

    struct ChildButtons {
        labels: Vec<String>,
    }

    extern "system" fn child_cb(hwnd: Hwnd, lparam: isize) -> i32 {
        if hwnd.is_null() || lparam == 0 {
            return 1;
        }
        let ctx = unsafe { &mut *(lparam as *mut ChildButtons) };
        if ctx.labels.len() >= 24 {
            return 0;
        }
        let mut cls = [0u16; 64];
        let ncls = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32) };
        if ncls <= 0 || !wide_to_string(&cls[..ncls as usize]).eq_ignore_ascii_case("Button") {
            return 1;
        }
        let mut txt = [0u16; 256];
        let ntxt = unsafe { GetWindowTextW(hwnd, txt.as_mut_ptr(), txt.len() as i32) };
        if ntxt > 0 {
            let s = wide_to_string(&txt[..ntxt as usize])
                .trim()
                .replace('&', "");
            if !s.is_empty() {
                ctx.labels.push(s);
            }
        }
        1
    }

    struct ChildStatics {
        texts: Vec<String>,
    }

    extern "system" fn static_cb(hwnd: Hwnd, lparam: isize) -> i32 {
        if hwnd.is_null() || lparam == 0 {
            return 1;
        }
        let ctx = unsafe { &mut *(lparam as *mut ChildStatics) };
        if ctx.texts.len() >= 32 {
            return 0;
        }
        let mut cls = [0u16; 64];
        let ncls = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32) };
        if ncls <= 0 || !wide_to_string(&cls[..ncls as usize]).eq_ignore_ascii_case("Static") {
            return 1;
        }
        let mut txt = [0u16; 2048];
        let ntxt = unsafe { GetWindowTextW(hwnd, txt.as_mut_ptr(), txt.len() as i32) };
        if ntxt > 0 {
            let s = wide_to_string(&txt[..ntxt as usize]).trim().to_string();
            if !s.is_empty() {
                ctx.texts.push(s);
            }
        }
        1
    }

    fn join_message_text(parts: &[String]) -> String {
        let joined = parts.join("\n");
        let mut out: String = joined.chars().take(4000).collect();
        if joined.chars().count() > 4000 {
            out.push_str("...");
        }
        out
    }

    struct TopDialogs<'a> {
        pids: &'a [u32],
        dialogs: Vec<ModalDialogInfo>,
    }

    extern "system" fn top_cb(hwnd: Hwnd, lparam: isize) -> i32 {
        if hwnd.is_null() || lparam == 0 {
            return 1;
        }
        let ctx = unsafe { &mut *(lparam as *mut TopDialogs<'_>) };
        if ctx.dialogs.len() >= 10 {
            return 0;
        }
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if !ctx.pids.contains(&pid) {
            return 1;
        }
        let mut cls = [0u16; 128];
        let ncls = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32) };
        if ncls <= 0 {
            return 1;
        }
        let class_name = wide_to_string(&cls[..ncls as usize]);
        if class_name != "#32770" {
            return 1;
        }
        let mut buttons = ChildButtons { labels: Vec::new() };
        unsafe {
            EnumChildWindows(
                hwnd,
                Some(child_cb),
                (&mut buttons as *mut ChildButtons) as isize,
            );
        }
        if buttons.labels.is_empty() {
            return 1;
        }
        // DS_MODALFRAME marks true modal dialogs; otherwise require standard modal response buttons
        // so non-modal utility dialogs (e.g. the REAPER About/evaluation splash) are not flagged.
        let style = unsafe { GetWindowLongW(hwnd, -16) };
        let has_modal_caption = buttons.labels.iter().any(|b| {
            let bl = b.to_ascii_lowercase();
            bl.starts_with("ok")
                || bl == "cancel"
                || bl == "close"
                || bl == "yes"
                || bl == "no"
                || bl == "save"
                || bl.contains("don't save")
                || bl == "end script"
                || bl == "abort"
                || bl == "ignore"
                || bl == "retry"
        });
        if (style & 0x0020_0000) == 0 && !has_modal_caption {
            return 1;
        }
        let mut txt = [0u16; 512];
        let ntxt = unsafe { GetWindowTextW(hwnd, txt.as_mut_ptr(), txt.len() as i32) };
        let title = if ntxt > 0 {
            wide_to_string(&txt[..ntxt as usize])
        } else {
            "(untitled dialog)".to_string()
        };
        let title_lower = title.to_ascii_lowercase();
        if title_lower.contains("building peaks")
            || title_lower.starts_with("about reaper")
            || buttons
                .labels
                .iter()
                .any(|b| b.eq_ignore_ascii_case("Hide Window"))
        {
            return 1;
        }
        let mut statics = ChildStatics { texts: Vec::new() };
        unsafe {
            EnumChildWindows(
                hwnd,
                Some(static_cb),
                (&mut statics as *mut ChildStatics) as isize,
            );
        }
        let message_text = join_message_text(&statics.texts);
        ctx.dialogs.push(ModalDialogInfo {
            title,
            class_name,
            buttons: buttons.labels,
            pid,
            message_text,
        });
        1
    }

    pub fn find_modal_dialogs(exe_name: &str) -> Vec<ModalDialogInfo> {
        let pids = process_ids_by_name(exe_name);
        if pids.is_empty() {
            return Vec::new();
        }
        let mut ctx = TopDialogs {
            pids: &pids,
            dialogs: Vec::new(),
        };
        unsafe {
            EnumWindows(Some(top_cb), (&mut ctx as *mut TopDialogs<'_>) as isize);
        }
        ctx.dialogs
    }

    pub fn serialize_dialogs(dialogs: &[ModalDialogInfo]) -> serde_json::Value {
        serde_json::to_value(dialogs).unwrap_or_else(|_| serde_json::json!([]))
    }

    struct CloseCtx {
        pids: Vec<u32>,
        needles: Vec<String>,
        closed: usize,
        closed_info: Vec<ModalDialogInfo>,
    }

    extern "system" fn close_cb(hwnd: Hwnd, lparam: isize) -> i32 {
        if hwnd.is_null() || lparam == 0 {
            return 1;
        }
        let ctx = unsafe { &mut *(lparam as *mut CloseCtx) };
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if !ctx.pids.contains(&pid) {
            return 1;
        }
        let mut cls = [0u16; 32];
        let ncls = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32) };
        if ncls <= 0 || !wide_to_string(&cls[..ncls as usize]).eq_ignore_ascii_case("#32770") {
            return 1;
        }
        let mut txt = [0u16; 512];
        let ntxt = unsafe { GetWindowTextW(hwnd, txt.as_mut_ptr(), txt.len() as i32) };
        let title_raw = wide_to_string(&txt[..ntxt.max(0) as usize]);
        let title = title_raw.to_ascii_lowercase();
        if ctx.needles.iter().any(|n| title.contains(n.as_str())) {
            let mut statics = ChildStatics { texts: Vec::new() };
            unsafe {
                EnumChildWindows(
                    hwnd,
                    Some(static_cb),
                    (&mut statics as *mut ChildStatics) as isize,
                );
            }
            ctx.closed_info.push(ModalDialogInfo {
                title: if title_raw.is_empty() { "(untitled dialog)".into() } else { title_raw },
                class_name: wide_to_string(&cls[..ncls as usize]),
                buttons: Vec::new(),
                pid,
                message_text: join_message_text(&statics.texts),
            });
            unsafe {
                PostMessageW(hwnd, 0x0010, 0, 0);
            }
            ctx.closed += 1;
        }
        1
    }

    pub fn close_dialogs_matching(exe_name: &str, needles: &[&str]) -> usize {
        close_dialogs_matching_with_info(exe_name, needles).len()
    }

    pub fn close_dialogs_matching_with_info(exe_name: &str, needles: &[&str]) -> Vec<ModalDialogInfo> {
        let pids = process_ids_by_name(exe_name);
        if pids.is_empty() || needles.is_empty() {
            return Vec::new();
        }
        let mut ctx = CloseCtx {
            pids,
            needles: needles.iter().map(|s| s.to_ascii_lowercase()).collect(),
            closed: 0,
            closed_info: Vec::new(),
        };
        unsafe {
            EnumWindows(Some(close_cb), (&mut ctx as *mut CloseCtx) as isize);
        }
        ctx.closed_info
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::ModalDialogInfo;

    #[cfg(target_os = "linux")]
    pub fn process_is_running(pid: u32) -> bool {
        pid != 0 && std::path::Path::new(&format!("/proc/{pid}")).exists()
    }

    #[cfg(not(target_os = "linux"))]
    pub fn process_is_running(_pid: u32) -> bool {
        true
    }

    pub fn process_ids_by_name(_exe_name: &str) -> Vec<u32> {
        Vec::new()
    }

    pub fn find_modal_dialogs(_exe_name: &str) -> Vec<ModalDialogInfo> {
        Vec::new()
    }

    pub fn serialize_dialogs(dialogs: &[ModalDialogInfo]) -> serde_json::Value {
        serde_json::to_value(dialogs).unwrap_or_else(|_| serde_json::json!([]))
    }

    pub fn close_dialogs_matching(_exe_name: &str, _needles: &[&str]) -> usize {
        0
    }

    pub fn close_dialogs_matching_with_info(_exe_name: &str, _needles: &[&str]) -> Vec<ModalDialogInfo> {
        Vec::new()
    }
}

pub fn process_ids_for_reaper() -> Vec<u32> {
    imp::process_ids_by_name("reaper.exe")
}

pub fn process_is_running(pid: u32) -> bool {
    imp::process_is_running(pid)
}

pub fn find_reaper_modal_dialogs() -> Vec<ModalDialogInfo> {
    imp::find_modal_dialogs("reaper.exe")
}

pub fn modal_dialogs_json(dialogs: &[ModalDialogInfo]) -> serde_json::Value {
    imp::serialize_dialogs(dialogs)
}

/// Send WM_CLOSE to visible modal REAPER dialogs whose title contains any of the substrings (case-insensitive).
pub fn close_modal_dialogs_matching(needles: &[&str]) -> usize {
    imp::close_dialogs_matching("reaper.exe", needles)
}

/// Send WM_CLOSE to matching modal REAPER dialogs and return captured details (title + message_text) before closing.
pub fn close_modal_dialogs_matching_with_info(needles: &[&str]) -> Vec<ModalDialogInfo> {
    imp::close_dialogs_matching_with_info("reaper.exe", needles)
}

#[cfg(test)]
mod tests {
    #[test]
    fn close_modal_matching_is_noop_for_unmatched_titles() {
        let closed = super::close_modal_dialogs_matching(&["definitely-no-such-modal-title-xyz-123"]);
        assert_eq!(closed, 0);
    }

    #[test]
    fn modal_dialog_info_serializes_message_text_and_close_info_matches_helper() {
        let info = super::ModalDialogInfo {
            title: "REAPER".into(),
            class_name: "#32770".into(),
            buttons: vec!["OK".into()],
            pid: 1234,
            message_text: "Serious error while instantiating VST3 plugin".into(),
        };
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(
            v["message_text"],
            "Serious error while instantiating VST3 plugin"
        );
        let arr = super::modal_dialogs_json(std::slice::from_ref(&info));
        assert_eq!(arr[0]["message_text"], v["message_text"]);
        let closed = super::close_modal_dialogs_matching_with_info(&[
            "definitely-no-such-modal-title-xyz-456"
        ]);
        assert!(closed.is_empty());
    }

    #[test]
    fn process_and_modal_enumeration_are_safe_and_serializable() {
        let _pids = super::process_ids_for_reaper();
        let dialogs = super::find_reaper_modal_dialogs();
        let v = super::modal_dialogs_json(&dialogs);
        assert!(v.is_array());
    }
}
