//! Signed third-party virtual display: VirtualDrivers "Virtual Display Driver" (MttVDD).
//!
//! The VDD ships WHQL/attestation-signed, so it loads with Secure Boot on, unlike our own
//! test-signed `driver-idd` (now the legacy path). It is configured through
//! `vdd_settings.xml` and reloaded at runtime over the `\\.\pipe\MTTVirtualDisplayPipe`
//! named pipe (`RELOAD_DRIVER`).
//!
//! Here: write the tablet's mode into the XML when it is missing, reload the driver, wait
//! for its monitor, put it in Extend and switch it to that mode.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::core::w;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

use crate::display;
use crate::session::Mode;

/// Default configuration directory of the VDD installer.
pub const DEFAULT_DIR: &str = r"C:\VirtualDisplayDriver";
pub const SETTINGS_FILE: &str = "vdd_settings.xml";
pub const PIPE_NAME: &str = r"\\.\pipe\MTTVirtualDisplayPipe";
/// Env var that overrides the settings file path.
const SETTINGS_ENV: &str = "UD_VDD_SETTINGS";

/// `HKLM\SOFTWARE\MikeTheTech\VirtualDisplayDriver\VDDPATH`: the driver's custom config directory.
fn registry_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\MikeTheTech\\VirtualDisplayDriver"),
            w!("VDDPATH"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if rc.is_err() {
        return None;
    }
    let s = crate::gpu::wide_to_string(&buf);
    (!s.trim().is_empty()).then(|| PathBuf::from(s.trim()))
}

/// The settings file the driver reads: `UD_VDD_SETTINGS`, else `VDDPATH`, else the default.
pub fn settings_path() -> PathBuf {
    if let Ok(p) = std::env::var(SETTINGS_ENV) {
        if !p.trim().is_empty() {
            return PathBuf::from(p.trim());
        }
    }
    registry_dir().unwrap_or_else(|| PathBuf::from(DEFAULT_DIR)).join(SETTINGS_FILE)
}

/// Text between `<tag>` and `</tag>` (first occurrence), trimmed.
fn tag_value<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = start + xml[start..].find(&close)?;
    Some(xml[start..end].trim())
}

fn tag_u32(xml: &str, tag: &str) -> Option<u32> {
    tag_value(xml, tag).and_then(|v| v.parse().ok())
}

/// `xml` with every `<!-- … -->` comment replaced by spaces (byte offsets are preserved), so
/// commented-out examples in the shipped settings never count as real entries.
fn blank_comments(xml: &str) -> String {
    let mut out = xml.as_bytes().to_vec();
    let mut from = 0;
    while let Some(s) = xml[from..].find("<!--").map(|i| from + i) {
        let e = xml[s..].find("-->").map_or(xml.len(), |i| s + i + 3);
        out[s..e].iter_mut().filter(|b| b.is_ascii()).for_each(|b| *b = b' ');
        // Non-ASCII bytes inside comments stay as they are, so the result is still valid UTF-8.
        from = e;
    }
    String::from_utf8(out).unwrap_or_else(|_| xml.to_string())
}

/// Whether `<resolutions>` (with `<global>` refresh rates) already offers `width x height @ hz`.
fn has_mode(xml: &str, width: u32, height: u32, hz: u32) -> bool {
    let xml = &blank_comments(xml);
    let globals: Vec<u32> = xml
        .split("<g_refresh_rate>")
        .skip(1)
        .filter_map(|s| s.split("</g_refresh_rate>").next()?.trim().parse().ok())
        .collect();
    let Some(section) = tag_value(xml, "resolutions") else {
        return false;
    };
    section.split("<resolution>").skip(1).any(|block| {
        let block = block.split("</resolution>").next().unwrap_or("");
        tag_u32(block, "width") == Some(width)
            && tag_u32(block, "height") == Some(height)
            && (tag_u32(block, "refresh_rate") == Some(hz) || globals.contains(&hz))
    })
}

