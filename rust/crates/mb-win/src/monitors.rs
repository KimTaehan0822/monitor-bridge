//! Physical-pixel monitor list (C# `MonitorEnumerator`). The process must be Per-Monitor DPI aware v2
//! (the app manifest does that); otherwise Windows reports scaled sizes.

use crate::sys::*;
use mb_core::layout::monitor_info::MonitorInfo;

/// This PC's id on the shared desktop: the NetBIOS name, as C# `Environment.MachineName`.
pub fn computer_name() -> String {
    let mut buf = [0u16; 64];
    let mut len = buf.len() as u32;
    if unsafe { GetComputerNameW(buf.as_mut_ptr(), &mut len) } == 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

/// Read-only: lists monitors ordered by position, like the C# build.
pub fn get(pc_id: &str) -> Vec<MonitorInfo> {
    struct Ctx {
        pc_id: String,
        list: Vec<MonitorInfo>,
    }
    unsafe extern "system" fn each(h: isize, _dc: isize, _r: *mut RECT, data: isize) -> i32 {
        let ctx = &mut *(data as *mut Ctx);
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.cb_size = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(h, &mut info) == 0 {
            return 1;
        }
        let (mut dx, mut dy) = (0u32, 0u32);
        // MDT_EFFECTIVE_DPI = 0
        let scale = if GetDpiForMonitor(h, 0, &mut dx, &mut dy) == 0 { dx as f64 / 96.0 } else { 1.0 };
        let end = info.device.iter().position(|&c| c == 0).unwrap_or(info.device.len());
        let r = info.rc_monitor;
        ctx.list.push(MonitorInfo {
            pc_id: ctx.pc_id.clone(),
            device_name: String::from_utf16_lossy(&info.device[..end]),
            width: r.right - r.left,
            height: r.bottom - r.top,
            os_x: r.left,
            os_y: r.top,
            scale,
        });
        1
    }
    let mut ctx = Ctx { pc_id: pc_id.to_string(), list: Vec::new() };
    unsafe { EnumDisplayMonitors(0, std::ptr::null(), each, &mut ctx as *mut Ctx as isize) };
    ctx.list.sort_by_key(|m| (m.os_x, m.os_y));
    ctx.list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_name_is_the_machine_name() {
        let n = computer_name();
        assert!(!n.is_empty());
        if let Ok(env) = std::env::var("COMPUTERNAME") {
            assert!(n.eq_ignore_ascii_case(&env));
        }
    }

    #[test]
    fn lists_this_pc() {
        let m = get("TEST");
        assert!(!m.is_empty());
        assert!(m.iter().all(|m| m.width > 0 && m.height > 0 && m.scale > 0.0 && m.pc_id == "TEST" && !m.device_name.is_empty()));
    }
}
