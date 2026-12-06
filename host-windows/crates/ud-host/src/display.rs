//! Finds the target monitor (VDD, legacy UD IDD, a secondary or the primary screen) in the
//! Windows display topology, puts it in "Extend" and sets its mode.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_TYPE,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS, SDC_APPLY,
    SDC_TOPOLOGY_EXTEND,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, DISPLAY_DEVICEW, DISPLAY_DEVICE_PRIMARY_DEVICE,
    DISPLAY_DEVICE_STATE_FLAGS, CDS_UPDATEREGISTRY, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
};

use crate::gpu::wide_to_string;

/// Monitor name in the driver's EDID (driver-idd/UsbDisplayIdd/Edid.h).
pub const MONITOR_NAME: &str = "UD Virtual";

/// The virtual monitor as it is currently part of the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualDisplay {
    /// GDI name of its source, e.g. `\\.\DISPLAY11`.
    pub gdi_name: String,
    /// The source also drives another active monitor (Clone / "Duplicate"): the desktop is
    /// shared with e.g. the laptop panel instead of being an extended screen of its own.
    pub cloned: bool,
}

fn query_active_paths() -> Result<Vec<DISPLAYCONFIG_PATH_INFO>> {
    unsafe {
        // The topology can change between the two calls: retry on ERROR_INSUFFICIENT_BUFFER.
        for _ in 0..5 {
            let (mut np, mut nm) = (0u32, 0u32);
            let rc = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm);
            if rc != ERROR_SUCCESS {
                bail!("GetDisplayConfigBufferSizes: {rc:?}");
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            let rc = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
            if rc == ERROR_SUCCESS {
                paths.truncate(np as usize);
                return Ok(paths);
            }
            if rc != WIN32_ERROR(122) {
                bail!("QueryDisplayConfig: {rc:?}");
            }
        }
        bail!("QueryDisplayConfig: topoloji sürekli değişiyor")
    }
}

/// (friendly monitor name, monitor device path) of the path's target.
fn target_info(path: &DISPLAYCONFIG_PATH_INFO) -> Option<(String, String)> {
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    (unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } == 0)
        .then(|| (wide_to_string(&target.monitorFriendlyDeviceName), wide_to_string(&target.monitorDevicePath)))
}

fn source_gdi_name(path: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };
    (unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } == 0).then(|| wide_to_string(&source.viewGdiDeviceName))
}

/// Monitor device path / friendly name hints of the VirtualDrivers VDD (EDID vendor "MTT").
/// `UD_DISPLAY_MATCH` adds one more (case-insensitive substring of either).
const VDD_HINTS: &[&str] = &["mtt1337", "#mtt", "virtual display driver", "vdd by mtt"];
const DISPLAY_MATCH_ENV: &str = "UD_DISPLAY_MATCH";

/// Whether a target (friendly name, device path) is the VirtualDrivers VDD monitor.
pub fn is_vdd_target(friendly: &str, device_path: &str) -> bool {
    if friendly == MONITOR_NAME {
        return false; // our own legacy IDD
    }
    let (f, p) = (friendly.to_lowercase(), device_path.to_lowercase());
    let extra = std::env::var(DISPLAY_MATCH_ENV).ok().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    VDD_HINTS.iter().copied().chain(extra.as_deref()).any(|h| f.contains(h) || p.contains(h))
}

/// The active virtual monitor of our legacy IDD (`driver-idd`), if any.
pub fn find_virtual_display() -> Result<Option<VirtualDisplay>> {
    find_display(|name, _, _| name == MONITOR_NAME)
}

/// The active VirtualDrivers VDD monitor, if any.
pub fn find_vdd_display() -> Result<Option<VirtualDisplay>> {
    find_display(|name, path, _| is_vdd_target(name, path))
}

/// `true` when `gdi_name` is the VDD monitor or our legacy IDD monitor (not a real screen).
pub fn is_virtual_display(gdi_name: &str) -> bool {
    [find_vdd_display, find_virtual_display]
        .iter()
        .any(|find| find().ok().flatten().is_some_and(|v| v.gdi_name.eq_ignore_ascii_case(gdi_name)))
}

/// GDI name of the primary display (`\\.\DISPLAY1` …).
pub fn primary_gdi_name() -> Option<String> {
    let mut i = 0;
    loop {
        let mut dd = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            return None;
        }
        i += 1;
        if dd.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != DISPLAY_DEVICE_STATE_FLAGS(0) {
            return Some(wide_to_string(&dd.DeviceName));
        }
    }
}

