// The virtual camera: a DirectShow source that shows the newest picture of the recorder.
// Windows loads it into the program that uses the camera (Discord, Zoom, a browser ...),
// so it is small, needs no runtime, opens no window and never waits for the recorder.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include "share.hpp"
#include <dshow.h>
#include <dvdmedia.h>
#include <ks.h>
#include <ksmedia.h>
#include <ksproxy.h>
#include <algorithm>
#include <atomic>
#include <cstring>
#include <mutex>
#include <new>
#include <vector>
#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")
#pragma comment(lib, "strmiids.lib")
#pragma comment(lib, "gdi32.lib")
#pragma comment(lib, "user32.lib")
#pragma comment(lib, "winmm.lib")

// {5B1C6E0A-7D0F-4B57-9C0E-6A1D2F83B7C4}
static const CLSID kClass = { 0x5b1c6e0a, 0x7d0f, 0x4b57, { 0x9c, 0x0e, 0x6a, 0x1d, 0x2f, 0x83, 0xb7, 0xc4 } };
static const wchar_t kTitle[] = L"Replay Clip Studio Camera";
static const GUID kI420 = { 0x30323449, 0, 0x10, { 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71 } };
static const GUID kNV12 = { 0x3231564e, 0, 0x10, { 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71 } };
static std::atomic<long> g_alive{ 0 };

namespace {
struct Size { LONG w, h; };
constexpr Size kSizes[] = { { 1920, 1080 }, { 1280, 720 }, { 960, 540 }, { 640, 360 } };
enum Kind { Nv12, Yuy2, I420, kKinds };
constexpr int kTypes = int(std::size(kSizes)) * kKinds;
constexpr REFERENCE_TIME kFrame = 333333;

const GUID& subtype(int k) { return k == Nv12 ? kNV12 : k == Yuy2 ? MEDIASUBTYPE_YUY2 : kI420; }
DWORD bytes(int k, Size s) { return DWORD(s.w * s.h * (k == Yuy2 ? 4 : 3) / 2); }

void clear(AM_MEDIA_TYPE& t) {
    if (t.pbFormat) CoTaskMemFree(t.pbFormat);
    if (t.pUnk) t.pUnk->Release();
    t = {};
}
HRESULT make(AM_MEDIA_TYPE& t, Size s, int k, REFERENCE_TIME frame = kFrame) {
    t = {};
    auto* v = static_cast<VIDEOINFOHEADER*>(CoTaskMemAlloc(sizeof(VIDEOINFOHEADER)));
    if (!v) return E_OUTOFMEMORY;
    *v = {};
    v->AvgTimePerFrame = frame;
    v->bmiHeader = { sizeof(BITMAPINFOHEADER), s.w, s.h, 1, WORD(k == Yuy2 ? 16 : 12), subtype(k).Data1, bytes(k, s) };
    v->dwBitRate = DWORD(std::min<ULONGLONG>(0x7fffffff, ULONGLONG(bytes(k, s)) * 8 * 10000000 / frame));
    t.majortype = MEDIATYPE_Video;
    t.subtype = subtype(k);
    t.bFixedSizeSamples = TRUE;
    t.lSampleSize = bytes(k, s);
    t.formattype = FORMAT_VideoInfo;
    t.cbFormat = sizeof(VIDEOINFOHEADER);
    t.pbFormat = reinterpret_cast<BYTE*>(v);
    return S_OK;
}
HRESULT make_nth(AM_MEDIA_TYPE& t, int i) { return make(t, kSizes[i / kKinds], i % kKinds); }
HRESULT copy(AM_MEDIA_TYPE& to, const AM_MEDIA_TYPE& t) {
    to = t;
    if (to.pUnk) to.pUnk->AddRef();
    to.pbFormat = nullptr;
    if (t.cbFormat) {
        to.pbFormat = static_cast<BYTE*>(CoTaskMemAlloc(t.cbFormat));
        if (!to.pbFormat) { to.cbFormat = 0; clear(to); return E_OUTOFMEMORY; }
        std::memcpy(to.pbFormat, t.pbFormat, t.cbFormat);
    }
    return S_OK;
}
struct Picked { Size size; int kind; REFERENCE_TIME frame; };
// What is asked for, if this camera offers it.
bool read(const AM_MEDIA_TYPE* t, Picked& p) {
    if (!t || t->majortype != MEDIATYPE_Video || t->formattype != FORMAT_VideoInfo || !t->pbFormat || t->cbFormat < sizeof(VIDEOINFOHEADER)) return false;
    const auto* v = reinterpret_cast<const VIDEOINFOHEADER*>(t->pbFormat);
    for (int k = 0; k < kKinds; ++k)
        if (t->subtype == subtype(k))
            for (const Size s : kSizes)
                if (v->bmiHeader.biWidth == s.w && std::abs(v->bmiHeader.biHeight) == s.h) {
                    p = { s, k, std::clamp<REFERENCE_TIME>(v->AvgTimePerFrame, kFrame, 2000000) };
                    return true;
                }
    return false;
}

// ---------------------------------------------------------------- the pictures
class Pictures {
    HANDLE map = nullptr;
    rcam::Head* head = nullptr;
    DWORD looked = 0;
    std::vector<uint8_t> frame; // NV12 in the recorder's size
    Size have{};
    Size still_size{};
    std::vector<uint8_t> still;

