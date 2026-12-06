//! Samsung (USB VID_04E8) arrival/removal notifications via CM_Register_Notification.

use std::ffi::c_void;
use std::sync::mpsc::Sender;

use anyhow::{bail, Result};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW, CM_Register_Notification,
    CM_Unregister_Notification, CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_NOTIFY_ACTION,
    CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL, CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL, CM_NOTIFY_EVENT_DATA,
    CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CR_SUCCESS, HCMNOTIFICATION,
};

/// {A5DCBF10-6530-11D2-901F-00C04FB951ED}
const GUID_DEVINTERFACE_USB_DEVICE: GUID = GUID::from_u128(0xa5dcbf10_6530_11d2_901f_00c04fb951ed);
const SAMSUNG_VID: &str = "VID_04E8";

#[derive(Debug, Clone)]
pub enum UsbEvent {
    /// `serial` is the USB serial number when Windows exposes one (matches the adb serial).
    SamsungArrived { serial: Option<String> },
    SamsungRemoved { serial: Option<String> },
}

/// `\\?\USB#VID_04E8&PID_6860#R52T30XXXXX#{guid}` → `Some("R52T30XXXXX")`.
fn parse_symlink(link: &str) -> Option<Option<String>> {
    if !link.to_ascii_uppercase().contains(SAMSUNG_VID) {
        return None;
    }
    let serial = link.split('#').nth(2).filter(|s| !s.contains('&')).map(str::to_owned);
    Some(serial)
}

/// Samsung USB devices present right now (serials, `None` when unknown).
pub fn present_samsung_devices() -> Vec<Option<String>> {
    unsafe {
        let mut len = 0u32;
        if CM_Get_Device_Interface_List_SizeW(
            &mut len,
            &GUID_DEVINTERFACE_USB_DEVICE,
            PCWSTR::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        ) != CR_SUCCESS
            || len <= 1
        {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(
            &GUID_DEVINTERFACE_USB_DEVICE,
            PCWSTR::null(),
            &mut buf,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        ) != CR_SUCCESS
        {
            return Vec::new();
        }
        buf.split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .filter_map(|s| parse_symlink(&String::from_utf16_lossy(s)))
            .collect()
    }
}

pub struct UsbWatcher {
    handle: HCMNOTIFICATION,
    context: *mut Sender<UsbEvent>,
}

unsafe extern "system" fn on_notify(
    _h: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    if context.is_null() || data.is_null() {
        return 0;
    }
    let tx = &*(context as *const Sender<UsbEvent>);
    let mut p = std::ptr::addr_of!((*data).u.DeviceInterface.SymbolicLink) as *const u16;
    let mut link = Vec::new();
    while *p != 0 && link.len() < 1024 {
        link.push(*p);
        p = p.add(1);
    }
    if let Some(serial) = parse_symlink(&String::from_utf16_lossy(&link)) {
        let ev = if action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL {
            Some(UsbEvent::SamsungArrived { serial })
        } else if action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL {
            Some(UsbEvent::SamsungRemoved { serial })
        } else {
            None
        };
        if let Some(ev) = ev {
            let _ = tx.send(ev);
        }
    }
    0 // ERROR_SUCCESS
}

impl UsbWatcher {
    pub fn start(tx: Sender<UsbEvent>) -> Result<Self> {
        let context = Box::into_raw(Box::new(tx));
        let mut filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            ..Default::default()
        };
        filter.u.DeviceInterface.ClassGuid = GUID_DEVINTERFACE_USB_DEVICE;
        let mut handle = HCMNOTIFICATION::default();
        let cr = unsafe { CM_Register_Notification(&filter, Some(context as *const c_void), Some(on_notify), &mut handle) };
        if cr != CR_SUCCESS {
            drop(unsafe { Box::from_raw(context) });
            bail!("CM_Register_Notification: {cr:?}");
        }
        Ok(Self { handle, context })
    }
}

impl Drop for UsbWatcher {
    fn drop(&mut self) {
        unsafe {
            // Blocks until in-flight callbacks have returned, so freeing the context is safe after.
            let _ = CM_Unregister_Notification(self.handle);
            drop(Box::from_raw(self.context));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_symlink;

    #[test]
    fn parses_samsung_symlink() {
        let s = r"\\?\USB#VID_04E8&PID_6860#R52T30ABCDE#{a5dcbf10-6530-11d2-901f-00c04fb951ed}";
        assert_eq!(parse_symlink(s), Some(Some("R52T30ABCDE".into())));
        let generated = r"\\?\USB#VID_04E8&PID_6860#5&1a2b3c&0&3#{a5dcbf10-6530-11d2-901f-00c04fb951ed}";
        assert_eq!(parse_symlink(generated), Some(None));
        assert_eq!(parse_symlink(r"\\?\USB#VID_046D&PID_C52B#x#{g}"), None);
    }
}