/// An active non-primary monitor (any extended screen, e.g. another vendor's virtual display).
pub fn find_secondary_display() -> Result<Option<VirtualDisplay>> {
    let Some(primary) = primary_gdi_name() else {
        return Ok(None); // cannot tell which one is secondary
    };
    find_display(|name, _, gdi| name != MONITOR_NAME && !gdi.eq_ignore_ascii_case(&primary))
}

/// First active path whose (friendly name, device path, source GDI name) matches.
fn find_display(matches: impl Fn(&str, &str, &str) -> bool) -> Result<Option<VirtualDisplay>> {
    let paths = query_active_paths()?;
    for path in &paths {
        let (Some((name, device_path)), Some(gdi)) = (target_info(path), source_gdi_name(path)) else {
            continue;
        };
        if !matches(&name, &device_path, &gdi) {
            continue;
        }
        let same_source = |p: &&DISPLAYCONFIG_PATH_INFO| {
            p.sourceInfo.adapterId.LowPart == path.sourceInfo.adapterId.LowPart
                && p.sourceInfo.adapterId.HighPart == path.sourceInfo.adapterId.HighPart
                && p.sourceInfo.id == path.sourceInfo.id
        };
        let cloned = paths.iter().filter(same_source).count() > 1;
        return Ok(Some(VirtualDisplay { gdi_name: gdi, cloned }));
    }
    Ok(None)
}

/// Waits until the freshly attached monitor is part of the desktop as an extended screen of its
/// own. Windows often brings a new monitor up in Clone (or leaves it off); then the "Extend"
/// topology is applied, which also restores the layout Windows saved for this monitor set.
pub fn wait_for_extended_display(timeout: Duration) -> Result<String> {
    wait_for_extended(find_virtual_display, timeout, "sanal ekran")
}

/// [`wait_for_extended_display`] for any monitor `find` locates; `label` names it in logs.
pub fn wait_for_extended(
    find: fn() -> Result<Option<VirtualDisplay>>,
    timeout: Duration,
    label: &str,
) -> Result<String> {
    let start = Instant::now();
    let mut extend_applied_at: Option<Instant> = None;
    let mut attempts = 0;
    loop {
        let current = find()?;
        match &current {
            Some(v) if !v.cloned => return Ok(v.gdi_name.clone()),
            _ => {}
        }
        // Give Windows a moment to settle the arrival itself, then (re)apply Extend.
        let settle = if attempts == 0 { Duration::from_millis(700) } else { Duration::from_secs(2) };
        let due = extend_applied_at.map_or(start.elapsed() > settle, |t| t.elapsed() > settle);
        if due && attempts < 3 {
            attempts += 1;
            let state = match &current {
                Some(v) if v.cloned => "klonlanmış (Çoğalt)",
                Some(_) => "genişletilmiş",
                None => "masaüstünde değil",
            };
            log::info!("{label} {state}; 'Genişlet' topolojisi uygulanıyor (deneme {attempts})");
            let rc = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
            if rc != 0 {
                log::warn!("SetDisplayConfig(SDC_TOPOLOGY_EXTEND | SDC_APPLY) = {rc}");
            }
            extend_applied_at = Some(Instant::now());
        }
        if start.elapsed() > timeout {
            return match current {
                // Still usable: stream the shared desktop rather than failing the session.
                Some(v) => {
                    log::warn!("{label} {timeout:?} içinde genişletilemedi; {} paylaşımlı olarak kullanılıyor", v.gdi_name);
                    Ok(v.gdi_name)
                }
                None => bail!("{label} {timeout:?} içinde masaüstünde görünmedi"),
            };
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn current_mode(gdi_name: &str) -> Option<(u32, u32, u32)> {
    let name: Vec<u16> = gdi_name.encode_utf16().chain(Some(0)).collect();
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }
        .as_bool()
        .then_some((dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency))
}

/// Desktop rectangle of a source in virtual-screen pixels: (left, top, width, height).
pub fn desktop_rect(gdi_name: &str) -> Option<(i32, i32, u32, u32)> {
    let name: Vec<u16> = gdi_name.encode_utf16().chain(Some(0)).collect();
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    if !unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
        return None;
    }
    // ENUM_CURRENT_SETTINGS of a display (not a printer) fills the dmPosition variant.
    let pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
    (dm.dmPelsWidth > 0 && dm.dmPelsHeight > 0).then_some((pos.x, pos.y, dm.dmPelsWidth, dm.dmPelsHeight))
}

/// Sets the mode unless it is already active. A needless mode set makes the OS abandon the
/// driver's swap chain (DXGI_ERROR_ACCESS_LOST in the driver) and blanks the screen briefly.
pub fn set_mode(gdi_name: &str, width: u32, height: u32, refresh_hz: u32) -> Result<()> {
    if current_mode(gdi_name) == Some((width, height, refresh_hz)) {
        log::debug!("{gdi_name} zaten {width}x{height}@{refresh_hz}");
        return Ok(());
    }
    let name: Vec<u16> = gdi_name.encode_utf16().chain(Some(0)).collect();
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    dm.dmPelsWidth = width;
    dm.dmPelsHeight = height;
    dm.dmDisplayFrequency = refresh_hz;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    let rc = unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&dm), None, CDS_UPDATEREGISTRY, None) };
    if rc != DISP_CHANGE_SUCCESSFUL {
        bail!("ChangeDisplaySettingsExW({gdi_name}, {width}x{height}@{refresh_hz}) = {rc:?}");
    }
    Ok(())
}