    void close() {
        if (head) UnmapViewOfFile(head);
        if (map) CloseHandle(map);
        head = nullptr; map = nullptr;
    }
    bool take(LONG want_h) {
        if (!head) {
            const DWORD now = GetTickCount();
            if (looked && now - looked < 500) return false;
            looked = now | 1;
            map = OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, FALSE, rcam::kName);
            if (map) head = static_cast<rcam::Head*>(MapViewOfFile(map, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, rcam::kBytes));
            if (!head) { close(); return false; }
        }
        if (head->magic != rcam::kMagic || !head->live || GetTickCount64() - uint64_t(head->beat) > 3000) { close(); have = {}; return false; }
        if (head->want_h < want_h) InterlockedExchange(&head->want_h, want_h);
        for (int tries = 0; tries < 3; ++tries) {
            const LONG64 n = head->newest;
            if (n <= 0) break;
            const uint32_t w = head->w[n % rcam::kSlots], h = head->h[n % rcam::kSlots];
            if (!w || !h || w > rcam::kMaxW || h > rcam::kMaxH || (w | h) & 1) break;
            frame.resize(size_t(w) * h * 3 / 2);
            std::memcpy(frame.data(), rcam::slot(head, uint64_t(n)), frame.size());
            MemoryBarrier();
            if (head->newest - n < LONG64(rcam::kSlots) - 1) { have = { LONG(w), LONG(h) }; return true; }
        }
        return have.w > 0;
    }
    // Shown while the camera is switched off in the app.
    void draw_still(Size s) {
        if (still_size.w == s.w && still_size.h == s.h) return;
        still_size = s;
        still.assign(size_t(s.w) * s.h * 3 / 2, 128);
        std::fill_n(still.begin(), size_t(s.w) * s.h, uint8_t(27));
        HDC dc = CreateCompatibleDC(nullptr);
        BITMAPINFO bi{};
        bi.bmiHeader = { sizeof(BITMAPINFOHEADER), s.w, -s.h, 1, 32, BI_RGB };
        void* px = nullptr;
        HBITMAP bmp = dc ? CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &px, nullptr, 0) : nullptr;
        if (bmp && px) {
            HGDIOBJ old = SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, RGB(255, 255, 255));
            auto text = [&](const wchar_t* t, LONG size, int weight, LONG middle) {
                HFONT f = CreateFontW(-size, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, 0, 0, ANTIALIASED_QUALITY, 0, L"Segoe UI");
                HGDIOBJ was = SelectObject(dc, f);
                RECT r{ 0, middle - size, s.w, middle + size };
                DrawTextW(dc, t, -1, &r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, was);
                DeleteObject(f);
            };
            text(L"Replay Clip Studio", s.h / 14, FW_SEMIBOLD, s.h * 46 / 100);
            text(L"The virtual camera is off. Start it in the app.", s.h / 28, FW_NORMAL, s.h * 55 / 100);
            GdiFlush();
            const auto* p = static_cast<const uint8_t*>(px);
            for (size_t i = 0; i < size_t(s.w) * s.h; ++i) still[i] = uint8_t(27 + p[i * 4 + 1] * 190 / 255);
            SelectObject(dc, old);
        }
        if (bmp) DeleteObject(bmp);
        if (dc) DeleteDC(dc);
    }