/// Returns the settings with `width x height @ hz` added to `<resolutions>`, or `None` if the
/// mode is already there or the file has no `<resolutions>` section to extend.
pub fn add_mode(xml: &str, width: u32, height: u32, hz: u32) -> Option<String> {
    if has_mode(xml, width, height, hz) {
        return None;
    }
    let close = blank_comments(xml).find("</resolutions>")?;
    // Indent like the closing tag: "    </resolutions>" → entries one level deeper. When the tag
    // shares its line with other markup, insert right before the tag instead.
    let line_start = xml[..close].rfind('\n').map_or(0, |i| i + 1);
    let (line_start, indent) = match &xml[line_start..close] {
        i if i.trim().is_empty() => (line_start, i),
        _ => (close, ""),
    };
    let inner = format!("{indent}    ");
    let entry = format!(
        "{inner}<resolution>\n{inner}    <width>{width}</width>\n{inner}    <height>{height}</height>\n\
         {inner}    <refresh_rate>{hz}</refresh_rate>\n{inner}</resolution>\n"
    );
    let mut out = String::with_capacity(xml.len() + entry.len());
    out.push_str(&xml[..line_start]);
    out.push_str(&entry);
    out.push_str(&xml[line_start..]);
    Some(out)
}

/// Sends `RELOAD_DRIVER` so the driver re-reads the XML and rebuilds its monitors' mode lists.
pub fn reload() -> Result<()> {
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(PIPE_NAME)
        .with_context(|| format!("{PIPE_NAME} açılamadı (VDD sürücüsü çalışıyor mu?)"))?;
    // The driver reads the command as wide characters (UTF-16LE), as its control app sends it.
    let bytes: Vec<u8> = "RELOAD_DRIVER".encode_utf16().flat_map(u16::to_le_bytes).collect();
    pipe.write_all(&bytes).context("RELOAD_DRIVER gönderilemedi")?;
    pipe.flush()?;
    Ok(())
}

/// Writes via a temporary file + rename so the driver never reads a half-written file.
fn write_atomic(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("xml.ud-tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Parses `1920x1080@60,2560x1600@120` into (width, height, hz) triples.
pub fn parse_modes(list: &str) -> Result<Vec<(u32, u32, u32)>> {
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let parsed = s.split_once('@').and_then(|(res, hz)| {
                let (w, h) = res.split_once(['x', 'X'])?;
                Some((w.trim().parse().ok()?, h.trim().parse().ok()?, hz.trim().parse().ok()?))
            });
            match parsed {
                Some((w, h, hz)) if w > 0 && h > 0 && hz > 0 => Ok((w, h, hz)),
                _ => anyhow::bail!("geçersiz mod {s:?} (beklenen: 2560x1600@120)"),
            }
        })
        .collect()
}

/// Returns the settings with `<friendlyname>` (the GPU the VDD renders on) set to `name`, or
/// `None` when it already is, or when the file has no such tag.
pub fn set_friendly_name(xml: &str, name: &str) -> Option<String> {
    let blank = blank_comments(xml);
    let start = blank.find("<friendlyname>")? + "<friendlyname>".len();
    let end = start + blank[start..].find("</friendlyname>")?;
    let escaped = name.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    if xml[start..end].trim() == escaped {
        return None;
    }
    Some(format!("{}{escaped}{}", &xml[..start], &xml[end..]))
}

/// Name of the GPU the virtual monitor should render on (gpu_select), if it can be determined.
fn render_gpu_name() -> Option<String> {
    match crate::gpu_select::render_adapter() {
        Ok(Some(g)) => Some(g.info.name),
        Ok(None) => None,
        Err(e) => {
            log::warn!("GPU seçilemedi: {e:#}");
            None
        }
    }
}

