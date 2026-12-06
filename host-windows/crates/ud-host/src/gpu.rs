//! GPU discovery and the encoder power policy.
//!
//! Rule: never wake the RTX 4060. Nothing in this module creates a D3D11/CUDA
//! device. It only uses:
//!   * DXGI adapter enumeration (descriptions/LUIDs),
//!   * SetupAPI `SPDRP_DEVICE_POWER_DATA` (the PnP manager's cached power state),
//!   * PDH "GPU Engine" counters (kernel scheduler statistics),
//!
//! None of these power up a GPU in runtime D3.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::core::{GUID, PCWSTR, w};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW,
    DIGCF_PRESENT, SPDRP_DEVICE_POWER_DATA, SPDRP_HARDWAREID, SP_DEVINFO_DATA,
};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
};

use crate::ffenc::Backend;

pub const VENDOR_INTEL: u32 = 0x8086;
pub const VENDOR_NVIDIA: u32 = 0x10DE;

/// {4d36e968-e325-11ce-bfc1-08002be10318}
const GUID_DEVCLASS_DISPLAY: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);

#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub name: String,
    pub vendor_id: u32,
    pub luid: LUID,
}

pub fn wide_to_string(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

/// Lists hardware adapters without creating any device on them.
pub fn enumerate_adapters() -> Result<Vec<AdapterInfo>> {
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
            out.push(AdapterInfo {
                name: wide_to_string(&desc.Description),
                vendor_id: desc.VendorId,
                luid: desc.AdapterLuid,
            });
        }
    }
    Ok(out)
}

pub fn find_vendor(vendor: u32) -> Result<Option<AdapterInfo>> {
    Ok(enumerate_adapters()?.into_iter().find(|a| a.vendor_id == vendor))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerState {
    D0,
    D1,
    D2,
    D3,
    Unknown,
}

/// Most recent PnP power state of the NVIDIA display device (read from the PnP
/// manager, does not touch the GPU). `None` if no NVIDIA display device exists.
pub fn nvidia_power_state() -> Option<PowerState> {
    unsafe {
        let set = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), PCWSTR::null(), None, DIGCF_PRESENT).ok()?;
        let mut result = None;
        let mut index = 0;
        loop {
            let mut info = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(set, index, &mut info).is_err() {
                break;
            }
            index += 1;

            let mut hwid = [0u8; 1024];
            if SetupDiGetDeviceRegistryPropertyW(set, &info, SPDRP_HARDWAREID, None, Some(&mut hwid), None).is_err() {
                continue;
            }
            let hwid16: Vec<u16> = hwid.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            if !String::from_utf16_lossy(&hwid16).to_ascii_uppercase().contains("VEN_10DE") {
                continue;
            }

            // CM_POWER_DATA: { DWORD PD_Size; DEVICE_POWER_STATE PD_MostRecentPowerState; ... }
            let mut data = [0u8; 64];
            let state = if SetupDiGetDeviceRegistryPropertyW(set, &info, SPDRP_DEVICE_POWER_DATA, None, Some(&mut data), None).is_ok() {
                match i32::from_le_bytes(data[4..8].try_into().unwrap()) {
                    1 => PowerState::D0,
                    2 => PowerState::D1,
                    3 => PowerState::D2,
                    4 => PowerState::D3,
                    _ => PowerState::Unknown,
                }
            } else {
                PowerState::Unknown
            };
            result = Some(state);
            break;
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        result
    }
}

/// 3D engine utilisation of one adapter via PDH (`\GPU Engine(*engtype_3D)\Utilization Percentage`).
pub struct GpuLoadMonitor {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    luid_tag: String,
}

impl GpuLoadMonitor {
    pub fn new(luid: LUID) -> Result<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            let rc = PdhOpenQueryW(PCWSTR::null(), 0, &mut query);
            anyhow::ensure!(rc == 0, "PdhOpenQueryW failed: 0x{rc:08X}");
            let mut counter = PDH_HCOUNTER::default();
            let rc = PdhAddEnglishCounterW(query, w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"), 0, &mut counter);
            if rc != 0 {
                let _ = PdhCloseQuery(query);
                anyhow::bail!("PdhAddEnglishCounterW failed: 0x{rc:08X}");
            }
            let _ = PdhCollectQueryData(query); // first sample; rates need two
            Ok(Self {
                query,
                counter,
                luid_tag: format!("luid_0x{:08x}_0x{:08x}", luid.HighPart as u32, luid.LowPart),
            })
        }
    }

    /// Sum of 3D-engine utilisation (%) on this adapter since the previous call.
    pub fn sample(&mut self) -> Option<f64> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut size, mut count) = (0u32, 0u32);
            let rc = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if rc != PDH_MORE_DATA || size == 0 {
                return Some(0.0); // no 3D instances at all
            }
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return None;
            }
            let mut total = 0.0;
            for item in std::slice::from_raw_parts(items, count as usize) {
                let name = item.szName.to_string().unwrap_or_default().to_ascii_lowercase();
                if name.contains(&self.luid_tag) && item.FmtValue.CStatus == 0 {
                    total += item.FmtValue.Anonymous.doubleValue;
                }
            }
            Some(total.min(100.0))
        }
    }
}