/// Windows display scale steps (Settings > Display > Scale), in order.
pub const DPI_SCALES: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// Undocumented `DisplayConfigGetDeviceInfo` / `DisplayConfigSetDeviceInfo` request types that
/// the Settings app uses for per-monitor scale. The scale is relative to the monitor's
/// recommended step: `min_rel` = 100 % - recommended (so -min_rel is the recommended index).
const DPI_GET: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(-3);
const DPI_SET: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(-4);

#[repr(C)]
struct DpiScaleGet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min_rel: i32,
    cur_rel: i32,
    max_rel: i32,
}

#[repr(C)]
struct DpiScaleSet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    rel: i32,
}

/// Relative step for `percent` given the (min, max) range the monitor reports, or an error
/// when that scale is not offered for its resolution.
fn dpi_relative_step(percent: u32, min_rel: i32, max_rel: i32) -> Result<i32> {
    let Some(index) = DPI_SCALES.iter().position(|&s| s == percent) else {
        bail!("desteklenmeyen ölçek %{percent}");
    };
    let rel = index as i32 + min_rel; // min_rel = -recommended index
    if rel > max_rel {
        let max = DPI_SCALES.get((max_rel - min_rel) as usize).copied().unwrap_or(100);
        bail!("bu çözünürlükte en fazla %{max} ölçek kullanılabilir");
    }
    Ok(rel)
}

/// Sets the Windows display scale (DPI) of the monitor on GDI source `gdi_name`.
pub fn set_dpi_scale(gdi_name: &str, percent: u32) -> Result<()> {
    let path = query_active_paths()?
        .into_iter()
        .find(|p| source_gdi_name(p).is_some_and(|n| n.eq_ignore_ascii_case(gdi_name)))
        .ok_or_else(|| anyhow::anyhow!("{gdi_name} etkin bir ekran yolu değil"))?;
    let header = |r#type, size: usize| DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type,
        size: size as u32,
        adapterId: path.sourceInfo.adapterId,
        id: path.sourceInfo.id,
    };
    let mut get = DpiScaleGet { header: header(DPI_GET, size_of::<DpiScaleGet>()), min_rel: 0, cur_rel: 0, max_rel: 0 };
    let rc = unsafe { DisplayConfigGetDeviceInfo(&mut get.header) };
    if rc != 0 {
        bail!("DPI ölçeği okunamadı ({rc})");
    }
    let rel = dpi_relative_step(percent, get.min_rel, get.max_rel)?;
    if rel == get.cur_rel {
        return Ok(());
    }
    let set = DpiScaleSet { header: header(DPI_SET, size_of::<DpiScaleSet>()), rel };
    let rc = unsafe { DisplayConfigSetDeviceInfo(&set.header) };
    if rc != 0 {
        bail!("DPI ölçeği ayarlanamadı ({rc})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_steps_are_relative_to_recommended() {
        // Recommended 150 % (index 2): min_rel -2; offered up to 200 % (max_rel 2).
        assert_eq!(dpi_relative_step(100, -2, 2).unwrap(), -2);
        assert_eq!(dpi_relative_step(150, -2, 2).unwrap(), 0);
        assert_eq!(dpi_relative_step(200, -2, 2).unwrap(), 2);
        assert!(dpi_relative_step(225, -2, 2).is_err(), "above the offered maximum");
        assert!(dpi_relative_step(110, -2, 2).is_err(), "not a Windows step");
        // Recommended 100 %: steps count up from 0.
        assert_eq!(dpi_relative_step(125, 0, 3).unwrap(), 1);
    }
}