/// `xml` with the missing `modes` and the selected GPU applied. Returns the new text (if anything
/// changed) and a description of each change for the log.
fn apply(xml: &str, modes: &[(u32, u32, u32)], gpu: Option<&str>) -> (Option<String>, Vec<String>) {
    let mut current = xml.to_owned();
    let mut changes = Vec::new();
    for &(w, h, hz) in modes {
        if let Some(updated) = add_mode(&current, w, h, hz) {
            current = updated;
            changes.push(format!("{w}x{h}@{hz} modu"));
        }
    }
    if let Some(name) = gpu {
        if let Some(updated) = set_friendly_name(&current, name) {
            current = updated;
            changes.push(format!("GPU \"{name}\""));
        }
    }
    ((!changes.is_empty()).then_some(current), changes)
}

/// Adds every missing mode and the selected GPU to the VDD settings file (no driver reload: the
/// installer runs this before the device starts). Returns how many changes were made.
pub fn add_presets(modes: &[(u32, u32, u32)]) -> Result<usize> {
    let path = settings_path();
    let xml = std::fs::read_to_string(&path).with_context(|| format!("{} okunamadı", path.display()))?;
    let (updated, changes) = apply(&xml, modes, render_gpu_name().as_deref());
    if let Some(updated) = updated {
        write_atomic(&path, &updated).with_context(|| format!("{} yazılamadı", path.display()))?;
        log::info!("VDD: {}", changes.join(", "));
    }
    Ok(changes.len())
}

/// Puts `mode` and the selected GPU into the VDD settings. Returns (settings file exists,
/// RELOAD_DRIVER was sent).
fn configure(mode: &Mode) -> (bool, bool) {
    let path = settings_path();
    let xml = match std::fs::read_to_string(&path) {
        Ok(x) => x,
        Err(_) => return (false, false),
    };
    let (updated, changes) = apply(&xml, &[(mode.width, mode.height, mode.fps)], render_gpu_name().as_deref());
    let Some(updated) = updated else {
        log::debug!("VDD: {}x{}@{} ve GPU zaten {} içinde", mode.width, mode.height, mode.fps, path.display());
        return (true, false);
    };
    if let Err(e) = write_atomic(&path, &updated) {
        log::warn!(
            "VDD: {} yazılamadı ({e}); {} uygulanamadı. Dosyayı bir kez yönetici olarak düzenleyin \
             veya ud-host'u yönetici olarak çalıştırın",
            path.display(),
            changes.join(", ")
        );
        return (true, false);
    }
    log::info!("VDD: {} → {}; sürücü yeniden yükleniyor", changes.join(", "), path.display());
    match reload() {
        Ok(()) => (true, true),
        Err(e) => {
            log::warn!("VDD yeniden yüklenemedi: {e:#}. Değişiklik sürücü yeniden başlatılınca geçerli olur");
            (true, false)
        }
    }
}