impl Drop for GpuLoadMonitor {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderChoice {
    /// Probe `Backend::PROBE_ORDER` (QSV → NVENC → AMF → x264) and keep the first that opens;
    /// QSV/NVENC switch at runtime by the RTX power policy below.
    Auto,
    /// Only this backend (`--encoder` or `UD_ENCODER`).
    Fixed(Backend),
}

/// Env var that selects the encoder by hand: `auto|qsv|nvenc|amf|x264`.
pub const ENCODER_ENV: &str = "UD_ENCODER";

impl EncoderChoice {
    pub fn parse(s: &str) -> Option<Self> {
        if s.trim().eq_ignore_ascii_case("auto") {
            return Some(EncoderChoice::Auto);
        }
        Backend::parse(s).map(EncoderChoice::Fixed)
    }

    /// `UD_ENCODER` if set and valid, else `Auto`.
    pub fn from_env() -> Self {
        match std::env::var(ENCODER_ENV) {
            Ok(v) if !v.trim().is_empty() => Self::parse(&v).unwrap_or_else(|| {
                log::warn!("{ENCODER_ENV}={v:?} tanınmadı (auto|qsv|nvenc|amf|x264); auto kullanılıyor");
                EncoderChoice::Auto
            }),
            _ => EncoderChoice::Auto,
        }
    }
}

/// Utilisation (%) above which the dGPU counts as "under an active 3D load".
const NVENC_ENTER_LOAD: f64 = 20.0;
/// Hysteresis: go back to QSV below this.
const NVENC_LEAVE_LOAD: f64 = 5.0;
pub const POLICY_INTERVAL: Duration = Duration::from_secs(3);

/// Decides the encoder `--encoder auto` tries first.
///
/// The vendor of the GPU that captures (gpu_select) decides: Intel → QSV, NVIDIA → NVENC,
/// AMD → AMF. Only a hybrid laptop (Intel iGPU captures, an NVIDIA dGPU is present) switches
/// at runtime:
///
/// * dGPU not in D0                   → QSV (do not even query its load)
/// * dGPU in D0 with 3D load ≥ 20 %   → NVENC (it is awake anyway)
/// * otherwise                        → QSV
pub struct EncoderPolicy {
    choice: EncoderChoice,
    nvidia: Option<AdapterInfo>,
    load: Option<GpuLoadMonitor>,
    current: Backend,
    last_decision: Option<Instant>,
    /// Runtime QSV<->NVENC switching; off once the probe settled on another backend.
    dynamic: bool,
}

impl EncoderPolicy {
    /// `capture_vendor`: PCI vendor id of the adapter the virtual monitor is captured on.
    pub fn new(choice: EncoderChoice, capture_vendor: u32) -> Self {
        let preferred = crate::gpu_select::backend_for_vendor(capture_vendor);
        let nvidia = find_vendor(VENDOR_NVIDIA).ok().flatten();
        let hybrid = capture_vendor == VENDOR_INTEL && nvidia.is_some() && crate::gpu_select::has_battery();
        Self { choice, nvidia, load: None, current: preferred, last_decision: None, dynamic: hybrid }
    }

    pub fn choice(&self) -> EncoderChoice {
        self.choice
    }

    /// Runtime switching (QSV <-> NVENC) is active.
    pub fn is_auto(&self) -> bool {
        self.choice == EncoderChoice::Auto && self.dynamic
    }

    /// Stops runtime switching (e.g. QSV failed and the probe fell through to AMF/x264).
    pub fn disable_switching(&mut self) {
        self.dynamic = false;
    }

    pub fn due(&self) -> bool {
        self.last_decision.is_none_or(|t| t.elapsed() >= POLICY_INTERVAL)
    }

    pub fn decide(&mut self) -> Backend {
        self.last_decision = Some(Instant::now());
        let decision = match self.choice {
            EncoderChoice::Fixed(b) => b,
            EncoderChoice::Auto if self.dynamic => self.decide_auto(),
            EncoderChoice::Auto => self.current,
        };
        self.current = decision;
        decision
    }

    fn decide_auto(&mut self) -> Backend {
        let Some(nv) = self.nvidia.clone() else {
            return Backend::Qsv;
        };
        let power = nvidia_power_state().unwrap_or(PowerState::Unknown);
        if power != PowerState::D0 {
            // Asleep (or unknown): never touch it. Drop the PDH query as well.
            self.load = None;
            if self.current == Backend::Nvenc {
                log::info!("RTX güç durumu {power:?} → QSV'ye dönülüyor");
            }
            return Backend::Qsv;
        }
        if self.load.is_none() {
            match GpuLoadMonitor::new(nv.luid) {
                Ok(m) => self.load = Some(m),
                Err(e) => {
                    log::warn!("GPU yük sayacı açılamadı ({e:#}); QSV kullanılıyor");
                    return Backend::Qsv;
                }
            }
            // A fresh PDH query needs a second sample; decide on the next tick.
            return self.current;
        }
        let util = self.load.as_mut().and_then(|m| m.sample()).unwrap_or(0.0);
        let next = match self.current {
            Backend::Qsv if util >= NVENC_ENTER_LOAD => Backend::Nvenc,
            Backend::Nvenc if util < NVENC_LEAVE_LOAD => Backend::Qsv,
            same => same,
        };
        if next != self.current {
            log::info!("RTX D0, 3D yükü %{util:.0} → {}", next.ffmpeg_name());
        }
        next
    }
}
