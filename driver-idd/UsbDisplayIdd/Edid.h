#pragma once

#include <windows.h>
#include <array>

namespace UsbDisplay
{
    // Friendly name in the EDID; the host finds the monitor by this string.
    constexpr const char kMonitorName[] = "UD Virtual";

    // EDID 1.4 base block whose preferred detailed timing is Width x Height @ RefreshHz
    // (CVT reduced-blanking-style timings; falls back to a lower rate if the
    // pixel clock does not fit in a DTD).
    std::array<BYTE, 128> BuildEdid(UINT32 Width, UINT32 Height, UINT32 RefreshHz, UINT32 Serial);
}
