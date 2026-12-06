/*
 * UsbDisplayIdd — 120 Hz IddCx virtual display for USB Display Suite.
 *
 * Structure follows Microsoft's IddSampleDriver. Differences:
 *   - No monitor at start; the host attaches/detaches it via IOCTLs
 *     (ud_ioctl.h) with the tablet's resolution and refresh rate.
 *   - EDID generated per request (preferred timing = requested mode).
 *   - Render adapter pinned to the LUID the host passes (Intel iGPU), so the
 *     desktop of this monitor is composed on the iGPU and the dGPU can sleep.
 *   - Watchdog: the monitor is detached when the host stops pinging.
 */
#include "Driver.h"
#include "Edid.h"

#include <cstdarg>
#include <cstdio>

using namespace Microsoft::WRL;
using namespace UsbDisplay;

// {B6A3D1F0-4E8C-4D2A-9C71-5E0F3A2B8D41} — stable, so Windows remembers the monitor's layout.
static const GUID kMonitorContainerId = {0xb6a3d1f0, 0x4e8c, 0x4d2a, {0x9c, 0x71, 0x5e, 0x0f, 0x3a, 0x2b, 0x8d, 0x41}};
// Stable EDID serial for the same reason (see AddMonitor).
static constexpr UINT32 kEdidSerial = 0x00000120;

extern "C" DRIVER_INITIALIZE DriverEntry;

EVT_WDF_DRIVER_DEVICE_ADD IddDeviceAdd;
EVT_WDF_DEVICE_D0_ENTRY IddDeviceD0Entry;

EVT_IDD_CX_ADAPTER_INIT_FINISHED IddAdapterInitFinished;
EVT_IDD_CX_ADAPTER_COMMIT_MODES IddAdapterCommitModes;
EVT_IDD_CX_PARSE_MONITOR_DESCRIPTION IddParseMonitorDescription;
EVT_IDD_CX_MONITOR_GET_DEFAULT_DESCRIPTION_MODES IddMonitorGetDefaultModes;
EVT_IDD_CX_MONITOR_QUERY_TARGET_MODES IddMonitorQueryModes;
EVT_IDD_CX_MONITOR_ASSIGN_SWAPCHAIN IddMonitorAssignSwapChain;
EVT_IDD_CX_MONITOR_UNASSIGN_SWAPCHAIN IddMonitorUnassignSwapChain;
EVT_IDD_CX_DEVICE_IO_CONTROL IddDeviceIoControl;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

void UsbDisplay::Log(const wchar_t* Format, ...)
{
    wchar_t buf[512];
    int n = swprintf_s(buf, L"[UsbDisplayIdd] ");
    va_list args;
    va_start(args, Format);
    vswprintf_s(buf + n, _countof(buf) - n, Format, args);
    va_end(args);
    wcscat_s(buf, L"\n");
    OutputDebugStringW(buf);
}

namespace
{
    SRWLOCK g_ModeLock = SRWLOCK_INIT;
    MonitorMode g_RequestedMode = {1920, 1080, 60};
    // Render adapter LUID requested through IddCxAdapterSetRenderAdapter (0 = none). That DDI
    // returns VOID, so the only way to see whether the OS honoured it is to compare with the
    // LUID of the swap chain it later assigns (AssignSwapChain).
    std::atomic<LONGLONG> g_PreferredRenderLuid{0};

    void FillSignalInfo(DISPLAYCONFIG_VIDEO_SIGNAL_INFO& Mode, UINT32 Width, UINT32 Height, UINT32 VSync, bool MonitorMode)
    {
        Mode.totalSize.cx = Mode.activeSize.cx = Width;
        Mode.totalSize.cy = Mode.activeSize.cy = Height;
        // Monitor modes use divider 0, target modes 1 (see DISPLAYCONFIG_VIDEO_SIGNAL_INFO).
        Mode.AdditionalSignalInfo.vSyncFreqDivider = MonitorMode ? 0 : 1;
        Mode.AdditionalSignalInfo.videoStandard = 255;
        Mode.vSyncFreq.Numerator = VSync;
        Mode.vSyncFreq.Denominator = 1;
        Mode.hSyncFreq.Numerator = VSync * Height;
        Mode.hSyncFreq.Denominator = 1;
        Mode.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
        Mode.pixelRate = static_cast<UINT64>(VSync) * Width * Height;
    }

    IDDCX_MONITOR_MODE CreateMonitorMode(const MonitorMode& m, IDDCX_MONITOR_MODE_ORIGIN Origin)
    {
        IDDCX_MONITOR_MODE Mode = {};
        Mode.Size = sizeof(Mode);
        Mode.Origin = Origin;
        FillSignalInfo(Mode.MonitorVideoSignalInfo, m.Width, m.Height, m.RefreshHz, true);
        return Mode;
    }

