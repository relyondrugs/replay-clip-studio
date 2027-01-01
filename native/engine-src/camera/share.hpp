#pragma once
// The memory that the recorder and the virtual camera share. The recorder writes the
// newest picture, the programs that show the camera read it. All of one person's own.
#include <windows.h>
#include <cstdint>

namespace rcam {
inline constexpr wchar_t kName[] = L"Local\\ReplayClipStudio.Camera.v1";
inline constexpr uint32_t kMagic = 0x314D4352; // "RCM1"
inline constexpr uint32_t kMaxW = 1920, kMaxH = 1080, kSlots = 3;
inline constexpr uint32_t kSlotBytes = kMaxW * kMaxH * 3 / 2; // NV12
struct Head {
    uint32_t magic;
    volatile LONG live;       // the camera is switched on
    volatile LONG64 beat;     // GetTickCount64 of the recorder's last sign of life
    volatile LONG want_h;     // height that readers ask for; the recorder takes it back to 0
    volatile LONG64 newest;   // number of the newest picture, 0 = none; it is in slot number % kSlots
    uint32_t w[kSlots], h[kSlots];
};
inline constexpr uint32_t kHeadBytes = 4096;
inline constexpr uint32_t kBytes = kHeadBytes + kSlots * kSlotBytes;
inline uint8_t* slot(Head* h, uint64_t n) { return reinterpret_cast<uint8_t*>(h) + kHeadBytes + size_t(n % kSlots) * kSlotBytes; }
}
