#include "Edid.h"

#include <cstring>

namespace UsbDisplay
{
    namespace
    {
        constexpr UINT32 kHFront = 48, kHSync = 32, kHBack = 80; // CVT-RB horizontal blanking = 160
        constexpr UINT32 kVFront = 3, kVSync = 6, kVBackMin = 6;
        constexpr UINT32 kImageWidthMm = 270;                    // ~12.4" 16:10 panel

        UINT32 VBlankLines(UINT32 Height, UINT32 Hz)
        {
            // CVT-RB: vertical blanking must last at least 460 us.
            const double minBlankUs = 460.0;
            const double frameUs = 1000000.0 / Hz;
            UINT32 lines = static_cast<UINT32>(minBlankUs * Height / (frameUs - minBlankUs)) + 1;
            const UINT32 minimum = kVFront + kVSync + kVBackMin;
            return lines < minimum ? minimum : lines;
        }

        // Pixel clock in 10 kHz units.
        UINT64 PixelClock10k(UINT32 Width, UINT32 Height, UINT32 Hz)
        {
            const UINT64 htotal = Width + kHFront + kHSync + kHBack;
            const UINT64 vtotal = Height + VBlankLines(Height, Hz);
            return (htotal * vtotal * Hz + 5000) / 10000;
        }

        void WriteDtd(BYTE* d, UINT32 Width, UINT32 Height, UINT32 Hz)
        {
            // DTD fields are 12 bits wide and the clock is 16 bits (max 655.35 MHz).
            if (Width > 4095 || Height > 4095)
            {
                Width = 3840;
                Height = 2160;
                Hz = 60;
            }
            while (Hz > 24 && PixelClock10k(Width, Height, Hz) > 0xFFFF)
            {
                Hz = (Hz > 60) ? 60 : Hz - 6;
            }

            const UINT32 hblank = kHFront + kHSync + kHBack;
            const UINT32 vblank = VBlankLines(Height, Hz);
            UINT64 clock = PixelClock10k(Width, Height, Hz);
            if (clock > 0xFFFF)
            {
                clock = 0xFFFF;
            }
            const UINT32 himg = kImageWidthMm;
            const UINT32 vimg = kImageWidthMm * Height / Width;

            d[0] = static_cast<BYTE>(clock & 0xFF);
            d[1] = static_cast<BYTE>((clock >> 8) & 0xFF);
            d[2] = static_cast<BYTE>(Width & 0xFF);
            d[3] = static_cast<BYTE>(hblank & 0xFF);
            d[4] = static_cast<BYTE>((((Width >> 8) & 0xF) << 4) | ((hblank >> 8) & 0xF));
            d[5] = static_cast<BYTE>(Height & 0xFF);
            d[6] = static_cast<BYTE>(vblank & 0xFF);
            d[7] = static_cast<BYTE>((((Height >> 8) & 0xF) << 4) | ((vblank >> 8) & 0xF));
            d[8] = static_cast<BYTE>(kHFront & 0xFF);
            d[9] = static_cast<BYTE>(kHSync & 0xFF);
            d[10] = static_cast<BYTE>(((kVFront & 0xF) << 4) | (kVSync & 0xF));
            d[11] = static_cast<BYTE>((((kHFront >> 8) & 3) << 6) | (((kHSync >> 8) & 3) << 4) |
                                      (((kVFront >> 4) & 3) << 2) | ((kVSync >> 4) & 3));
            d[12] = static_cast<BYTE>(himg & 0xFF);
            d[13] = static_cast<BYTE>(vimg & 0xFF);
            d[14] = static_cast<BYTE>((((himg >> 8) & 0xF) << 4) | ((vimg >> 8) & 0xF));
            d[15] = 0;
            d[16] = 0;
            d[17] = 0x1A; // digital separate sync, H+ V-
        }

        void WriteTextDescriptor(BYTE* d, BYTE Tag, const char* Text)
        {
            std::memset(d, 0, 18);
            d[3] = Tag;
            size_t i = 0;
            for (; i < 13 && Text[i]; ++i)
            {
                d[5 + i] = static_cast<BYTE>(Text[i]);
            }
            if (i < 13)
            {
                d[5 + i++] = 0x0A;
            }
            for (; i < 13; ++i)
            {
                d[5 + i] = 0x20;
            }
        }
    }

    std::array<BYTE, 128> BuildEdid(UINT32 Width, UINT32 Height, UINT32 RefreshHz, UINT32 Serial)
    {
        std::array<BYTE, 128> e{};
        static const BYTE header[8] = {0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00};
        std::memcpy(&e[0], header, sizeof(header));

        // Manufacturer "UDS": 5-bit letters (A=1) → 0 10101 00100 10011.
        e[8] = 0x54;
        e[9] = 0x93;
        e[10] = 0x20; // product code 0x0120 ("120 Hz")
        e[11] = 0x01;
        e[12] = static_cast<BYTE>(Serial);
        e[13] = static_cast<BYTE>(Serial >> 8);
        e[14] = static_cast<BYTE>(Serial >> 16);
        e[15] = static_cast<BYTE>(Serial >> 24);
        e[16] = 1;    // week
        e[17] = 36;   // 1990 + 36 = 2026
        e[18] = 1;    // EDID 1.4
        e[19] = 4;
        e[20] = 0xA5; // digital, 8 bpc, DisplayPort
        e[21] = static_cast<BYTE>(kImageWidthMm / 10);
        e[22] = static_cast<BYTE>(kImageWidthMm * Height / Width / 10);
        e[23] = 120;  // gamma 2.2
        e[24] = 0x06; // RGB 4:4:4, sRGB default, preferred timing is native

        static const BYTE srgb[10] = {0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54};
        std::memcpy(&e[25], srgb, sizeof(srgb));
        // 35..37 established timings: none. 38..53 standard timings: unused.
        for (int i = 38; i < 54; i += 2)
        {
            e[i] = 0x01;
            e[i + 1] = 0x01;
        }

        WriteDtd(&e[54], Width, Height, RefreshHz);

        // Display range limits: 24-240 Hz V, 30-255 kHz H, 2550 MHz max clock.
        BYTE* r = &e[72];
        std::memset(r, 0, 18);
        r[3] = 0xFD;
        r[5] = 24;
        r[6] = 240;
        r[7] = 30;
        r[8] = 255;
        r[9] = 255;
        r[10] = 0x01; // range limits only
        r[11] = 0x0A;
        for (int i = 12; i < 18; ++i)
        {
            r[i] = 0x20;
        }

        WriteTextDescriptor(&e[90], 0xFC, kMonitorName);
        std::memset(&e[108], 0, 18);
        e[108 + 3] = 0x10; // dummy descriptor

        e[126] = 0; // no extension blocks
        BYTE sum = 0;
        for (int i = 0; i < 127; ++i)
        {
            sum = static_cast<BYTE>(sum + e[i]);
        }
        e[127] = static_cast<BYTE>(0x100 - sum);
        return e;
    }
}