    IDDCX_TARGET_MODE CreateTargetMode(const MonitorMode& m)
    {
        IDDCX_TARGET_MODE Mode = {};
        Mode.Size = sizeof(Mode);
        FillSignalInfo(Mode.TargetVideoSignalInfo.targetVideoSignalInfo, m.Width, m.Height, m.RefreshHz, false);
        return Mode;
    }

    IndirectDeviceContext* DeviceContextOf(WDFOBJECT Object)
    {
        auto* wrapper = WdfObjectGet_IndirectDeviceContextWrapper(Object);
        return wrapper ? wrapper->pContext : nullptr;
    }

    IndirectMonitorContext* MonitorContextOf(WDFOBJECT Object)
    {
        auto* wrapper = WdfObjectGet_IndirectMonitorContextWrapper(Object);
        return wrapper ? wrapper->pContext : nullptr;
    }
}

MonitorMode UsbDisplay::GetRequestedMode()
{
    AcquireSRWLockShared(&g_ModeLock);
    MonitorMode m = g_RequestedMode;
    ReleaseSRWLockShared(&g_ModeLock);
    return m;
}

void UsbDisplay::SetRequestedMode(const MonitorMode& Mode)
{
    AcquireSRWLockExclusive(&g_ModeLock);
    g_RequestedMode = Mode;
    ReleaseSRWLockExclusive(&g_ModeLock);
}

std::vector<MonitorMode> UsbDisplay::BuildModeList(const MonitorMode& p)
{
    std::vector<MonitorMode> modes;
    auto add = [&](UINT32 w, UINT32 h, UINT32 hz) {
        if (w > p.Width || h > p.Height)
        {
            return;
        }
        for (const auto& m : modes)
        {
            if (m.Width == w && m.Height == h && m.RefreshHz == hz)
            {
                return;
            }
        }
        modes.push_back({w, h, hz});
    };
    add(p.Width, p.Height, p.RefreshHz); // preferred (index 0)
    add(p.Width, p.Height, 120);
    add(p.Width, p.Height, 60);
    static const UINT32 fallback[][2] = {{2560, 1440}, {1920, 1200}, {1920, 1080}, {1280, 800}};
    for (const auto& f : fallback)
    {
        add(f[0], f[1], p.RefreshHz);
        add(f[0], f[1], 60);
    }
    return modes;
}

// ---------------------------------------------------------------------------
// Driver / device
// ---------------------------------------------------------------------------

extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT pDriverObject, PUNICODE_STRING pRegistryPath)
{
    WDF_DRIVER_CONFIG Config;
    WDF_OBJECT_ATTRIBUTES Attributes;
    WDF_OBJECT_ATTRIBUTES_INIT(&Attributes);
    WDF_DRIVER_CONFIG_INIT(&Config, IddDeviceAdd);
    return WdfDriverCreate(pDriverObject, pRegistryPath, &Attributes, &Config, WDF_NO_HANDLE);
}

_Use_decl_annotations_
NTSTATUS IddDeviceAdd(WDFDRIVER Driver, PWDFDEVICE_INIT pDeviceInit)
{
    UNREFERENCED_PARAMETER(Driver);

    WDF_PNPPOWER_EVENT_CALLBACKS PnpPowerCallbacks;
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&PnpPowerCallbacks);
    PnpPowerCallbacks.EvtDeviceD0Entry = IddDeviceD0Entry;
    WdfDeviceInitSetPnpPowerEventCallbacks(pDeviceInit, &PnpPowerCallbacks);

    IDD_CX_CLIENT_CONFIG IddConfig;
    IDD_CX_CLIENT_CONFIG_INIT(&IddConfig);
    IddConfig.EvtIddCxDeviceIoControl = IddDeviceIoControl;
    IddConfig.EvtIddCxAdapterInitFinished = IddAdapterInitFinished;
    IddConfig.EvtIddCxParseMonitorDescription = IddParseMonitorDescription;
    IddConfig.EvtIddCxMonitorGetDefaultDescriptionModes = IddMonitorGetDefaultModes;
    IddConfig.EvtIddCxMonitorQueryTargetModes = IddMonitorQueryModes;
    IddConfig.EvtIddCxAdapterCommitModes = IddAdapterCommitModes;
    IddConfig.EvtIddCxMonitorAssignSwapChain = IddMonitorAssignSwapChain;
    IddConfig.EvtIddCxMonitorUnassignSwapChain = IddMonitorUnassignSwapChain;

    NTSTATUS Status = IddCxDeviceInitConfig(pDeviceInit, &IddConfig);
    if (!NT_SUCCESS(Status))
    {
        return Status;
    }

    WDF_OBJECT_ATTRIBUTES Attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&Attr, IndirectDeviceContextWrapper);
    Attr.EvtCleanupCallback = [](WDFOBJECT Object) {
        auto* wrapper = WdfObjectGet_IndirectDeviceContextWrapper(Object);
        if (wrapper)
        {
            wrapper->Cleanup();
        }
    };

    WDFDEVICE Device = nullptr;
    Status = WdfDeviceCreate(&pDeviceInit, &Attr, &Device);
    if (!NT_SUCCESS(Status))
    {
        return Status;
    }

    Status = IddCxDeviceInitialize(Device);
    if (!NT_SUCCESS(Status))
    {
        return Status;
    }

    auto* wrapper = WdfObjectGet_IndirectDeviceContextWrapper(Device);
    wrapper->pContext = new IndirectDeviceContext(Device);
    wrapper->Owns = true;

    // The host app finds the driver through this interface.
    Status = WdfDeviceCreateDeviceInterface(Device, &GUID_DEVINTERFACE_UD_IDD, nullptr);
    if (!NT_SUCCESS(Status))
    {
        Log(L"WdfDeviceCreateDeviceInterface failed 0x%08X", Status);
        return Status;
    }
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS IddDeviceD0Entry(WDFDEVICE Device, WDF_POWER_DEVICE_STATE PreviousState)
{
    UNREFERENCED_PARAMETER(PreviousState);
    if (auto* ctx = DeviceContextOf(Device))
    {
        ctx->InitAdapter();
    }
    return STATUS_SUCCESS;
}

