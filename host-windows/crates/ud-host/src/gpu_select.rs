//! GpuSelector: which GPU renders the virtual monitor and which encoder `--encoder auto` tries
//! first.
//!
//! * Laptop (a battery is present): when more than one adapter drives an active output, take the
//!   integrated GPU (least dedicated VRAM, below 2 GB) so the discrete GPU can stay asleep.
//! * Desktop (no battery): the adapter that drives the primary monitor. A desktop Intel Arc card
//!   (A380 / A750 / B580, gigabytes of VRAM) is therefore picked as the main GPU, not mistaken
//!   for a laptop iGPU; an NVIDIA or AMD card likewise.
//!
//! The encoder follows the vendor of the chosen GPU: Intel → hevc_qsv, NVIDIA → hevc_nvenc,
//! AMD → hevc_amf, anything else → libx264. Only DXGI enumeration is used (descriptions, VRAM,
//! outputs): no device is created, so a sleeping dGPU is not woken up.

use anyhow::{Context, Result};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::ffenc::Backend;
use crate::gpu::{wide_to_string, AdapterInfo, VENDOR_INTEL, VENDOR_NVIDIA};

pub const VENDOR_AMD: u32 = 0x1002;
/// Below this much dedicated VRAM an adapter counts as integrated (laptop iGPUs report
/// 128-512 MB; discrete cards, Arc included, several GB).
const IGPU_MAX_VRAM: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct GpuCandidate {
    pub info: AdapterInfo,
    pub dedicated_vram: u64,
    /// Outputs attached to the desktop (monitors this adapter drives).
    pub active_outputs: u32,
    /// Drives the primary monitor (the output at desktop origin 0,0).
    pub primary: bool,
}

impl GpuCandidate {
    fn integrated(&self) -> bool {
        self.dedicated_vram < IGPU_MAX_VRAM
    }
}

/// `true` when the system has a battery (laptop, tablet). `BatteryFlag` 128 = no system
/// battery, 255 = unknown status (treated as no battery).
pub fn has_battery() -> bool {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.is_ok() && s.BatteryFlag != 128 && s.BatteryFlag != 255
}

/// Hardware adapters with their VRAM and active outputs.
pub fn candidates() -> Result<Vec<GpuCandidate>> {
    let mut out = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let desc = adapter.GetDesc1()?;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let (mut active_outputs, mut primary) = (0, false);
            let mut j = 0;
            while let Ok(output) = adapter.EnumOutputs(j) {
                j += 1;
                let Ok(od) = output.GetDesc() else { continue };
                if od.AttachedToDesktop.as_bool() {
                    active_outputs += 1;
                    primary |= od.DesktopCoordinates.left == 0 && od.DesktopCoordinates.top == 0;
                }
            }
            out.push(GpuCandidate {
                info: AdapterInfo { name: wide_to_string(&desc.Description), vendor_id: desc.VendorId, luid: desc.AdapterLuid },
                dedicated_vram: desc.DedicatedVideoMemory as u64,
                active_outputs,
                primary,
            });
        }
    }
    Ok(out)
}

/// The selection rule (pure, see the module docs). `None` only for an empty list.
pub fn select(gpus: &[GpuCandidate], laptop: bool) -> Option<&GpuCandidate> {
    let active: Vec<&GpuCandidate> = gpus.iter().filter(|g| g.active_outputs > 0).collect();
    if laptop {
        if let Some(igpu) = gpus.iter().filter(|g| g.integrated()).min_by_key(|g| g.dedicated_vram) {
            if active.len() != 1 || active[0].integrated() {
                return Some(igpu);
            }
        }
        // Only the dGPU drives screens (MUX in dGPU mode): the iGPU is out of the display path.
        if let Some(only) = active.first() {
            return Some(only);
        }
    }
    gpus.iter()
        .find(|g| g.primary)
        .or_else(|| active.first().copied())
        .or_else(|| gpus.iter().max_by_key(|g| g.dedicated_vram))
}

/// The encoder that belongs to a GPU vendor.
pub fn backend_for_vendor(vendor: u32) -> Backend {
    match vendor {
        VENDOR_INTEL => Backend::Qsv,
        VENDOR_NVIDIA => Backend::Nvenc,
        VENDOR_AMD => Backend::Amf,
        _ => Backend::X264,
    }
}