public:
    ~Pictures() { close(); }
    void fill(BYTE* out, const Picked& p) {
        const Size s = p.size;
        const uint8_t* src; Size from;
        if (take(s.h)) { src = frame.data(); from = have; still = {}; still_size = {}; }
        else { draw_still(s); src = still.data(); from = s; }
        const bool same = from.w == s.w && from.h == s.h;
        const uint8_t* uv = src + size_t(from.w) * from.h;
        auto row = [&](const uint8_t* base, LONG y, LONG rows, LONG from_rows) { return base + size_t(same ? y : y * from_rows / rows) * from.w; };
        auto col = [&](LONG x, LONG cols, LONG from_cols) { return same ? x : x * from_cols / cols; };
        if (p.kind == Yuy2) {
            for (LONG y = 0; y < s.h; ++y) {
                const uint8_t* a = row(src, y, s.h, from.h); const uint8_t* c = row(uv, y / 2, s.h / 2, from.h / 2);
                for (LONG x = 0; x < s.w; x += 2, out += 4) {
                    const LONG u = col(x / 2, s.w / 2, from.w / 2) * 2;
                    out[0] = a[col(x, s.w, from.w)]; out[1] = c[u]; out[2] = a[col(x + 1, s.w, from.w)]; out[3] = c[u + 1];
                }
            }
            return;
        }
        for (LONG y = 0; y < s.h; ++y, out += s.w) {
            const uint8_t* a = row(src, y, s.h, from.h);
            if (same) std::memcpy(out, a, size_t(s.w)); else for (LONG x = 0; x < s.w; ++x) out[x] = a[col(x, s.w, from.w)];
        }
        uint8_t* v = out + size_t(s.w) * s.h / 4;
        for (LONG y = 0; y < s.h / 2; ++y) {
            const uint8_t* c = row(uv, y, s.h / 2, from.h / 2);
            for (LONG x = 0; x < s.w / 2; ++x) {
                const LONG u = col(x, s.w / 2, from.w / 2) * 2;
                if (p.kind == Nv12) { *out++ = c[u]; *out++ = c[u + 1]; } else { *out++ = c[u]; *v++ = c[u + 1]; }
            }
        }
    }
};

// ---------------------------------------------------------------- COM parts
template<class T> struct Counted : T {
    std::atomic<long> refs{ 1 };
    Counted() { ++g_alive; }
    virtual ~Counted() { --g_alive; }
    STDMETHODIMP_(ULONG) AddRef() override { return ULONG(++refs); }
    STDMETHODIMP_(ULONG) Release() override { const long n = --refs; if (!n) delete this; return ULONG(n); }
};
struct EnumTypes final : Counted<IEnumMediaTypes> {
    int at = 0; bool fixed = false; Picked only{};
    HRESULT nth(int i, AM_MEDIA_TYPE& t) const { return fixed ? make(t, only.size, only.kind, only.frame) : make_nth(t, i); }
    int count() const { return fixed ? 1 : kTypes; }
    STDMETHODIMP QueryInterface(REFIID r, void** o) override {
        if (!o) return E_POINTER;
        if (r == IID_IUnknown || r == IID_IEnumMediaTypes) { *o = static_cast<IEnumMediaTypes*>(this); AddRef(); return S_OK; }
        *o = nullptr; return E_NOINTERFACE;
    }
    STDMETHODIMP Next(ULONG n, AM_MEDIA_TYPE** o, ULONG* got) override {
        if (!o || (n > 1 && !got)) return E_POINTER;
        ULONG k = 0;
        for (; k < n && at < count(); ++k) {
            o[k] = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE)));
            if (!o[k]) break;
            if (FAILED(nth(at, *o[k]))) { CoTaskMemFree(o[k]); break; }
            ++at;
        }
        if (got) *got = k;
        return k == n ? S_OK : S_FALSE;
    }
    STDMETHODIMP Skip(ULONG n) override { at = int(std::min<ULONGLONG>(ULONGLONG(at) + n, ULONGLONG(count()))); return at < count() ? S_OK : S_FALSE; }
    STDMETHODIMP Reset() override { at = 0; return S_OK; }
    STDMETHODIMP Clone(IEnumMediaTypes** o) override {
        if (!o) return E_POINTER;
        auto* e = new (std::nothrow) EnumTypes; if (!e) return E_OUTOFMEMORY;
        e->at = at; e->fixed = fixed; e->only = only; *o = e; return S_OK;
    }
};

class Camera;
// The pin lives inside the camera and shares its count.
class Pin final : public IPin, public IAMStreamConfig, public IKsPropertySet, public IQualityControl {
public:
    Camera& cam;
    IPin* peer = nullptr;
    IMemInputPin* input = nullptr;
    IMemAllocator* pool = nullptr;
    AM_MEDIA_TYPE type{};       // of the connection
    Picked now{ kSizes[0], Nv12, kFrame };
    Picked chosen{}; bool is_chosen = false;
    HANDLE thread = nullptr, quit = nullptr;
    std::atomic<bool> flushing{ false };
    explicit Pin(Camera& c) : cam(c) {}
    ~Pin() { drop(); }
    void drop() {
        if (pool) { pool->Decommit(); pool->Release(); pool = nullptr; }
        if (input) { input->Release(); input = nullptr; }
        if (peer) { peer->Release(); peer = nullptr; }
        clear(type);
    }
    HRESULT start(); void stop_thread(); static DWORD WINAPI entry(void*); void loop();
    HRESULT try_type(IPin* to, const AM_MEDIA_TYPE& t);