// ---------------------------------------------------------------------------
// Direct3DDevice / SwapChainProcessor
// ---------------------------------------------------------------------------

HRESULT Direct3DDevice::Init()
{
    HRESULT hr = CreateDXGIFactory2(0, IID_PPV_ARGS(&DxgiFactory));
    if (FAILED(hr))
    {
        return hr;
    }
    hr = DxgiFactory->EnumAdapterByLuid(AdapterLuid, IID_PPV_ARGS(&Adapter));
    if (FAILED(hr))
    {
        return hr;
    }
    return D3D11CreateDevice(Adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                             nullptr, 0, D3D11_SDK_VERSION, &Device, nullptr, &DeviceContext);
}

SwapChainProcessor::SwapChainProcessor(IDDCX_SWAPCHAIN hSwapChain, std::shared_ptr<Direct3DDevice> Device, HANDLE NewFrameEvent)
    : m_hSwapChain(hSwapChain), m_Device(std::move(Device)), m_hAvailableBufferEvent(NewFrameEvent)
{
    m_hTerminateEvent.Attach(CreateEvent(nullptr, FALSE, FALSE, nullptr));
    m_hThread.Attach(CreateThread(nullptr, 0, RunThread, this, 0, nullptr));
}

SwapChainProcessor::~SwapChainProcessor()
{
    SetEvent(m_hTerminateEvent.Get());
    if (m_hThread.Get())
    {
        WaitForSingleObject(m_hThread.Get(), INFINITE);
    }
}

DWORD CALLBACK SwapChainProcessor::RunThread(LPVOID Argument)
{
    reinterpret_cast<SwapChainProcessor*>(Argument)->Run();
    return 0;
}

void SwapChainProcessor::Run()
{
    DWORD AvTask = 0;
    HANDLE AvTaskHandle = AvSetMmThreadCharacteristicsW(L"Distribution", &AvTask);

    RunCore();

    // The swap chain must be deleted when processing stops (IddCx contract).
    WdfObjectDelete(reinterpret_cast<WDFOBJECT>(m_hSwapChain));
    m_hSwapChain = nullptr;

    if (AvTaskHandle)
    {
        AvRevertMmThreadCharacteristics(AvTaskHandle);
    }
}