/// Prepares the VDD monitor for `mode` and returns its GDI source name.
/// `Ok(None)`: no VDD installed and no VDD monitor active.
pub fn prepare(mode: &Mode) -> Result<Option<String>> {
    let (installed, reloaded) = configure(mode);
    // After RELOAD_DRIVER the monitor goes away and comes back: let the teardown start, then wait
    // for it. Without a reload it may still be coming up (UsbDisplay.exe enables the VDD device
    // right before starting ud-host), so an installed VDD gets a few seconds too.
    let deadline = Instant::now()
        + if reloaded {
            Duration::from_secs(6)
        } else if installed {
            Duration::from_secs(4)
        } else {
            Duration::ZERO
        };
    if reloaded {
        std::thread::sleep(Duration::from_millis(1000));
    }
    let found = loop {
        if let Some(v) = display::find_vdd_display()? {
            break Some(v);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let Some(v) = found else {
        if installed {
            log::warn!("VDD ayarları var ({}) ama VDD ekranı masaüstünde değil", settings_path().display());
        }
        return Ok(None);
    };
    log::info!("Sanal ekran: Virtual Display Driver ({})", v.gdi_name);
    let gdi = display::wait_for_extended(display::find_vdd_display, Duration::from_secs(8), "VDD ekranı")?;
    if let Err(e) = display::set_mode(&gdi, mode.width, mode.height, mode.fps) {
        log::warn!("{e:#}");
    }
    Ok(Some(gdi))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "<?xml version='1.0' encoding='utf-8'?>\n<vdd_settings>\n    <monitors>\n        <count>1</count>\n    </monitors>\n    <resolutions>\n        <resolution>\n            <width>1920</width>\n            <height>1080</height>\n            <refresh_rate>60</refresh_rate>\n        </resolution>\n    </resolutions>\n    <global>\n        <g_refresh_rate>60</g_refresh_rate>\n        <g_refresh_rate>120</g_refresh_rate>\n    </global>\n</vdd_settings>\n";

    #[test]
    fn existing_mode_and_global_rate_are_not_added() {
        assert!(add_mode(SAMPLE, 1920, 1080, 60).is_none());
        assert!(add_mode(SAMPLE, 1920, 1080, 120).is_none(), "120 Hz comes from <global>");
    }

    #[test]
    fn missing_mode_is_inserted_into_resolutions() {
        let out = add_mode(SAMPLE, 2560, 1600, 120).unwrap();
        assert!(has_mode(&out, 2560, 1600, 120));
        assert!(has_mode(&out, 1920, 1080, 60));
        assert!(out.contains(
            "        <resolution>\n            <width>2560</width>\n            <height>1600</height>\n            <refresh_rate>120</refresh_rate>\n        </resolution>\n    </resolutions>"
        ));
        assert!(add_mode(&out, 2560, 1600, 120).is_none(), "idempotent");
    }

    #[test]
    fn comments_are_ignored_and_inline_close_tag_is_kept_valid() {
        let xml = "<vdd_settings><!-- <resolution><width>2560</width><height>1600</height><refresh_rate>120</refresh_rate></resolution></resolutions> --><resolutions></resolutions></vdd_settings>";
        let out = add_mode(xml, 2560, 1600, 120).expect("commented example must not count");
        assert!(out.contains("<resolutions>    <resolution>"), "{out}");
        assert!(out.ends_with("</resolution>\n</resolutions></vdd_settings>"), "{out}");
        assert!(has_mode(&out, 2560, 1600, 120));
    }

    #[test]
    fn preset_list_is_parsed_and_bad_entries_rejected() {
        assert_eq!(
            parse_modes("1920x1080@60, 2560X1600@120,").unwrap(),
            vec![(1920, 1080, 60), (2560, 1600, 120)]
        );
        for bad in ["1920x1080", "0x1080@60", "axb@60", "1920x1080@"] {
            assert!(parse_modes(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn friendly_name_is_replaced_once_and_escaped() {
        let xml = "<vdd_settings><!-- <friendlyname>x</friendlyname> --><gpu>
        <friendlyname>default</friendlyname>
    </gpu></vdd_settings>";
        let out = set_friendly_name(xml, "Intel(R) Arc(TM) B580 & Co").unwrap();
        assert!(out.contains("<friendlyname>Intel(R) Arc(TM) B580 &amp; Co</friendlyname>"), "{out}");
        assert!(out.contains("<!-- <friendlyname>x</friendlyname> -->"), "comment untouched");
        assert!(set_friendly_name(&out, "Intel(R) Arc(TM) B580 & Co").is_none(), "idempotent");
        assert!(set_friendly_name("<vdd_settings/>", "X").is_none());
    }

    #[test]
    fn apply_reports_mode_and_gpu_changes() {
        let (out, changes) = apply(SAMPLE, &[(2560, 1600, 120), (1920, 1080, 60)], None);
        assert_eq!(changes, vec!["2560x1600@120 modu"]);
        assert!(has_mode(&out.unwrap(), 2560, 1600, 120));
        let (out, changes) = apply(SAMPLE, &[(1920, 1080, 60)], None);
        assert!(out.is_none() && changes.is_empty());
    }

    #[test]
    fn no_resolutions_section_is_left_alone() {
        assert!(add_mode("<vdd_settings></vdd_settings>", 2560, 1600, 120).is_none());
    }
}
