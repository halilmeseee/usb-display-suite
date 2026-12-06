#pragma once

#define NOMINMAX
#define WIN32_NO_STATUS
#include <windows.h>
#undef WIN32_NO_STATUS
#include <ntstatus.h>
#include <winioctl.h>
#include <bugcodes.h>
#include <wudfwdm.h>
#include <wdf.h>
#include <iddcx.h>

#include <dxgi1_5.h>
#include <d3d11_2.h>
#include <avrt.h>
#include <wrl.h>

#include <atomic>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

// Instantiate GUID_DEVINTERFACE_UD_IDD. initguid.h comes after the system headers on purpose:
// a global INITGUID would instantiate the storage GUIDs twice (winioctl.h + ntddstor.h) → C2374.
#include <initguid.h>
#include "ud_ioctl.h"

namespace UsbDisplay
{
    struct MonitorMode
    {
        UINT32 Width;
        UINT32 Height;
        UINT32 RefreshHz;
    };

    void Log(const wchar_t* Format, ...);

    // D3D11 device on the render adapter chosen by the OS for a swap chain.
    class Direct3DDevice
    {
    public:
        explicit Direct3DDevice(LUID AdapterLuid) : AdapterLuid(AdapterLuid) {}
        HRESULT Init();

        LUID AdapterLuid;
        Microsoft::WRL::ComPtr<IDXGIFactory5> DxgiFactory;
        Microsoft::WRL::ComPtr<IDXGIAdapter1> Adapter;
        Microsoft::WRL::ComPtr<ID3D11Device> Device;
        Microsoft::WRL::ComPtr<ID3D11DeviceContext> DeviceContext;
    };

    // Drains the IddCx swap chain. The pixels themselves are captured by the
    // host through DXGI Desktop Duplication, so frames are only acknowledged.
    class SwapChainProcessor
    {
    public:
        SwapChainProcessor(IDDCX_SWAPCHAIN hSwapChain, std::shared_ptr<Direct3DDevice> Device, HANDLE NewFrameEvent);
        ~SwapChainProcessor();

    private:
        static DWORD CALLBACK RunThread(LPVOID Argument);
        void Run();
        void RunCore();

        IDDCX_SWAPCHAIN m_hSwapChain;
        std::shared_ptr<Direct3DDevice> m_Device;
        HANDLE m_hAvailableBufferEvent;
        Microsoft::WRL::Wrappers::HandleT<Microsoft::WRL::Wrappers::HandleTraits::HANDLENullTraits> m_hThread;
        Microsoft::WRL::Wrappers::Event m_hTerminateEvent;
    };

    class IndirectMonitorContext
    {
    public:
        IndirectMonitorContext(IDDCX_MONITOR Monitor, const MonitorMode& Mode) : m_Monitor(Monitor), m_Mode(Mode) {}

        void AssignSwapChain(IDDCX_SWAPCHAIN SwapChain, LUID RenderAdapter, HANDLE NewFrameEvent);
        void UnassignSwapChain();
        const MonitorMode& Mode() const { return m_Mode; }

    private:
        IDDCX_MONITOR m_Monitor;
        MonitorMode m_Mode;
        std::unique_ptr<SwapChainProcessor> m_ProcessingThread;
    };

    class IndirectDeviceContext
    {
    public:
        explicit IndirectDeviceContext(WDFDEVICE WdfDevice);
        ~IndirectDeviceContext();

        void InitAdapter();
        void OnAdapterInitFinished(NTSTATUS Status);

        NTSTATUS AddMonitor(const UD_ADD_MONITOR_IN& In, UINT32* OutId);
        NTSTATUS RemoveMonitor(UINT32 Id);
        void Touch(); // any IOCTL feeds the watchdog

    private:
        void WatchdogLoop();
        void DepartLocked();

        WDFDEVICE m_WdfDevice;
        IDDCX_ADAPTER m_Adapter = nullptr;
        // STATUS_PENDING until EvtIddCxAdapterInitFinished; then its AdapterInitStatus.
        std::atomic<NTSTATUS> m_AdapterInitStatus{STATUS_PENDING};
        HANDLE m_AdapterInitDone = nullptr; // manual-reset, set when m_AdapterInitStatus is final
        std::atomic<bool> m_AdapterInitStarted{false}; // InitAdapter() ran (D0Entry reached)

        std::mutex m_Lock;
        IDDCX_MONITOR m_Monitor = nullptr;
        UINT32 m_MonitorId = 0;
        UINT32 m_NextMonitorId = 1;
        std::vector<BYTE> m_Edid;

        std::atomic<ULONGLONG> m_LastTouch{0};
        HANDLE m_StopEvent = nullptr;
        std::thread m_Watchdog;
    };

    // Mode requested by the host for the monitor being created (one monitor max).
    MonitorMode GetRequestedMode();
    void SetRequestedMode(const MonitorMode& Mode);
    std::vector<MonitorMode> BuildModeList(const MonitorMode& Preferred);
}

// WDF zero-fills context memory, so every field below starts as 0/false/nullptr
// (a zeroed SRWLOCK is SRWLOCK_INIT).
struct IndirectDeviceContextWrapper
{
    UsbDisplay::IndirectDeviceContext* pContext;
    bool Owns;

    // Adapter objects only: EvtIddCxAdapterInitFinished can run on another thread before
    // IddCxAdapterInitAsync returns, i.e. before pContext is set. The callback then parks
    // the result here and InitAdapter() delivers it once pContext is bound.
    SRWLOCK InitLock;
    bool InitFinished;
    NTSTATUS InitStatus;

    void Cleanup()
    {
        if (Owns)
        {
            delete pContext;
        }
        pContext = nullptr;
    }
};

struct IndirectMonitorContextWrapper
{
    UsbDisplay::IndirectMonitorContext* pContext;

    void Cleanup()
    {
        delete pContext;
        pContext = nullptr;
    }
};

WDF_DECLARE_CONTEXT_TYPE(IndirectDeviceContextWrapper);
WDF_DECLARE_CONTEXT_TYPE(IndirectMonitorContextWrapper);