/// The selected GPU of this machine, logged once per call site.
pub fn render_adapter() -> Result<Option<GpuCandidate>> {
    let gpus = candidates()?;
    let laptop = has_battery();
    let chosen = select(&gpus, laptop).cloned();
    if let Some(g) = &chosen {
        log::info!(
            "GPU seçimi ({}): {} — {} MB VRAM, {} etkin çıkış{} → {}",
            if laptop { "dizüstü" } else { "masaüstü" },
            g.info.name,
            g.dedicated_vram / (1024 * 1024),
            g.active_outputs,
            if g.primary { ", ana ekran" } else { "" },
            backend_for_vendor(g.info.vendor_id).ffmpeg_name()
        );
    }
    Ok(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::LUID;

    const GB: u64 = 1024 * 1024 * 1024;

    fn gpu(name: &str, vendor: u32, vram: u64, outputs: u32, primary: bool) -> GpuCandidate {
        GpuCandidate {
            info: AdapterInfo { name: name.into(), vendor_id: vendor, luid: LUID::default() },
            dedicated_vram: vram,
            active_outputs: outputs,
            primary,
        }
    }

    #[test]
    fn hybrid_laptop_keeps_the_dgpu_asleep() {
        // Optimus: the iGPU drives the panel, the RTX has no outputs.
        let g = [gpu("Intel UHD", VENDOR_INTEL, GB / 8, 1, true), gpu("RTX 4060", VENDOR_NVIDIA, 8 * GB, 0, false)];
        assert_eq!(select(&g, true).unwrap().info.name, "Intel UHD");
        // External monitor on the RTX too: two active adapters, still the iGPU.
        let g = [gpu("Intel UHD", VENDOR_INTEL, GB / 8, 1, true), gpu("RTX 4060", VENDOR_NVIDIA, 8 * GB, 1, false)];
        assert_eq!(select(&g, true).unwrap().info.name, "Intel UHD");
    }

    #[test]
    fn laptop_in_dgpu_only_mode_uses_the_dgpu() {
        let g = [gpu("Intel UHD", VENDOR_INTEL, GB / 8, 0, false), gpu("RTX 4060", VENDOR_NVIDIA, 8 * GB, 1, true)];
        assert_eq!(select(&g, true).unwrap().info.name, "RTX 4060");
    }

    #[test]
    fn desktop_arc_is_the_main_gpu_not_an_igpu() {
        // Desktop: Arc B580 drives the monitor, the CPU's iGPU is idle.
        let g = [gpu("Intel UHD 770", VENDOR_INTEL, GB / 8, 0, false), gpu("Intel Arc B580", VENDOR_INTEL, 12 * GB, 1, true)];
        let s = select(&g, false).unwrap();
        assert_eq!(s.info.name, "Intel Arc B580");
        assert_eq!(backend_for_vendor(s.info.vendor_id), Backend::Qsv);
    }

    #[test]
    fn desktop_follows_the_primary_monitor() {
        let g = [gpu("Radeon RX 7800", VENDOR_AMD, 16 * GB, 1, false), gpu("RTX 4070", VENDOR_NVIDIA, 12 * GB, 2, true)];
        let s = select(&g, false).unwrap();
        assert_eq!(s.info.name, "RTX 4070");
        assert_eq!(backend_for_vendor(s.info.vendor_id), Backend::Nvenc);
        let g = [gpu("Radeon RX 7800", VENDOR_AMD, 16 * GB, 1, true)];
        assert_eq!(backend_for_vendor(select(&g, false).unwrap().info.vendor_id), Backend::Amf);
    }

    #[test]
    fn no_outputs_anywhere_falls_back_to_the_biggest_gpu() {
        let g = [gpu("A", VENDOR_INTEL, GB / 8, 0, false), gpu("B", VENDOR_NVIDIA, 8 * GB, 0, false)];
        assert_eq!(select(&g, false).unwrap().info.name, "B");
        assert!(select(&[], false).is_none());
        assert_eq!(backend_for_vendor(0x1234), Backend::X264);
    }
}