void SwapChainProcessor::RunCore()
{
    ComPtr<IDXGIDevice> DxgiDevice;
    HRESULT hr = m_Device->Device.As(&DxgiDevice);
    if (FAILED(hr))
    {
        return;
    }

    IDARG_IN_SWAPCHAINSETDEVICE SetDevice = {};
    SetDevice.pDevice = DxgiDevice.Get();
    hr = IddCxSwapChainSetDevice(m_hSwapChain, &SetDevice);
    if (FAILED(hr))
    {
        // DXGI_ERROR_ACCESS_LOST: the OS abandoned this swap chain because a mode/topology change
        // is in flight; it assigns a new one right after. Anything else is a real failure.
        if (hr == DXGI_ERROR_ACCESS_LOST)
        {
            Log(L"swap chain superseded by a mode change (0x%08X); waiting for the next one", hr);
        }
        else
        {
            Log(L"IddCxSwapChainSetDevice failed 0x%08X", hr);
        }
        return; // Run() deletes the swap chain, as IddCx requires
    }

    for (;;)
    {
        IDARG_OUT_RELEASEANDACQUIREBUFFER Buffer = {};
        hr = IddCxSwapChainReleaseAndAcquireBuffer(m_hSwapChain, &Buffer);

        if (hr == E_PENDING)
        {
            HANDLE WaitHandles[] = {m_hAvailableBufferEvent, m_hTerminateEvent.Get()};
            DWORD WaitResult = WaitForMultipleObjects(ARRAYSIZE(WaitHandles), WaitHandles, FALSE, 8);
            if (WaitResult == WAIT_OBJECT_0 || WaitResult == WAIT_TIMEOUT)
            {
                continue;
            }
            break; // terminate event or wait failure
        }
        if (FAILED(hr))
        {
            break; // swap chain abandoned (mode change, departure, ...)
        }

        // The surface holds a reference the driver must release. The frame is
        // captured by the host via Desktop Duplication; nothing to copy here.
        ComPtr<IDXGIResource> AcquiredBuffer;
        AcquiredBuffer.Attach(Buffer.MetaData.pSurface);
        AcquiredBuffer.Reset();

        hr = IddCxSwapChainFinishedProcessingFrame(m_hSwapChain);
        if (FAILED(hr))
        {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Monitor context
// ---------------------------------------------------------------------------

void IndirectMonitorContext::AssignSwapChain(IDDCX_SWAPCHAIN SwapChain, LUID RenderAdapter, HANDLE NewFrameEvent)
{
    m_ProcessingThread.reset();

    auto Device = std::make_shared<Direct3DDevice>(RenderAdapter);
    if (FAILED(Device->Init()))
    {
        // Deleting the swap chain makes the OS retry with a new one.
        WdfObjectDelete(reinterpret_cast<WDFOBJECT>(SwapChain));
        return;
    }
    Log(L"swap chain on render adapter %08X:%08X", RenderAdapter.HighPart, RenderAdapter.LowPart);
    const LONGLONG Preferred = g_PreferredRenderLuid.load();
    if (Preferred != 0)
    {
        const LONGLONG Actual = (static_cast<LONGLONG>(RenderAdapter.HighPart) << 32) | RenderAdapter.LowPart;
        if (Actual != Preferred)
        {
            Log(L"WARNING: preferred render adapter %08X:%08X was NOT applied; swap chain is on "
                L"%08X:%08X (desktop composed on another GPU, capture may fail or wake the dGPU)",
                static_cast<LONG>(Preferred >> 32), static_cast<ULONG>(Preferred),
                RenderAdapter.HighPart, RenderAdapter.LowPart);
        }
    }
    m_ProcessingThread.reset(new SwapChainProcessor(SwapChain, Device, NewFrameEvent));
}

void IndirectMonitorContext::UnassignSwapChain()
{
    m_ProcessingThread.reset();
}

// ---------------------------------------------------------------------------
// Device context: adapter, monitor lifetime, watchdog
// ---------------------------------------------------------------------------

IndirectDeviceContext::IndirectDeviceContext(WDFDEVICE WdfDevice) : m_WdfDevice(WdfDevice)
{
    m_StopEvent = CreateEvent(nullptr, TRUE, FALSE, nullptr);
    m_AdapterInitDone = CreateEvent(nullptr, TRUE, FALSE, nullptr);
    m_Watchdog = std::thread([this] { WatchdogLoop(); });
}

IndirectDeviceContext::~IndirectDeviceContext()
{
    SetEvent(m_StopEvent);
    if (m_Watchdog.joinable())
    {
        m_Watchdog.join();
    }
    CloseHandle(m_StopEvent);
    CloseHandle(m_AdapterInitDone);
}

void IndirectDeviceContext::InitAdapter()
{
    // D0Entry runs on every power-up (e.g. resume from sleep), but the IddCx adapter lives
    // until the device is removed: initialize it once. Retry only if the last attempt failed.
    if (m_Adapter)
    {
        const NTSTATUS Current = m_AdapterInitStatus.load();
        if (Current == STATUS_PENDING || NT_SUCCESS(Current))
        {
            return; // initializing or already up
        }
    }
    m_Adapter = nullptr;
    m_AdapterInitStatus = STATUS_PENDING;
    ResetEvent(m_AdapterInitDone);
    m_AdapterInitStarted = true;
    Log(L"D0Entry: starting IddCx adapter init");

    IDDCX_ADAPTER_CAPS AdapterCaps = {};
    AdapterCaps.Size = sizeof(AdapterCaps);
    AdapterCaps.MaxMonitorsSupported = 1;

    AdapterCaps.EndPointDiagnostics.Size = sizeof(AdapterCaps.EndPointDiagnostics);
    AdapterCaps.EndPointDiagnostics.GammaSupport = IDDCX_FEATURE_IMPLEMENTATION_NONE;
    AdapterCaps.EndPointDiagnostics.TransmissionType = IDDCX_TRANSMISSION_TYPE_WIRED_OTHER;
    AdapterCaps.EndPointDiagnostics.pEndPointFriendlyName = L"USB Display Suite";
    AdapterCaps.EndPointDiagnostics.pEndPointManufacturerName = L"USB Display Suite";
    AdapterCaps.EndPointDiagnostics.pEndPointModelName = L"UD Virtual 120Hz";

    IDDCX_ENDPOINT_VERSION Version = {};
    Version.Size = sizeof(Version);
    Version.MajorVer = 1;
    AdapterCaps.EndPointDiagnostics.pFirmwareVersion = &Version;
    AdapterCaps.EndPointDiagnostics.pHardwareVersion = &Version;

    WDF_OBJECT_ATTRIBUTES Attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&Attr, IndirectDeviceContextWrapper);

    IDARG_IN_ADAPTER_INIT AdapterInit = {};
    AdapterInit.WdfDevice = m_WdfDevice;
    AdapterInit.pCaps = &AdapterCaps;
    AdapterInit.ObjectAttributes = &Attr;

    IDARG_OUT_ADAPTER_INIT AdapterInitOut;
    NTSTATUS Status = IddCxAdapterInitAsync(&AdapterInit, &AdapterInitOut);
    if (!NT_SUCCESS(Status))
    {
        Log(L"IddCxAdapterInitAsync failed 0x%08X", Status);
        OnAdapterInitFinished(Status);
        return;
    }

    m_Adapter = AdapterInitOut.AdapterObject;

    // Bind the non-owning back pointer (the device object owns the context). If IddCx already
    // reported InitFinished in the meantime, the callback found no context and parked the
    // status in the wrapper: deliver it now, otherwise the adapter would never become ready.
    auto* wrapper = WdfObjectGet_IndirectDeviceContextWrapper(AdapterInitOut.AdapterObject);
    AcquireSRWLockExclusive(&wrapper->InitLock);
    wrapper->pContext = this;
    wrapper->Owns = false;
    const bool AlreadyFinished = wrapper->InitFinished;
    const NTSTATUS EarlyStatus = wrapper->InitStatus;
    ReleaseSRWLockExclusive(&wrapper->InitLock);

    if (AlreadyFinished)
    {
        Log(L"adapter init finished before IddCxAdapterInitAsync returned");
        OnAdapterInitFinished(EarlyStatus);
    }
}

void IndirectDeviceContext::OnAdapterInitFinished(NTSTATUS Status)
{
    m_AdapterInitStatus = Status;
    SetEvent(m_AdapterInitDone);
    Log(L"adapter init finished: 0x%08X (%s)", Status, NT_SUCCESS(Status) ? L"ready" : L"FAILED");
}

void IndirectDeviceContext::Touch()
{
    m_LastTouch = GetTickCount64();
}

NTSTATUS IndirectDeviceContext::AddMonitor(const UD_ADD_MONITOR_IN& In, UINT32* OutId)
{
    if (In.Version != UD_IOCTL_VERSION)
    {
        return STATUS_REVISION_MISMATCH;
    }
    if (In.Width < 640 || In.Width > 7680 || In.Height < 480 || In.Height > 4320 || In.RefreshHz < 24 ||
        In.RefreshHz > 240)
    {
        return STATUS_INVALID_PARAMETER;
    }
    // The host may connect right after the device starts, while IddCx is still bringing
    // the adapter up: give it a moment instead of failing at once (bounded, so a stuck
    // init cannot hang the IOCTL).
    if (m_AdapterInitStarted.load() && m_AdapterInitStatus.load() == STATUS_PENDING)
    {
        WaitForSingleObject(m_AdapterInitDone, 2000);
    }
    // Order matters: a failed init must surface its own status. (If IddCxAdapterInitAsync
    // itself fails, m_Adapter stays null; checking that first hid the real error behind
    // STATUS_DEVICE_NOT_READY = 0x80070015 on the host.)
    const NTSTATUS InitStatus = m_AdapterInitStatus.load();
    if (InitStatus != STATUS_PENDING && !NT_SUCCESS(InitStatus))
    {
        Log(L"ADD_MONITOR: adapter init failed 0x%08X", InitStatus);
        return InitStatus;
    }
    if (InitStatus == STATUS_PENDING || !m_Adapter)
    {
        Log(L"ADD_MONITOR: adapter not ready (%s, adapter=%p)",
            m_AdapterInitStarted.load() ? L"IddCx has not reported InitFinished"
                                        : L"IddCxAdapterInitAsync never called - no D0Entry",
            m_Adapter);
        return STATUS_DEVICE_NOT_READY;
    }

    std::lock_guard<std::mutex> lock(m_Lock);
    DepartLocked();

    // Compose this monitor's desktop on the requested GPU (the Intel iGPU), so
    // the NVIDIA dGPU is not needed and can stay in D3.
    if (In.RenderAdapterLuidLow != 0 || In.RenderAdapterLuidHigh != 0)
    {
        IDARG_IN_ADAPTERSETRENDERADAPTER RenderArgs = {};
        RenderArgs.PreferredRenderAdapter.LowPart = In.RenderAdapterLuidLow;
        RenderArgs.PreferredRenderAdapter.HighPart = In.RenderAdapterLuidHigh;
        bool Available = true;
#ifdef IDD_IS_FUNCTION_AVAILABLE
        Available = IDD_IS_FUNCTION_AVAILABLE(IddCxAdapterSetRenderAdapter);
#endif
        if (Available)
        {
            // VOID DDI: no status to check here; AssignSwapChain verifies the outcome.
            IddCxAdapterSetRenderAdapter(m_Adapter, &RenderArgs);
            g_PreferredRenderLuid.store((static_cast<LONGLONG>(In.RenderAdapterLuidHigh) << 32) |
                                        static_cast<ULONG>(In.RenderAdapterLuidLow));
            Log(L"ADD_MONITOR: preferred render adapter %08X:%08X requested",
                In.RenderAdapterLuidHigh, In.RenderAdapterLuidLow);
        }
        else
        {
            g_PreferredRenderLuid.store(0);
            Log(L"ADD_MONITOR: IddCxAdapterSetRenderAdapter unavailable (IddCx too old); "
                L"render adapter %08X:%08X ignored, OS picks the GPU",
                In.RenderAdapterLuidHigh, In.RenderAdapterLuidLow);
        }
    }
    else
    {
        g_PreferredRenderLuid.store(0);
    }

    const MonitorMode Mode = {In.Width, In.Height, In.RefreshHz};
    SetRequestedMode(Mode);

    const UINT32 Id = m_NextMonitorId++;
    // Fixed EDID serial: Windows keys its saved display layout (Extend/Clone, position, scale) on
    // the monitor's EDID identity. A per-attach serial made every reconnect look like a brand-new
    // monitor, so the layout fell back to the default (Clone) each time.
    auto Edid = BuildEdid(Mode.Width, Mode.Height, Mode.RefreshHz, kEdidSerial);
    m_Edid.assign(Edid.begin(), Edid.end());

    WDF_OBJECT_ATTRIBUTES Attr;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&Attr, IndirectMonitorContextWrapper);
    Attr.EvtCleanupCallback = [](WDFOBJECT Object) {
        auto* wrapper = WdfObjectGet_IndirectMonitorContextWrapper(Object);
        if (wrapper)
        {
            wrapper->Cleanup();
        }
    };

    IDDCX_MONITOR_INFO MonitorInfo = {};
    MonitorInfo.Size = sizeof(MonitorInfo);
    MonitorInfo.MonitorType = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL;
    MonitorInfo.ConnectorIndex = 0;
    MonitorInfo.MonitorDescription.Size = sizeof(MonitorInfo.MonitorDescription);
    MonitorInfo.MonitorDescription.Type = IDDCX_MONITOR_DESCRIPTION_TYPE_EDID;
    MonitorInfo.MonitorDescription.DataSize = static_cast<UINT>(m_Edid.size());
    MonitorInfo.MonitorDescription.pData = m_Edid.data();
    MonitorInfo.MonitorContainerId = kMonitorContainerId;

    IDARG_IN_MONITORCREATE MonitorCreate = {};
    MonitorCreate.ObjectAttributes = &Attr;
    MonitorCreate.pMonitorInfo = &MonitorInfo;

    IDARG_OUT_MONITORCREATE MonitorCreateOut;
    NTSTATUS Status = IddCxMonitorCreate(m_Adapter, &MonitorCreate, &MonitorCreateOut);
    if (!NT_SUCCESS(Status))
    {
        Log(L"IddCxMonitorCreate failed 0x%08X", Status);
        return Status;
    }

    auto* wrapper = WdfObjectGet_IndirectMonitorContextWrapper(MonitorCreateOut.MonitorObject);
    wrapper->pContext = new IndirectMonitorContext(MonitorCreateOut.MonitorObject, Mode);

    IDARG_OUT_MONITORARRIVAL ArrivalOut;
    Status = IddCxMonitorArrival(MonitorCreateOut.MonitorObject, &ArrivalOut);
    if (!NT_SUCCESS(Status))
    {
        Log(L"IddCxMonitorArrival failed 0x%08X", Status);
        WdfObjectDelete(MonitorCreateOut.MonitorObject);
        return Status;
    }

    m_Monitor = MonitorCreateOut.MonitorObject;
    m_MonitorId = Id;
    Touch();
    *OutId = Id;
    Log(L"monitor #%u arrived: %ux%u@%u", Id, Mode.Width, Mode.Height, Mode.RefreshHz);
    return STATUS_SUCCESS;
}

void IndirectDeviceContext::DepartLocked()
{
    if (!m_Monitor)
    {
        return;
    }
    NTSTATUS Status = IddCxMonitorDeparture(m_Monitor);
    Log(L"monitor #%u departed: 0x%08X", m_MonitorId, Status);
    m_Monitor = nullptr;
    m_MonitorId = 0;
}

NTSTATUS IndirectDeviceContext::RemoveMonitor(UINT32 Id)
{
    std::lock_guard<std::mutex> lock(m_Lock);
    if (!m_Monitor)
    {
        return Id == UD_ALL_MONITORS ? STATUS_SUCCESS : STATUS_NOT_FOUND;
    }
    if (Id != UD_ALL_MONITORS && Id != m_MonitorId)
    {
        return STATUS_NOT_FOUND;
    }
    DepartLocked();
    return STATUS_SUCCESS;
}

void IndirectDeviceContext::WatchdogLoop()
{
    while (WaitForSingleObject(m_StopEvent, 1000) == WAIT_TIMEOUT)
    {
        std::lock_guard<std::mutex> lock(m_Lock);
        if (m_Monitor && GetTickCount64() - m_LastTouch.load() > UD_WATCHDOG_TIMEOUT_MS)
        {
            Log(L"watchdog: host silent for %u ms, detaching monitor", UD_WATCHDOG_TIMEOUT_MS);
            DepartLocked();
        }
    }
}

// ---------------------------------------------------------------------------
// IddCx callbacks
// ---------------------------------------------------------------------------

_Use_decl_annotations_
NTSTATUS IddAdapterInitFinished(IDDCX_ADAPTER AdapterObject, const IDARG_IN_ADAPTER_INIT_FINISHED* pInArgs)
{
    // May run before IddCxAdapterInitAsync has returned to InitAdapter(), i.e. before the
    // adapter's back pointer is set. Then park the status for InitAdapter() to deliver.
    auto* wrapper = WdfObjectGet_IndirectDeviceContextWrapper(AdapterObject);
    if (!wrapper)
    {
        Log(L"InitFinished: adapter has no context (0x%08X)", pInArgs->AdapterInitStatus);
        return STATUS_SUCCESS;
    }
    AcquireSRWLockExclusive(&wrapper->InitLock);
    wrapper->InitFinished = true;
    wrapper->InitStatus = pInArgs->AdapterInitStatus;
    IndirectDeviceContext* ctx = wrapper->pContext;
    ReleaseSRWLockExclusive(&wrapper->InitLock);

    if (ctx)
    {
        ctx->OnAdapterInitFinished(pInArgs->AdapterInitStatus);
    }
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS IddAdapterCommitModes(IDDCX_ADAPTER AdapterObject, const IDARG_IN_COMMITMODES* pInArgs)
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(pInArgs);
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS IddParseMonitorDescription(const IDARG_IN_PARSEMONITORDESCRIPTION* pInArgs, IDARG_OUT_PARSEMONITORDESCRIPTION* pOutArgs)
{
    // The EDID is ours and describes the requested mode; report the mode list directly.
    const auto Modes = BuildModeList(GetRequestedMode());
    pOutArgs->MonitorModeBufferOutputCount = static_cast<UINT>(Modes.size());
    if (pInArgs->MonitorModeBufferInputCount < Modes.size())
    {
        return pInArgs->MonitorModeBufferInputCount > 0 ? STATUS_BUFFER_TOO_SMALL : STATUS_SUCCESS;
    }
    for (size_t i = 0; i < Modes.size(); ++i)
    {
        pInArgs->pMonitorModes[i] = CreateMonitorMode(Modes[i], IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR);
    }
    pOutArgs->PreferredMonitorModeIdx = 0;
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS IddMonitorGetDefaultModes(IDDCX_MONITOR MonitorObject, const IDARG_IN_GETDEFAULTDESCRIPTIONMODES* pInArgs,
                                   IDARG_OUT_GETDEFAULTDESCRIPTIONMODES* pOutArgs)
{
    // Only used for monitors without a description; ours always has an EDID.
    auto* ctx = MonitorContextOf(MonitorObject);
    const auto Modes = BuildModeList(ctx ? ctx->Mode() : GetRequestedMode());
    pOutArgs->DefaultMonitorModeBufferOutputCount = static_cast<UINT>(Modes.size());
    if (pInArgs->DefaultMonitorModeBufferInputCount < Modes.size())
    {
        return pInArgs->DefaultMonitorModeBufferInputCount > 0 ? STATUS_BUFFER_TOO_SMALL : STATUS_SUCCESS;
    }
    for (size_t i = 0; i < Modes.size(); ++i)
    {
        pInArgs->pDefaultMonitorModes[i] = CreateMonitorMode(Modes[i], IDDCX_MONITOR_MODE_ORIGIN_DRIVER);
    }
    pOutArgs->PreferredMonitorModeIdx = 0;
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS IddMonitorQueryModes(IDDCX_MONITOR MonitorObject, const IDARG_IN_QUERYTARGETMODES* pInArgs,
                              IDARG_OUT_QUERYTARGETMODES* pOutArgs)
{
    auto* ctx = MonitorContextOf(MonitorObject);
    const auto Modes = BuildModeList(ctx ? ctx->Mode() : GetRequestedMode());
    pOutArgs->TargetModeBufferOutputCount = static_cast<UINT>(Modes.size());
    if (pInArgs->TargetModeBufferInputCount >= Modes.size())
    {
        for (size_t i = 0; i < Modes.size(); ++i)
        {
            pInArgs->pTargetModes[i] = CreateTargetMode(Modes[i]);
        }
    }
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS IddMonitorAssignSwapChain(IDDCX_MONITOR MonitorObject, const IDARG_IN_SETSWAPCHAIN* pInArgs)
{
    if (auto* ctx = MonitorContextOf(MonitorObject))
    {
        ctx->AssignSwapChain(pInArgs->hSwapChain, pInArgs->RenderAdapterLuid, pInArgs->hNextSurfaceAvailable);
    }
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS IddMonitorUnassignSwapChain(IDDCX_MONITOR MonitorObject)
{
    if (auto* ctx = MonitorContextOf(MonitorObject))
    {
        ctx->UnassignSwapChain();
    }
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
VOID IddDeviceIoControl(WDFDEVICE Device, WDFREQUEST Request, size_t OutputBufferLength, size_t InputBufferLength,
                        ULONG IoControlCode)
{
    UNREFERENCED_PARAMETER(OutputBufferLength);
    UNREFERENCED_PARAMETER(InputBufferLength);

    auto* ctx = DeviceContextOf(Device);
    if (!ctx)
    {
        Log(L"IOCTL 0x%08X: device has no context", IoControlCode);
        WdfRequestComplete(Request, STATUS_DEVICE_NOT_READY);
        return;
    }
    ctx->Touch();

    NTSTATUS Status = STATUS_INVALID_DEVICE_REQUEST;
    ULONG_PTR Information = 0;

    switch (IoControlCode)
    {
    case IOCTL_UD_ADD_MONITOR:
    {
        PVOID InBuf = nullptr;
        PVOID OutBuf = nullptr;
        size_t Len = 0;
        Status = WdfRequestRetrieveInputBuffer(Request, sizeof(UD_ADD_MONITOR_IN), &InBuf, &Len);
        if (!NT_SUCCESS(Status))
        {
            break;
        }
        // METHOD_BUFFERED: input and output share one buffer — copy the input first.
        const UD_ADD_MONITOR_IN In = *static_cast<UD_ADD_MONITOR_IN*>(InBuf);
        Status = WdfRequestRetrieveOutputBuffer(Request, sizeof(UD_ADD_MONITOR_OUT), &OutBuf, &Len);
        if (!NT_SUCCESS(Status))
        {
            break;
        }
        UINT32 Id = 0;
        Status = ctx->AddMonitor(In, &Id);
        if (NT_SUCCESS(Status))
        {
            static_cast<UD_ADD_MONITOR_OUT*>(OutBuf)->MonitorId = Id;
            Information = sizeof(UD_ADD_MONITOR_OUT);
        }
        break;
    }
    case IOCTL_UD_REMOVE_MONITOR:
    {
        PVOID InBuf = nullptr;
        size_t Len = 0;
        Status = WdfRequestRetrieveInputBuffer(Request, sizeof(UD_REMOVE_MONITOR_IN), &InBuf, &Len);
        if (NT_SUCCESS(Status))
        {
            Status = ctx->RemoveMonitor(static_cast<UD_REMOVE_MONITOR_IN*>(InBuf)->MonitorId);
        }
        break;
    }
    case IOCTL_UD_PING:
        Status = STATUS_SUCCESS;
        break;
    default:
        break;
    }

    WdfRequestCompleteWithInformation(Request, Status, Information);
}
