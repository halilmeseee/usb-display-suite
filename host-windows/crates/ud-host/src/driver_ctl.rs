//! Talks to the UD IddCx driver (driver-idd/include/ud_ioctl.h).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW, CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_SUCCESS,
};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, LUID};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

/// Must match GUID_DEVINTERFACE_UD_IDD in ud_ioctl.h.
pub const GUID_DEVINTERFACE_UD_IDD: GUID = GUID::from_u128(0x5b1c3e8a_6f2d_4c71_9a4e_2d7f8b9c0e13);

const UD_IOCTL_VERSION: u32 = 1;
const FILE_DEVICE_UD_IDD: u32 = 0x8000;
const METHOD_BUFFERED: u32 = 0;
const FILE_ANY_ACCESS: u32 = 0;
const fn ctl_code(device: u32, function: u32, method: u32, access: u32) -> u32 {
    (device << 16) | (access << 14) | (function << 2) | method
}
const IOCTL_UD_ADD_MONITOR: u32 = ctl_code(FILE_DEVICE_UD_IDD, 0x801, METHOD_BUFFERED, FILE_ANY_ACCESS);
const IOCTL_UD_REMOVE_MONITOR: u32 = ctl_code(FILE_DEVICE_UD_IDD, 0x802, METHOD_BUFFERED, FILE_ANY_ACCESS);
const IOCTL_UD_PING: u32 = ctl_code(FILE_DEVICE_UD_IDD, 0x803, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const UD_ALL_MONITORS: u32 = 0xFFFF_FFFF;

/// Driver removes the monitor if it has not been pinged for 5 s (UD_WATCHDOG_TIMEOUT_MS).
const PING_INTERVAL: Duration = Duration::from_millis(1000);

#[repr(C)]
struct AddMonitorIn {
    version: u32,
    width: u32,
    height: u32,
    refresh_hz: u32,
    render_adapter_luid_low: u32,
    render_adapter_luid_high: i32,
}

#[repr(C)]
#[derive(Default)]
struct AddMonitorOut {
    monitor_id: u32,
}

#[repr(C)]
struct RemoveMonitorIn {
    monitor_id: u32,
}

pub struct Driver {
    handle: HANDLE,
}

// A device handle may be used from several threads for synchronous IOCTLs.
unsafe impl Send for Driver {}
unsafe impl Sync for Driver {}

impl Driver {
    pub fn open() -> Result<Self> {
        unsafe {
            let mut len = 0u32;
            let cr = CM_Get_Device_Interface_List_SizeW(
                &mut len,
                &GUID_DEVINTERFACE_UD_IDD,
                PCWSTR::null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            );
            if cr != CR_SUCCESS || len <= 1 {
                bail!("UD sanal ekran sürücüsü yüklü değil veya etkin değil (arayüz bulunamadı)");
            }
            let mut buf = vec![0u16; len as usize];
            let cr = CM_Get_Device_Interface_ListW(
                &GUID_DEVINTERFACE_UD_IDD,
                PCWSTR::null(),
                &mut buf,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            );
            if cr != CR_SUCCESS {
                bail!("CM_Get_Device_Interface_ListW: {cr:?}");
            }
            // First entry of the multi-sz list.
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let path = &buf[..=end.min(buf.len() - 1)];
            let handle = CreateFileW(
                PCWSTR(path.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .context("UD sürücü aygıtı açılamadı")?;
            Ok(Self { handle })
        }
    }

    fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> Result<u32> {
        let mut returned = 0u32;
        unsafe {
            DeviceIoControl(
                self.handle,
                code,
                (!input.is_empty()).then_some(input.as_ptr() as *const _),
                input.len() as u32,
                (!output.is_empty()).then_some(output.as_mut_ptr() as *mut _),
                output.len() as u32,
                Some(&mut returned),
                None,
            )?;
        }
        Ok(returned)
    }

    pub fn add_monitor(&self, width: u32, height: u32, refresh_hz: u32, render_adapter: LUID) -> Result<u32> {
        let input = AddMonitorIn {
            version: UD_IOCTL_VERSION,
            width,
            height,
            refresh_hz,
            render_adapter_luid_low: render_adapter.LowPart,
            render_adapter_luid_high: render_adapter.HighPart,
        };
        let mut out = AddMonitorOut::default();
        self.ioctl(IOCTL_UD_ADD_MONITOR, as_bytes(&input), as_bytes_mut(&mut out))
            .context("IOCTL_UD_ADD_MONITOR")?;
        Ok(out.monitor_id)
    }

    pub fn remove_monitor(&self, id: u32) -> Result<()> {
        let input = RemoveMonitorIn { monitor_id: id };
        self.ioctl(IOCTL_UD_REMOVE_MONITOR, as_bytes(&input), &mut []).context("IOCTL_UD_REMOVE_MONITOR")?;
        Ok(())
    }

    pub fn remove_all(&self) -> Result<()> {
        self.remove_monitor(UD_ALL_MONITORS)
    }

    pub fn ping(&self) -> Result<()> {
        self.ioctl(IOCTL_UD_PING, &[], &mut []).context("IOCTL_UD_PING")?;
        Ok(())
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

fn as_bytes<T>(v: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v as *const T as *const u8, size_of::<T>()) }
}

fn as_bytes_mut<T>(v: &mut T) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(v as *mut T as *mut u8, size_of::<T>()) }
}

/// RAII handle for an attached virtual monitor. Keeps the driver watchdog fed
/// and detaches the monitor when dropped (session end = display disabled).
pub struct VirtualMonitor {
    driver: Arc<Driver>,
    id: u32,
    stop: Arc<AtomicBool>,
    heartbeat: Option<JoinHandle<()>>,
}

impl VirtualMonitor {
    pub fn attach(driver: &Arc<Driver>, width: u32, height: u32, refresh_hz: u32, render_adapter: LUID) -> Result<Self> {
        let id = driver.add_monitor(width, height, refresh_hz, render_adapter)?;
        let stop = Arc::new(AtomicBool::new(false));
        let heartbeat = {
            let driver = driver.clone();
            let stop = stop.clone();
            std::thread::Builder::new().name("idd-heartbeat".into()).spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if let Err(e) = driver.ping() {
                        log::warn!("sürücü ping: {e:#}");
                    }
                    std::thread::park_timeout(PING_INTERVAL);
                }
            })?
        };
        log::info!("Sanal ekran eklendi: #{id} {width}x{height}@{refresh_hz}Hz");
        Ok(Self { driver: driver.clone(), id, stop, heartbeat: Some(heartbeat) })
    }
}

impl Drop for VirtualMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.heartbeat.take() {
            h.thread().unpark();
            let _ = h.join();
        }
        match self.driver.remove_monitor(self.id) {
            Ok(()) => log::info!("Sanal ekran #{} kaldırıldı", self.id),
            Err(e) => log::warn!("Sanal ekran #{} kaldırılamadı: {e:#}", self.id),
        }
    }
}