    STDMETHODIMP QueryInterface(REFIID r, void** o) override;
    STDMETHODIMP_(ULONG) AddRef() override;
    STDMETHODIMP_(ULONG) Release() override;
    // IPin
    STDMETHODIMP Connect(IPin* to, const AM_MEDIA_TYPE* t) override;
    STDMETHODIMP ReceiveConnection(IPin*, const AM_MEDIA_TYPE*) override { return E_UNEXPECTED; }
    STDMETHODIMP Disconnect() override;
    STDMETHODIMP ConnectedTo(IPin** o) override { if (!o) return E_POINTER; *o = peer; if (!peer) return VFW_E_NOT_CONNECTED; peer->AddRef(); return S_OK; }
    STDMETHODIMP ConnectionMediaType(AM_MEDIA_TYPE* t) override { if (!t) return E_POINTER; if (!peer) { *t = {}; return VFW_E_NOT_CONNECTED; } return copy(*t, type); }
    STDMETHODIMP QueryPinInfo(PIN_INFO* i) override;
    STDMETHODIMP QueryDirection(PIN_DIRECTION* d) override { if (!d) return E_POINTER; *d = PINDIR_OUTPUT; return S_OK; }
    STDMETHODIMP QueryId(LPWSTR* o) override {
        if (!o) return E_POINTER;
        *o = static_cast<LPWSTR>(CoTaskMemAlloc(16)); if (!*o) return E_OUTOFMEMORY;
        wcscpy_s(*o, 8, L"Output"); return S_OK;
    }
    STDMETHODIMP QueryAccept(const AM_MEDIA_TYPE* t) override { Picked p; return read(t, p) ? S_OK : S_FALSE; }
    STDMETHODIMP EnumMediaTypes(IEnumMediaTypes** o) override {
        if (!o) return E_POINTER;
        auto* e = new (std::nothrow) EnumTypes; if (!e) return E_OUTOFMEMORY;
        e->fixed = is_chosen; e->only = chosen; *o = e; return S_OK;
    }
    STDMETHODIMP QueryInternalConnections(IPin**, ULONG*) override { return E_NOTIMPL; }
    STDMETHODIMP EndOfStream() override { return E_UNEXPECTED; }
    STDMETHODIMP BeginFlush() override { return E_UNEXPECTED; }
    STDMETHODIMP EndFlush() override { return E_UNEXPECTED; }
    STDMETHODIMP NewSegment(REFERENCE_TIME, REFERENCE_TIME, double) override { return S_OK; }
    // IAMStreamConfig
    STDMETHODIMP SetFormat(AM_MEDIA_TYPE* t) override;
    STDMETHODIMP GetFormat(AM_MEDIA_TYPE** o) override {
        if (!o) return E_POINTER;
        *o = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE))); if (!*o) return E_OUTOFMEMORY;
        const Picked p = is_chosen ? chosen : now;
        const HRESULT hr = make(**o, p.size, p.kind, p.frame);
        if (FAILED(hr)) { CoTaskMemFree(*o); *o = nullptr; }
        return hr;
    }
    STDMETHODIMP GetNumberOfCapabilities(int* n, int* size) override { if (!n || !size) return E_POINTER; *n = kTypes; *size = sizeof(VIDEO_STREAM_CONFIG_CAPS); return S_OK; }
    STDMETHODIMP GetStreamCaps(int i, AM_MEDIA_TYPE** o, BYTE* caps) override {
        if (!o || !caps) return E_POINTER;
        if (i < 0) return E_INVALIDARG;
        if (i >= kTypes) return S_FALSE;
        *o = static_cast<AM_MEDIA_TYPE*>(CoTaskMemAlloc(sizeof(AM_MEDIA_TYPE))); if (!*o) return E_OUTOFMEMORY;
        const HRESULT hr = make_nth(**o, i);
        if (FAILED(hr)) { CoTaskMemFree(*o); *o = nullptr; return hr; }
        const Size s = kSizes[i / kKinds]; const SIZE z{ s.w, s.h };
        VIDEO_STREAM_CONFIG_CAPS c{};
        c.guid = FORMAT_VideoInfo;
        c.InputSize = c.MinCroppingSize = c.MaxCroppingSize = c.MinOutputSize = c.MaxOutputSize = z;
        c.CropGranularityX = c.CropGranularityY = c.CropAlignX = c.CropAlignY = 1;
        c.OutputGranularityX = c.OutputGranularityY = 1;
        c.MinFrameInterval = kFrame; c.MaxFrameInterval = 2000000;
        c.MinBitsPerSecond = LONG(bytes(i % kKinds, s)) * 8 * 5;
        c.MaxBitsPerSecond = LONG(std::min<LONGLONG>(0x7fffffff, LONGLONG(bytes(i % kKinds, s)) * 8 * 30));
        std::memcpy(caps, &c, sizeof c);
        return S_OK;
    }
    // IKsPropertySet: this is a capture pin
    STDMETHODIMP Set(REFGUID, DWORD, LPVOID, DWORD, LPVOID, DWORD) override { return E_NOTIMPL; }
    STDMETHODIMP Get(REFGUID set, DWORD id, LPVOID, DWORD, LPVOID out, DWORD size, DWORD* got) override {
        if (set != AMPROPSETID_Pin) return E_PROP_SET_UNSUPPORTED;
        if (id != AMPROPERTY_PIN_CATEGORY) return E_PROP_ID_UNSUPPORTED;
        if (!out && !got) return E_POINTER;
        if (got) *got = sizeof(GUID);
        if (!out) return S_OK;
        if (size < sizeof(GUID)) return E_UNEXPECTED;
        *static_cast<GUID*>(out) = PIN_CATEGORY_CAPTURE;
        return S_OK;
    }
    STDMETHODIMP QuerySupported(REFGUID set, DWORD id, DWORD* s) override {
        if (set != AMPROPSETID_Pin) return E_PROP_SET_UNSUPPORTED;
        if (id != AMPROPERTY_PIN_CATEGORY) return E_PROP_ID_UNSUPPORTED;
        if (s) *s = KSPROPERTY_SUPPORT_GET;
        return S_OK;
    }
    // IQualityControl
    STDMETHODIMP Notify(IBaseFilter*, Quality) override { return S_OK; }
    STDMETHODIMP SetSink(IQualityControl*) override { return S_OK; }
};
class Camera final : public Counted<IBaseFilter>, public IAMFilterMiscFlags {
public:
    std::recursive_mutex mu;
    Pin pin{ *this };
    FILTER_STATE state = State_Stopped;
    IReferenceClock* clock = nullptr;
    IFilterGraph* graph = nullptr; // not owned, as DirectShow asks
    REFERENCE_TIME begun = 0;
    wchar_t name[128]{};
    ~Camera() override { pin.stop_thread(); if (clock) clock->Release(); }
    STDMETHODIMP_(ULONG) AddRef() override { return Counted::AddRef(); }
    STDMETHODIMP_(ULONG) Release() override { return Counted::Release(); }
    STDMETHODIMP QueryInterface(REFIID r, void** o) override {
        if (!o) return E_POINTER;
        if (r == IID_IUnknown || r == IID_IPersist || r == IID_IMediaFilter || r == IID_IBaseFilter) *o = static_cast<IBaseFilter*>(this);
        else if (r == IID_IAMFilterMiscFlags) *o = static_cast<IAMFilterMiscFlags*>(this);
        else { *o = nullptr; return E_NOINTERFACE; }
        AddRef(); return S_OK;
    }
    STDMETHODIMP_(ULONG) GetMiscFlags() override { return AM_FILTER_MISC_FLAGS_IS_SOURCE; }
    STDMETHODIMP GetClassID(CLSID* c) override { if (!c) return E_POINTER; *c = kClass; return S_OK; }
    STDMETHODIMP Stop() override {
        pin.stop_thread();
        std::lock_guard<std::recursive_mutex> lk(mu);
        if (pin.pool) pin.pool->Decommit();
        state = State_Stopped; return S_OK;
    }
    STDMETHODIMP Pause() override {
        std::lock_guard<std::recursive_mutex> lk(mu);
        if (state == State_Running) { state = State_Paused; return S_OK; } // the thread waits
        if (state == State_Stopped && pin.peer) { const HRESULT hr = pin.start(); if (FAILED(hr)) return hr; }
        state = State_Paused; return S_OK;
    }
    STDMETHODIMP Run(REFERENCE_TIME t) override {
        std::lock_guard<std::recursive_mutex> lk(mu);
        if (state == State_Stopped) { const HRESULT hr = Pause(); if (FAILED(hr)) return hr; }
        begun = t; state = State_Running; return S_OK;
    }
    STDMETHODIMP GetState(DWORD, FILTER_STATE* s) override {
        if (!s) return E_POINTER;
        *s = state; return state == State_Paused ? VFW_S_CANT_CUE : S_OK; // a live source has nothing to show while paused
    }
    STDMETHODIMP SetSyncSource(IReferenceClock* c) override {
        std::lock_guard<std::recursive_mutex> lk(mu);
        if (c) c->AddRef(); if (clock) clock->Release(); clock = c; return S_OK;
    }
    STDMETHODIMP GetSyncSource(IReferenceClock** c) override { if (!c) return E_POINTER; std::lock_guard<std::recursive_mutex> lk(mu); *c = clock; if (clock) clock->AddRef(); return S_OK; }
    STDMETHODIMP EnumPins(IEnumPins** o) override;
    STDMETHODIMP FindPin(LPCWSTR id, IPin** o) override {
        if (!o) return E_POINTER;
        if (id && !wcscmp(id, L"Output")) { *o = &pin; AddRef(); return S_OK; }
        *o = nullptr; return VFW_E_NOT_FOUND;
    }
    STDMETHODIMP QueryFilterInfo(FILTER_INFO* i) override { if (!i) return E_POINTER; wcscpy_s(i->achName, name); i->pGraph = graph; if (graph) graph->AddRef(); return S_OK; }
    STDMETHODIMP JoinFilterGraph(IFilterGraph* g, LPCWSTR n) override { graph = g; wcsncpy_s(name, n ? n : L"", _TRUNCATE); return S_OK; }
    STDMETHODIMP QueryVendorInfo(LPWSTR*) override { return E_NOTIMPL; }
};
struct EnumPinsOne final : Counted<IEnumPins> {
    Camera* cam; bool done = false;
    explicit EnumPinsOne(Camera* c) : cam(c) { cam->AddRef(); }
    ~EnumPinsOne() override { cam->Release(); }
    STDMETHODIMP QueryInterface(REFIID r, void** o) override {
        if (!o) return E_POINTER;
        if (r == IID_IUnknown || r == IID_IEnumPins) { *o = static_cast<IEnumPins*>(this); AddRef(); return S_OK; }
        *o = nullptr; return E_NOINTERFACE;
    }
    STDMETHODIMP Next(ULONG n, IPin** o, ULONG* got) override {
        if (!o || (n > 1 && !got)) return E_POINTER;
        ULONG k = 0;
        if (n && !done) { o[0] = &cam->pin; cam->AddRef(); done = true; k = 1; }
        if (got) *got = k;
        return k == n ? S_OK : S_FALSE;
    }
    STDMETHODIMP Skip(ULONG n) override { if (n) { if (done || n > 1) { done = true; return S_FALSE; } done = true; } return S_OK; }
    STDMETHODIMP Reset() override { done = false; return S_OK; }
    STDMETHODIMP Clone(IEnumPins** o) override { if (!o) return E_POINTER; auto* e = new (std::nothrow) EnumPinsOne(cam); if (!e) return E_OUTOFMEMORY; e->done = done; *o = e; return S_OK; }
};
STDMETHODIMP Camera::EnumPins(IEnumPins** o) { if (!o) return E_POINTER; *o = new (std::nothrow) EnumPinsOne(this); return *o ? S_OK : E_OUTOFMEMORY; }

