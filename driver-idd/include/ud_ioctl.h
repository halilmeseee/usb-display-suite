/*
 * ud_ioctl.h — control interface of the UsbDisplayIdd driver.
 *
 * Shared contract with host-windows/crates/ud-host/src/driver_ctl.rs.
 * Keep both files in sync.
 *
 * The host opens the device interface GUID_DEVINTERFACE_UD_IDD and sends
 * METHOD_BUFFERED IOCTLs. All structures are naturally aligned UINT32s.
 */
#pragma once

#include <winioctl.h>

// {5B1C3E8A-6F2D-4C71-9A4E-2D7F8B9C0E13}
DEFINE_GUID(GUID_DEVINTERFACE_UD_IDD,
    0x5b1c3e8a, 0x6f2d, 0x4c71, 0x9a, 0x4e, 0x2d, 0x7f, 0x8b, 0x9c, 0x0e, 0x13);

#define UD_IOCTL_VERSION 1

#define FILE_DEVICE_UD_IDD 0x8000

/* in: UD_ADD_MONITOR_IN, out: UD_ADD_MONITOR_OUT.
 * Replaces any existing monitor (the driver exposes at most one). */
#define IOCTL_UD_ADD_MONITOR    CTL_CODE(FILE_DEVICE_UD_IDD, 0x801, METHOD_BUFFERED, FILE_ANY_ACCESS)
/* in: UD_REMOVE_MONITOR_IN */
#define IOCTL_UD_REMOVE_MONITOR CTL_CODE(FILE_DEVICE_UD_IDD, 0x802, METHOD_BUFFERED, FILE_ANY_ACCESS)
/* no buffers; feeds the watchdog */
#define IOCTL_UD_PING           CTL_CODE(FILE_DEVICE_UD_IDD, 0x803, METHOD_BUFFERED, FILE_ANY_ACCESS)

/* If no IOCTL arrives for this long while a monitor exists, the driver
 * detaches it (host crashed / was killed → the virtual display disappears). */
#define UD_WATCHDOG_TIMEOUT_MS 5000

#define UD_ALL_MONITORS 0xFFFFFFFFu

typedef struct _UD_ADD_MONITOR_IN {
    UINT32 Version;                /* UD_IOCTL_VERSION */
    UINT32 Width;                  /* 640..7680 */
    UINT32 Height;                 /* 480..4320 */
    UINT32 RefreshHz;              /* 24..240 */
    UINT32 RenderAdapterLuidLow;   /* preferred render adapter (Intel iGPU); 0/0 = OS default */
    INT32  RenderAdapterLuidHigh;
} UD_ADD_MONITOR_IN;

typedef struct _UD_ADD_MONITOR_OUT {
    UINT32 MonitorId;
} UD_ADD_MONITOR_OUT;

typedef struct _UD_REMOVE_MONITOR_IN {
    UINT32 MonitorId;              /* or UD_ALL_MONITORS */
} UD_REMOVE_MONITOR_IN;