STDMETHODIMP Pin::QueryInterface(REFIID r, void** o) {
    if (!o) return E_POINTER;
    if (r == IID_IUnknown || r == IID_IPin) *o = static_cast<IPin*>(this);
    else if (r == IID_IAMStreamConfig) *o = static_cast<IAMStreamConfig*>(this);
    else if (r == IID_IKsPropertySet) *o = static_cast<IKsPropertySet*>(this);
    else if (r == IID_IQualityControl) *o = static_cast<IQualityControl*>(this);
    else { *o = nullptr; return E_NOINTERFACE; }
    AddRef(); return S_OK;
}
STDMETHODIMP_(ULONG) Pin::AddRef() { return cam.AddRef(); }
STDMETHODIMP_(ULONG) Pin::Release() { return cam.Release(); }
STDMETHODIMP Pin::QueryPinInfo(PIN_INFO* i) {
    if (!i) return E_POINTER;
    i->pFilter = &cam; cam.AddRef(); i->dir = PINDIR_OUTPUT; wcscpy_s(i->achName, L"Output"); return S_OK;
}
STDMETHODIMP Pin::SetFormat(AM_MEDIA_TYPE* t) {
    std::lock_guard<std::recursive_mutex> lk(cam.mu);
    if (cam.state != State_Stopped) return VFW_E_NOT_STOPPED;
    if (!t) { is_chosen = false; return S_OK; }
    Picked p;
    if (!read(t, p)) return VFW_E_INVALIDMEDIATYPE;
    chosen = p; is_chosen = true;
    if (peer && cam.graph) { // already connected: connect again in the new size
        IFilterGraph2* g = nullptr;
        if (SUCCEEDED(cam.graph->QueryInterface(IID_PPV_ARGS(&g)))) { AM_MEDIA_TYPE m; if (SUCCEEDED(make(m, p.size, p.kind, p.frame))) { g->ReconnectEx(this, &m); clear(m); } g->Release(); }
    }
    return S_OK;
}
HRESULT Pin::try_type(IPin* to, const AM_MEDIA_TYPE& t) {
    Picked p;
    if (!read(&t, p)) return VFW_E_TYPE_NOT_ACCEPTED;
    if (is_chosen && (p.size.w != chosen.size.w || p.size.h != chosen.size.h || p.kind != chosen.kind)) return VFW_E_TYPE_NOT_ACCEPTED;
    AM_MEDIA_TYPE mine;
    HRESULT hr = make(mine, p.size, p.kind, is_chosen ? chosen.frame : p.frame);
    if (FAILED(hr)) return hr;
    // QueryAccept is not asked: some programs always say no there and then take the type.
    peer = to; peer->AddRef(); type = mine; now = p; if (is_chosen) now.frame = chosen.frame;
    hr = to->ReceiveConnection(this, &type);
    if (SUCCEEDED(hr)) hr = to->QueryInterface(IID_PPV_ARGS(&input));
    if (SUCCEEDED(hr)) {
        ALLOCATOR_PROPERTIES want{ 3, LONG(bytes(now.kind, now.size)), 1, 0 }, got{}, ask{};
        if (SUCCEEDED(input->GetAllocatorRequirements(&ask))) { want.cBuffers = std::max(want.cBuffers, ask.cBuffers); want.cbAlign = std::max(1l, ask.cbAlign); want.cbPrefix = std::max(0l, ask.cbPrefix); }
        auto fits = [&](IMemAllocator* a) { return SUCCEEDED(a->SetProperties(&want, &got)) && got.cbBuffer >= want.cbBuffer && SUCCEEDED(input->NotifyAllocator(a, FALSE)); };
        hr = input->GetAllocator(&pool);
        if (FAILED(hr) || !pool || !fits(pool)) {
            if (pool) { pool->Release(); pool = nullptr; }
            hr = CoCreateInstance(CLSID_MemoryAllocator, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&pool));
            if (SUCCEEDED(hr) && !fits(pool)) hr = VFW_E_NO_ALLOCATOR;
        } else hr = S_OK;
    }
    if (FAILED(hr)) { to->Disconnect(); drop(); }
    return hr;
}
STDMETHODIMP Pin::Connect(IPin* to, const AM_MEDIA_TYPE* t) {
    if (!to) return E_POINTER;
    std::lock_guard<std::recursive_mutex> lk(cam.mu);
    if (peer) return VFW_E_ALREADY_CONNECTED;
    if (cam.state != State_Stopped) return VFW_E_NOT_STOPPED;
    Picked p;
    if (t && read(t, p)) return try_type(to, *t);
    for (int i = 0; i < kTypes; ++i) { // a partly given type narrows what is tried
        AM_MEDIA_TYPE m;
        if (FAILED(is_chosen ? make(m, chosen.size, chosen.kind, chosen.frame) : make_nth(m, i))) return E_OUTOFMEMORY;
        const bool may = !t || ((t->majortype == GUID_NULL || t->majortype == m.majortype) && (t->subtype == GUID_NULL || t->subtype == m.subtype) && (t->formattype == GUID_NULL || (t->formattype == m.formattype && !t->pbFormat)));
        const HRESULT hr = may ? try_type(to, m) : VFW_E_TYPE_NOT_ACCEPTED;
        clear(m);
        if (SUCCEEDED(hr)) return hr;
        if (is_chosen) break;
    }
    return VFW_E_NO_ACCEPTABLE_TYPES;
}
STDMETHODIMP Pin::Disconnect() {
    std::lock_guard<std::recursive_mutex> lk(cam.mu);
    if (cam.state != State_Stopped) return VFW_E_NOT_STOPPED;
    if (!peer) return S_FALSE;
    drop(); return S_OK;
}
HRESULT Pin::start() {
    if (thread) return S_OK;
    HRESULT hr = pool->Commit();
    if (FAILED(hr)) return hr;
    quit = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    // The module stays loaded for as long as its thread runs.
    HMODULE self = nullptr;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, reinterpret_cast<LPCWSTR>(&Pin::entry), &self);
    thread = quit ? CreateThread(nullptr, 0, entry, this, 0, nullptr) : nullptr;
    if (!thread) { if (quit) CloseHandle(quit); quit = nullptr; if (self) FreeLibrary(self); pool->Decommit(); return E_OUTOFMEMORY; }
    return S_OK;
}
void Pin::stop_thread() {
    if (!thread) return;
    SetEvent(quit);
    if (pool) pool->Decommit(); // wakes a wait for a free buffer
    WaitForSingleObject(thread, INFINITE);
    CloseHandle(thread); CloseHandle(quit);
    thread = quit = nullptr;
}
DWORD WINAPI Pin::entry(void* p) {
    CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    static_cast<Pin*>(p)->loop();
    CoUninitialize();
    HMODULE self = nullptr;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, reinterpret_cast<LPCWSTR>(&Pin::entry), &self);
    FreeLibraryAndExitThread(self, 0);
}
void Pin::loop() {
    Pictures pictures;
    LARGE_INTEGER f, t0, t;
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&t0);
    LONGLONG n = 0;
    bool first = true;
    REFERENCE_TIME before = -1;
    timeBeginPeriod(1);
    for (;;) {
        // Even steps, whatever the last one cost.
        QueryPerformanceCounter(&t);
        const LONGLONG at = (t.QuadPart - t0.QuadPart) * 10000000 / f.QuadPart, due = n * now.frame;
        if (at - due > now.frame * 5) { t0 = t; n = 0; }
        if (WaitForSingleObject(quit, DWORD(std::clamp<LONGLONG>((due - at) / 10000, 0, 1000))) == WAIT_OBJECT_0) break;
        ++n;
        if (cam.state != State_Running) continue;
        IMediaSample* s = nullptr;
        if (FAILED(pool->GetBuffer(&s, nullptr, nullptr, 0)) || !s) { if (WaitForSingleObject(quit, 5) == WAIT_OBJECT_0) break; continue; }
        AM_MEDIA_TYPE* change = nullptr; // a renderer may ask for its own row length; keep the agreed one
        if (s->GetMediaType(&change) == S_OK && change) { clear(*change); CoTaskMemFree(change); s->SetMediaType(nullptr); }
        BYTE* p = nullptr;
        const LONG size = LONG(bytes(now.kind, now.size));
        if (SUCCEEDED(s->GetPointer(&p)) && p && s->GetSize() >= size) {
            pictures.fill(p, now);
            s->SetActualDataLength(size);
            REFERENCE_TIME a = 0;
            IReferenceClock* c = nullptr;
            cam.GetSyncSource(&c);
            if (c) { c->GetTime(&a); a -= cam.begun; c->Release(); }
            else { QueryPerformanceCounter(&t); a = (t.QuadPart - t0.QuadPart) * 10000000 / f.QuadPart; }
            a = std::max<REFERENCE_TIME>(a, before + 1);
            before = a;
            REFERENCE_TIME b = a + now.frame;
            s->SetTime(&a, &b); s->SetMediaTime(nullptr, nullptr);
            s->SetSyncPoint(TRUE); s->SetPreroll(FALSE); s->SetDiscontinuity(first);
            first = false;
            input->Receive(s);
        }
        s->Release();
    }
    timeEndPeriod(1);
}

struct Factory final : Counted<IClassFactory> {
    STDMETHODIMP QueryInterface(REFIID r, void** o) override {
        if (!o) return E_POINTER;
        if (r == IID_IUnknown || r == IID_IClassFactory) { *o = static_cast<IClassFactory*>(this); AddRef(); return S_OK; }
        *o = nullptr; return E_NOINTERFACE;
    }
    STDMETHODIMP CreateInstance(IUnknown* outer, REFIID r, void** o) override {
        if (!o) return E_POINTER;
        *o = nullptr;
        if (outer) return CLASS_E_NOAGGREGATION;
        auto* c = new (std::nothrow) Camera; if (!c) return E_OUTOFMEMORY;
        const HRESULT hr = c->QueryInterface(r, o); c->Release(); return hr;
    }
    STDMETHODIMP LockServer(BOOL on) override { g_alive += on ? 1 : -1; return S_OK; }
};
}

STDAPI DllGetClassObject(REFCLSID c, REFIID r, void** o) {
    if (!o) return E_POINTER;
    *o = nullptr;
    if (c != kClass) return CLASS_E_CLASSNOTAVAILABLE;
    auto* f = new (std::nothrow) Factory; if (!f) return E_OUTOFMEMORY;
    const HRESULT hr = f->QueryInterface(r, o); f->Release(); return hr;
}
STDAPI DllCanUnloadNow() { return g_alive ? S_FALSE : S_OK; }
BOOL APIENTRY DllMain(HMODULE m, DWORD why, void*) { if (why == DLL_PROCESS_ATTACH) DisableThreadLibraryCalls(m); return TRUE; }
