#pragma once
#include "gpu_compositor.hpp"
#include "camera_setup.hpp"
#include "hdr.hpp"

namespace rc {

// Helper to upload tightly packed PBGRA8 or BGRA8 pixels to a D3D11 texture + SRV
inline LayerTex upload_bgra_texture(
    ID3D11Device* dev,
    uint32_t w, uint32_t h,
    const void* pixels, uint32_t stride,
    bool premultiplied = true,
    bool flip_y = false)
{
    LayerTex lt;
    if (!dev || !w || !h || !pixels) return lt;
    D3D11_TEXTURE2D_DESC td{};
    td.Width = w; td.Height = h;
    td.MipLevels = td.ArraySize = td.SampleDesc.Count = 1;
    td.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    td.Usage = D3D11_USAGE_DEFAULT;
    td.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    D3D11_SUBRESOURCE_DATA init{};
    init.pSysMem = pixels;
    init.SysMemPitch = stride;
    if (FAILED(dev->CreateTexture2D(&td, &init, &lt.tex))) return {};
    if (FAILED(dev->CreateShaderResourceView(lt.tex.Get(), nullptr, &lt.srv))) return {};
    lt.width = w; lt.height = h; lt.premultiplied = premultiplied; lt.flip_y = flip_y;
    return lt;
}

inline void update_bgra_texture(
    ID3D11Device* dev,
    ID3D11DeviceContext* ctx,
    LayerTex& lt,
    uint32_t w, uint32_t h,
    const void* pixels, uint32_t stride,
    bool premultiplied = true,
    bool flip_y = false)
{
    if (!pixels || !w || !h) return;
    if (lt.tex && lt.width == w && lt.height == h) {
        ctx->UpdateSubresource(lt.tex.Get(), 0, nullptr, pixels, stride, 0);
        lt.premultiplied = premultiplied;
        lt.flip_y = flip_y;
        return;
    }
    lt = upload_bgra_texture(dev, w, h, pixels, stride, premultiplied, flip_y);
}

// Abstract runtime source leased by the compositor
class SourceInstance {
public:
    std::string id;
    std::string kind;
    std::atomic<bool> lost{false};
    std::atomic<bool> away{false}; // no new picture for now; the last one stays
    std::mutex err_mu;
    std::string last_error;
    std::atomic<uint64_t> last_frame_qpc{0};
    std::atomic<uint32_t> nat_w{0}, nat_h{0};

    virtual ~SourceInstance() = default;
    // Called on the single compositor GPU thread right before drawing.
    // Returns pointer to up-to-date GPU texture or nullptr if not yet ready.
    virtual const LayerTex* poll_texture(GpuDevice& gpu) = 0;
    virtual void stop() = 0;
    // For a source that draws its picture itself; called before the canvas is begun.
    virtual void prepare(GpuDevice&) {}
    // Optional live property updates without reopening capture session
    virtual void update_plan(const LayerPlan&) {}

    void set_error(const std::string& e) {
        std::lock_guard<std::mutex> lk(err_mu);
        last_error = e;
    }
    std::string get_error() {
        std::lock_guard<std::mutex> lk(err_mu);
        return last_error;
    }
    SourceStatus status() {
        SourceStatus s;
        s.id = id;
        s.kind = kind;
        s.width = nat_w.load();
        s.height = nat_h.load();
        s.error = get_error();
        if (lost.load()) s.state = "lost";
        else if (away.load()) s.state = "away";
        else if (!s.error.empty()) s.state = "error";
        else if (s.width > 0 && s.height > 0) s.state = "live";
        else s.state = "waiting";
        return s;
    }
};

// ---------------- 1. WGC Window or Display Capture (zero-copy GPU!) ----------------
class WgcSource : public SourceInstance {
    HWND hwnd = nullptr;
    DWORD pid = 0;
    uint64_t birth = 0;
    HMONITOR hmonitor = nullptr;
    std::wstring expected_monitor_device;
    uint64_t expected_birth = 0;
    bool is_display = false;
    uint32_t target_fps = 60;
    std::atomic<bool> capture_cursor{true};
    std::atomic<bool> show_border{false};

    gc::GraphicsCaptureItem item{nullptr};
    gc::GraphicsCaptureItem::Closed_revoker closed_revoker;
    gc::Direct3D11CaptureFramePool pool{nullptr};
    gc::GraphicsCaptureSession session{nullptr};
    dx::Direct3D11::IDirect3DDevice winrt_dev{nullptr};
    int last_pool_w = 0, last_pool_h = 0;
    std::atomic<bool> closed_flag{false};
    LayerTex owned; // survives a pause, so the clip never cuts to black
    ComPtr<ID3D11RenderTargetView> owned_rtv;
    // On an HDR screen Windows is asked for the full range, which is then made into an
    // ordinary picture here. Otherwise clips come out dark or washed out.
    float hdr_white = 0.0f; // nits of ordinary white; 0 = the screen has no HDR
    bool pool_hdr = false, hdr_failed = false, polled = false;
    std::unique_ptr<HdrToSdr> to_sdr;
    static dx::DirectXPixelFormat pool_format(bool hdr) {
        return hdr ? dx::DirectXPixelFormat::R16G16B16A16Float : dx::DirectXPixelFormat::B8G8R8A8UIntNormalized;
    }
    void look_at_screen() {
        hdr_white = hdr_failed ? 0.0f : HdrScreens::get().of(is_display ? hmonitor : MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST));
    }
    std::wstring monitor_model; // the physical monitor behind the Windows name
    int64_t retry_at = 0, birth_checked = 0;

    static std::wstring model_of(const std::wstring& device) {
        DISPLAY_DEVICEW d{}; d.cb = sizeof(d);
        return !device.empty() && EnumDisplayDevicesW(device.c_str(), 0, &d, 0) ? std::wstring(d.DeviceID) : std::wstring();
    }
    // The same Windows screen name on the same monitor. Its size may change: games do that.
    bool find_monitor_again() {
        struct Find { const std::wstring* name; HMONITOR hit = nullptr; } find{ &expected_monitor_device };
        EnumDisplayMonitors(nullptr, nullptr, [](HMONITOR m, HDC, LPRECT, LPARAM p) -> BOOL {
            auto& f = *reinterpret_cast<Find*>(p);
            MONITORINFOEXW i{}; i.cbSize = sizeof(i);
            if (GetMonitorInfoW(m, reinterpret_cast<MONITORINFO*>(&i)) && _wcsicmp(i.szDevice, f.name->c_str()) == 0) f.hit = m;
            return TRUE;
        }, reinterpret_cast<LPARAM>(&find));
        if (!find.hit || model_of(expected_monitor_device) != monitor_model) return false;
        hmonitor = find.hit;
        return true;
    }
    // Empty when the target can be captured now, otherwise why not.
    const char* blocked() {
        if (is_display) return monitor_matches() || find_monitor_again() ? nullptr : "This screen is not connected right now.";
        if (!hwnd || !IsWindow(hwnd)) return "The window closed.";
        DWORD cur = 0;
        GetWindowThreadProcessId(hwnd, &cur);
        if (cur != pid) return "The window closed.";
        const int64_t now = qpc_100ns();
        if (now - birth_checked > 5000000LL) {
            birth_checked = now;
            const uint64_t b = process_creation_filetime(cur);
            const uint64_t want = expected_birth ? expected_birth : birth;
            if (b && want && b != want) { pid = 0; return "The window closed."; } // a different program now
        }
        if (IsIconic(hwnd) || !IsWindowVisible(hwnd)) return "The window is minimized. It continues when you go back to it.";
        DWORD aff = WDA_NONE;
        if (GetWindowDisplayAffinity(hwnd, &aff) && aff != WDA_NONE) return "This window blocks recording.";
        return nullptr;
    }
    void pause(const char* why) {
        if (!away.exchange(true) || get_error() != why) set_error(why);
    }
    void end_session() {
        closed_revoker.revoke();
        if (session) { try { session.Close(); } catch (...) {} session = nullptr; }
        if (pool) { try { pool.Close(); } catch (...) {} pool = nullptr; }
        if (to_sdr) to_sdr->forget();
        item = nullptr;
    }

    bool monitor_matches() const {
        if (!hmonitor) return false;
        MONITORINFOEXW current{};
        current.cbSize = sizeof(current);
        if (!GetMonitorInfoW(hmonitor, reinterpret_cast<MONITORINFO*>(&current))) return false;
        if (expected_monitor_device.empty()) return true; // legacy standalone host only
        return _wcsicmp(current.szDevice, expected_monitor_device.c_str()) == 0;
    }

    void start_session(GpuDevice& gpu) {
        ComPtr<IDXGIDevice> dxgi_dev;
        hr_check(gpu.dev.As(&dxgi_dev), "Query IDXGIDevice");
        hr_check(CreateDirect3D11DeviceFromDXGIDevice(
            dxgi_dev.Get(),
            reinterpret_cast<::IInspectable**>(winrt::put_abi(winrt_dev))),
            "CreateDirect3D11DeviceFromDXGIDevice");

        auto interop = winrt::get_activation_factory<gc::GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
        if (is_display) {
            if (!monitor_matches()) throw std::runtime_error("Display identity changed. Choose the display again.");
            hr_check(interop->CreateForMonitor(
                hmonitor, winrt::guid_of<gc::GraphicsCaptureItem>(), winrt::put_abi(item)),
                "CreateForMonitor");
        } else {
            birth = process_creation_filetime(pid);
            if ((expected_birth && birth != expected_birth) || !is_window_capture_allowed(hwnd, pid, birth)) {
                throw std::runtime_error("Window unavailable, minimized, or capture-protected.");
            }
            hr_check(interop->CreateForWindow(
                hwnd, winrt::guid_of<gc::GraphicsCaptureItem>(), winrt::put_abi(item)),
                "CreateForWindow");
        }

        closed_revoker = item.Closed(winrt::auto_revoke, [this](auto const&, auto const&) {
            closed_flag.store(true); // looked at on the render thread
        });

        auto sz = item.Size();
        if (sz.Width <= 0 || sz.Height <= 0) throw std::runtime_error("Capture target has empty size.");
        last_pool_w = sz.Width;
        last_pool_h = sz.Height;
        look_at_screen();
        pool_hdr = hdr_white > 0.0f;
        pool = gc::Direct3D11CaptureFramePool::CreateFreeThreaded(
            winrt_dev, pool_format(pool_hdr), 2, sz);
        session = pool.CreateCaptureSession(item);
        try { session.IsCursorCaptureEnabled(capture_cursor.load()); } catch (...) {}
        if (auto border = session.try_as<gc::IGraphicsCaptureSession3>()) {
            try { border.IsBorderRequired(show_border.load()); } catch (...) {}
        }
        if (auto timing = session.try_as<gc::IGraphicsCaptureSession5>()) {
            try {
                int64_t interval = std::max<int64_t>(41666LL, 10000000LL / int64_t(std::max<uint32_t>(30, target_fps) * 4));
                timing.MinUpdateInterval(winrt::Windows::Foundation::TimeSpan{ interval });
            } catch (...) {}
        }
        if (is_display ? !monitor_matches() : !is_window_capture_allowed(hwnd, pid, expected_birth ? expected_birth : birth))
            throw std::runtime_error("Capture target changed before capture started.");
        session.StartCapture();
    }

public:
    WgcSource(const LayerPlan& l, uint32_t fps, GpuDevice& gpu)
        : target_fps(fps)
    {
        id = l.id;
        kind = l.kind;
        capture_cursor.store(l.capture_cursor);
        show_border.store(l.show_border);
        expected_birth = l.process_birth_filetime;
        expected_monitor_device = utf8_to_wide(l.monitor_device);
        if (l.kind == "display") {
            is_display = true;
            hmonitor = reinterpret_cast<HMONITOR>(static_cast<uintptr_t>(l.hmonitor));
        } else {
            is_display = false;
            hwnd = reinterpret_cast<HWND>(static_cast<uintptr_t>(l.hwnd));
            pid = l.pid;
        }
        if (is_display) monitor_model = model_of(expected_monitor_device);
        open(gpu);
    }
    void open(GpuDevice& gpu) {
        retry_at = qpc_100ns() + 5000000LL;
        if (const char* why = blocked()) { pause(why); return; }
        try {
            start_session(gpu);
            closed_flag.store(false);
        } catch (const std::exception& e) {
            end_session();
            away.store(true); set_error(e.what());
        } catch (const winrt::hresult_error&) {
            end_session();
            away.store(true); set_error("Windows did not allow this capture yet.");
        }
    }

    ~WgcSource() override { stop(); }

    void update_plan(const LayerPlan& l) override {
        bool cc = l.capture_cursor;
        if (capture_cursor.exchange(cc) != cc && session) {
            try { session.IsCursorCaptureEnabled(cc); } catch (...) {}
        }
        bool sb = l.show_border;
        if (show_border.exchange(sb) != sb && session) {
            if (auto border = session.try_as<gc::IGraphicsCaptureSession3>()) {
                try { border.IsBorderRequired(sb); } catch (...) {}
            }
        }
    }

    // Converting draws, and a scene must not be half drawn then.
    void prepare(GpuDevice& gpu) override {
        if (pool) {
            look_at_screen();
            if ((hdr_white > 0.0f) != pool_hdr) {
                try {
                    pool.Recreate(winrt_dev, pool_format(!pool_hdr), 2, { last_pool_w, last_pool_h });
                    pool_hdr = !pool_hdr;
                    if (to_sdr) to_sdr->forget();
                } catch (...) { end_session(); } // opens again by itself
            }
        }
        polled = false;
        if (!pool_hdr) return;
        poll_texture(gpu);
        polled = true;
    }
    const LayerTex* poll_texture(GpuDevice& gpu) override {
        if (polled) return owned.srv ? &owned : nullptr;
        try { return poll_latest(gpu); }
        catch (const winrt::hresult_error&) {
            // One capture that Windows ended must not end the others. It opens again soon.
            end_session();
            retry_at = qpc_100ns() + 5000000LL;
            pause("Windows interrupted this capture. Trying again.");
            return owned.srv ? &owned : nullptr;
        }
    }
    const LayerTex* poll_latest(GpuDevice& gpu) {
        // A source that pauses keeps its last picture and comes back by itself. Only the
        // exact window or monitor that was chosen is ever opened again.
        const LayerTex* last = owned.srv ? &owned : nullptr;
        if (const char* why = blocked()) { pause(why); return last; }
        if (closed_flag.load() || !pool) {
            end_session();
            if (qpc_100ns() < retry_at) return last;
            open(gpu);
            if (!pool) return last;
        }
        // Drain to the LATEST frame so preview & recording have minimal latency!
        gc::Direct3D11CaptureFrame latest{nullptr};
        while (auto f = pool.TryGetNextFrame()) {
            if (latest) latest.Close();
            latest = std::move(f);
        }
        if (!latest) {
            if (last && away.exchange(false)) set_error("");
            return last;
        }
        if (away.exchange(false)) set_error("");

        auto content = latest.ContentSize();
        int64_t t = latest.SystemRelativeTime().count();
        auto access = latest.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
        ComPtr<ID3D11Texture2D> raw;
        if (SUCCEEDED(access->GetInterface(IID_PPV_ARGS(&raw))) && raw) {
            D3D11_TEXTURE2D_DESC d{};
            raw->GetDesc(&d);
            uint32_t cw = (content.Width > 0 && uint32_t(content.Width) <= d.Width) ? uint32_t(content.Width) : d.Width;
            uint32_t ch = (content.Height > 0 && uint32_t(content.Height) <= d.Height) ? uint32_t(content.Height) : d.Height;
            const bool wide = d.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
            if (cw > 0 && ch > 0 && (wide || d.Format == DXGI_FORMAT_B8G8R8A8_UNORM)) {
                if (!owned.tex || owned.width != cw || owned.height != ch || (wide && !owned_rtv)) {
                    owned = {}; owned_rtv.Reset();
                    D3D11_TEXTURE2D_DESC od{};
                    od.Width = cw; od.Height = ch;
                    od.MipLevels = od.ArraySize = od.SampleDesc.Count = 1;
                    od.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
                    od.Usage = D3D11_USAGE_DEFAULT;
                    od.BindFlags = D3D11_BIND_SHADER_RESOURCE | (wide ? D3D11_BIND_RENDER_TARGET : 0);
                    if (SUCCEEDED(gpu.dev->CreateTexture2D(&od, nullptr, &owned.tex))) {
                        gpu.dev->CreateShaderResourceView(owned.tex.Get(), nullptr, &owned.srv);
                        if (wide) gpu.dev->CreateRenderTargetView(owned.tex.Get(), nullptr, &owned_rtv);
                        owned.width = cw;
                        owned.height = ch;
                        owned.premultiplied = false;
                        owned.force_opaque = true; // WGC GDI/Tkinter windows often emit A=0!
                    }
                }
                if (wide && owned_rtv) {
                    try {
                        if (!to_sdr) to_sdr = std::make_unique<HdrToSdr>(gpu.dev.Get());
                        to_sdr->convert(gpu.dev.Get(), gpu.ctx.Get(), raw.Get(), owned_rtv.Get(), cw, ch, hdr_white > 0.0f ? hdr_white : 200.0f);
                    } catch (const std::exception&) { hdr_failed = true; } // the next picture comes the ordinary way
                }
                if (owned.tex) {
                    D3D11_BOX box{ 0, 0, 0, cw, ch, 1 };
                    if (!wide) gpu.ctx->CopySubresourceRegion(owned.tex.Get(), 0, 0, 0, 0, raw.Get(), 0, &box);
                    nat_w.store(cw);
                    nat_h.store(ch);
                    last_frame_qpc.store(t > 0 ? uint64_t(t) : uint64_t(qpc_100ns()));
                }
            }
            if (content.Width > 0 && content.Height > 0 && (content.Width != last_pool_w || content.Height != last_pool_h)) {
                last_pool_w = content.Width;
                last_pool_h = content.Height;
                try { pool.Recreate(winrt_dev, pool_format(pool_hdr), 2, content); } catch (...) {}
            }
        }
        latest.Close();
        return owned.srv ? &owned : nullptr;
    }

    void stop() override {
        end_session();
        owned = {}; owned_rtv.Reset(); to_sdr.reset();
    }
};

// ---------------- 2. Static Image Source (WIC with premultiplied alpha!) ----------------
class ImageSource : public SourceInstance {
    std::string path;
    std::vector<uint8_t> pixels;
    uint32_t pw = 0, ph = 0;
    bool uploaded = false;
    LayerTex tex;

    void load_file() {
        ComPtr<IWICImagingFactory> wic;
        hr_check(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&wic)), "WIC");
        std::wstring wpath = utf8_to_wide(path);
        ComPtr<IWICBitmapDecoder> dec;
        hr_check(wic->CreateDecoderFromFilename(wpath.c_str(), nullptr, GENERIC_READ, WICDecodeMetadataCacheOnDemand, &dec), "WIC decode");
        ComPtr<IWICBitmapFrameDecode> frame;
        hr_check(dec->GetFrame(0, &frame), "WIC frame");
        ComPtr<IWICFormatConverter> conv;
        hr_check(wic->CreateFormatConverter(&conv), "WIC converter");
        hr_check(conv->Initialize(frame.Get(), GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, nullptr, 0.0, WICBitmapPaletteTypeCustom), "WIC init");
        UINT w = 0, h = 0;
        hr_check(conv->GetSize(&w, &h), "WIC size");
        // Cap absurdly huge images cleanly to 3840px
        if (w > 3840 || h > 3840) {
            double sc = std::min(3840.0 / w, 3840.0 / h);
            UINT nw = std::max(1u, UINT(std::round(w * sc)));
            UINT nh = std::max(1u, UINT(std::round(h * sc)));
            ComPtr<IWICBitmapScaler> scaler;
            hr_check(wic->CreateBitmapScaler(&scaler), "WIC scaler");
            hr_check(scaler->Initialize(conv.Get(), nw, nh, WICBitmapInterpolationModeHighQualityCubic), "WIC scale");
            pixels.resize(size_t(nw) * nh * 4);
            hr_check(scaler->CopyPixels(nullptr, nw * 4, UINT(pixels.size()), pixels.data()), "WIC copy");
            pw = nw; ph = nh;
        } else {
            pixels.resize(size_t(w) * h * 4);
            hr_check(conv->CopyPixels(nullptr, w * 4, UINT(pixels.size()), pixels.data()), "WIC copy");
            pw = w; ph = h;
        }
        nat_w.store(pw); nat_h.store(ph);
        last_frame_qpc.store(uint64_t(qpc_100ns()));
    }

public:
    explicit ImageSource(const LayerPlan& l) : path(l.file_path) {
        id = l.id; kind = l.kind;
        if (path.empty()) throw std::runtime_error("No image file selected.");
        load_file();
    }
    const LayerTex* poll_texture(GpuDevice& gpu) override {
        if (!uploaded && !pixels.empty()) {
            tex = upload_bgra_texture(gpu.dev.Get(), pw, ph, pixels.data(), pw * 4, true);
            uploaded = true;
            pixels.clear();
            pixels.shrink_to_fit();
        }
        return tex.srv ? &tex : nullptr;
    }
    void stop() override { tex = {}; pixels.clear(); }
};

// ---------------- 3. Crisp Vector Text Source (Direct2D + DirectWrite!) ----------------
class TextSource : public SourceInstance {
    std::string text;
    float font_size = 34.0f;
    uint32_t color_rgb = 0xFFFFFF;
    bool bg_box = true;
    float scale_hint = 44.0f;
    uint32_t canvas_h = 1080;
    std::atomic<bool> dirty{true};
    std::mutex mu;
    std::vector<uint8_t> pixels;
    uint32_t pw = 0, ph = 0;
    LayerTex tex;

    void rasterize() {
        std::string cur_text;
        float cur_size;
        uint32_t cur_col;
        bool cur_bg;
        float cur_scale;
        uint32_t cur_ch;
        {
            std::lock_guard<std::mutex> lk(mu);
            cur_text = text.empty() ? " " : text;
            cur_size = font_size;
            cur_col = color_rgb;
            cur_bg = bg_box;
            cur_scale = scale_hint;
            cur_ch = canvas_h;
        }
        // Scale font proportionally from preview reference (~588px canvas height -> 1080p)
        float px_size = std::clamp(cur_size * (float(cur_ch) / 588.0f) * 1.15f, 16.0f, 180.0f);
        float max_w = std::max(320.0f, float(cur_ch) * 16.0f / 9.0f * 0.8f);
        float pad_x = cur_bg ? px_size * 0.55f : 2.0f;
        float pad_y = cur_bg ? px_size * 0.32f : 0.0f;

        ComPtr<IDWriteFactory> dw;
        hr_check(DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED, __uuidof(IDWriteFactory), reinterpret_cast<IUnknown**>(dw.GetAddressOf())), "DWrite");
        ComPtr<IDWriteTextFormat> fmt;
        hr_check(dw->CreateTextFormat(L"Segoe UI", nullptr, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL, px_size, L"en-us", &fmt), "TextFormat");
        fmt->SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        fmt->SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        fmt->SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);

        std::wstring wtext = utf8_to_wide(cur_text);
        ComPtr<IDWriteTextLayout> layout;
        hr_check(dw->CreateTextLayout(wtext.c_str(), UINT32(wtext.size()), fmt.Get(), max_w, 1200.0f, &layout), "TextLayout");
        DWRITE_TEXT_METRICS tm{};
        hr_check(layout->GetMetrics(&tm), "TextMetrics");

        UINT bw = std::clamp(UINT(std::ceil(tm.widthIncludingTrailingWhitespace + pad_x * 2.0f + 8.0f)), 64u, 2048u);
        UINT bh = std::clamp(UINT(std::ceil(tm.height + pad_y * 2.0f + 8.0f)), 48u, 1024u);
        hr_check(layout->SetMaxWidth(float(bw) - pad_x * 2.0f), "SetMaxWidth");
        hr_check(layout->SetMaxHeight(float(bh) - pad_y * 2.0f), "SetMaxHeight");

        ComPtr<IWICImagingFactory> wic;
        hr_check(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&wic)), "WIC");
        ComPtr<IWICBitmap> bmp;
        hr_check(wic->CreateBitmap(bw, bh, GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad, &bmp), "WICBitmap");

        ComPtr<ID2D1Factory> d2d;
        hr_check(D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, IID_PPV_ARGS(&d2d)), "D2D1");
        D2D1_RENDER_TARGET_PROPERTIES props = D2D1::RenderTargetProperties(
            D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            D2D1::PixelFormat(DXGI_FORMAT_B8G8R8A8_UNORM, D2D1_ALPHA_MODE_PREMULTIPLIED));
        ComPtr<ID2D1RenderTarget> rt;
        hr_check(d2d->CreateWicBitmapRenderTarget(bmp.Get(), &props, &rt), "WicRT");

        rt->BeginDraw();
        rt->Clear(D2D1::ColorF(0, 0, 0, 0));
        rt->SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

        if (cur_bg) {
            D2D1_ROUNDED_RECT rr = D2D1::RoundedRect(D2D1::RectF(2.0f, 2.0f, float(bw) - 2.0f, float(bh) - 2.0f), 14.0f, 14.0f);
            ComPtr<ID2D1SolidColorBrush> bgb, borderb;
            rt->CreateSolidColorBrush(D2D1::ColorF(0.0f, 0.0f, 0.0f, 0.72f), &bgb);
            rt->CreateSolidColorBrush(D2D1::ColorF(1.0f, 1.0f, 1.0f, 0.16f), &borderb);
            rt->FillRoundedRectangle(rr, bgb.Get());
            rt->DrawRoundedRectangle(rr, borderb.Get(), 2.0f);
        }

        float r = float((cur_col >> 16) & 0xFF) / 255.0f;
        float g = float((cur_col >> 8) & 0xFF) / 255.0f;
        float b = float(cur_col & 0xFF) / 255.0f;
        // Without the box it is only the letters: no shadow, edge or background.
        ComPtr<ID2D1SolidColorBrush> fg;
        rt->CreateSolidColorBrush(D2D1::ColorF(r, g, b, 1.0f), &fg);
        rt->DrawTextLayout(D2D1::Point2F(pad_x, pad_y), layout.Get(), fg.Get());
        hr_check(rt->EndDraw(), "D2D EndDraw");

        std::vector<uint8_t> buf(size_t(bw) * bh * 4);
        hr_check(bmp->CopyPixels(nullptr, bw * 4, UINT(buf.size()), buf.data()), "WIC CopyPixels");

        std::lock_guard<std::mutex> lk(mu);
        pixels = std::move(buf);
        pw = bw; ph = bh;
        nat_w.store(bw); nat_h.store(bh);
        last_frame_qpc.store(uint64_t(qpc_100ns()));
    }

public:
    TextSource(const LayerPlan& l, uint32_t ch)
        : text(l.text), font_size(l.font_size), color_rgb(l.color_rgb), bg_box(l.bg_box), scale_hint(l.scale), canvas_h(ch)
    {
        id = l.id; kind = l.kind;
        rasterize();
        dirty.store(true);
    }
    void update_plan(const LayerPlan& l) override {
        bool changed = false;
        {
            std::lock_guard<std::mutex> lk(mu);
            if (text != l.text || font_size != l.font_size || color_rgb != l.color_rgb || bg_box != l.bg_box) {
                text = l.text; font_size = l.font_size; color_rgb = l.color_rgb; bg_box = l.bg_box; scale_hint = l.scale;
                changed = true;
            }
        }
        if (changed) {
            try { rasterize(); dirty.store(true); } catch (const std::exception& e) { set_error(e.what()); }
        }
    }
    const LayerTex* poll_texture(GpuDevice& gpu) override {
        if (dirty.exchange(false)) {
            std::lock_guard<std::mutex> lk(mu);
            if (!pixels.empty()) {
                tex = upload_bgra_texture(gpu.dev.Get(), pw, ph, pixels.data(), pw * 4, true);
            }
        }
        return tex.srv ? &tex : nullptr;
    }
    void stop() override { tex = {}; }
};

// ---------------- 4. Local Media Source (MP4/WebM/MOV via IMFSourceReader!) ----------------
class MediaReaderSource : public SourceInstance, public std::enable_shared_from_this<MediaReaderSource> {
    std::string path;
    std::atomic<bool> loop{true};
    std::atomic<bool> playing{true};
    std::atomic<bool> running{false};
    std::thread worker;
    std::mutex end_mu;
    std::condition_variable end_cv;
    bool ended = false;
    ComPtr<IMFMediaSource> camera; // guarded by end_mu; shut down to wake a waiting read
    std::mutex frame_mu;
    std::vector<uint8_t> frame_buf;
    uint32_t fw = 0, fh = 0;
    uint32_t fstride = 0;
    bool has_new = false;
    bool is_camera = false;
    std::string cam_name;
    std::string cam_symbolic_link;
    int cam_index = 0;
    std::mutex setup_mu;
    std::string setup; // the person's choices for this camera, see camera_setup.hpp
    std::atomic<bool> setup_new{false};
    LayerTex tex;

    ComPtr<IMFMediaSource> camera_now() { std::lock_guard<std::mutex> lk(end_mu); return camera; }
    void run_loop() {
        HRESULT hr_co = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
        try {
            ComPtr<IMFAttributes> attr;
            hr_check(MFCreateAttributes(&attr, 2), "MFCreateAttributes");
            hr_check(attr->SetUINT32(MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, TRUE), "EnableVP");
            ComPtr<IMFSourceReader> reader;
            if (is_camera) {
                ComPtr<IMFAttributes> enum_attr;
                hr_check(MFCreateAttributes(&enum_attr, 1), "cam attr");
                hr_check(enum_attr->SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID), "vidcap");
                IMFActivate** devs = nullptr;
                UINT32 count = 0;
                hr_check(MFEnumDeviceSources(enum_attr.Get(), &devs, &count), "MFEnumDeviceSources");
                ComPtr<IMFActivate> picked;
                std::wstring want = utf8_to_wide(cam_name);
                std::wstring exact_link = utf8_to_wide(cam_symbolic_link);
                UINT32 link_matches = 0;
                for (UINT32 i = 0; i < count; ++i) {
                    if (!exact_link.empty()) {
                        wchar_t* link = nullptr;
                        UINT32 link_len = 0;
                        if (SUCCEEDED(devs[i]->GetAllocatedString(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, &link, &link_len)) && link) {
                            if (_wcsicmp(link, exact_link.c_str()) == 0) { picked = devs[i]; ++link_matches; }
                            CoTaskMemFree(link);
                        }
                    } else {
                        wchar_t* fname = nullptr;
                        UINT32 flen = 0;
                        if (SUCCEEDED(devs[i]->GetAllocatedString(MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &fname, &flen)) && fname) {
                            if (!picked && !want.empty() && _wcsicmp(fname, want.c_str()) == 0) picked = devs[i];
                            CoTaskMemFree(fname);
                        }
                        if (!picked && int(i) == cam_index && want.empty()) picked = devs[i];
                    }
                    devs[i]->Release();
                }
                CoTaskMemFree(devs);
                if (!picked || (!exact_link.empty() && link_matches != 1)) throw std::runtime_error("Selected camera not found or its identity changed.");
                ComPtr<IMFMediaSource> src;
                hr_check(picked->ActivateObject(IID_PPV_ARGS(&src)), "Activate camera");
                { std::lock_guard<std::mutex> lk(end_mu); camera = src; }
                hr_check(MFCreateSourceReaderFromMediaSource(src.Get(), attr.Get(), &reader), "Camera reader");
            } else {
                hr_check(MFCreateSourceReaderFromURL(utf8_to_wide(path).c_str(), attr.Get(), &reader), "Media reader");
            }

            std::string set_up;
            if (is_camera) {
                std::lock_guard<std::mutex> lk(setup_mu);
                if (auto mode = camera_mode(setup); mode && !use_camera_mode(reader.Get(), *mode))
                    set_error("This camera does not offer the chosen resolution, so it uses its own.");
            }
            ComPtr<IMFMediaType> type;
            hr_check(MFCreateMediaType(&type), "MediaType");
            hr_check(type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video), "Video");
            hr_check(type->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_RGB32), "RGB32");
            hr_check(reader->SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, nullptr, type.Get()), "SetRGB32");

            ComPtr<IMFMediaType> cur;
            hr_check(reader->GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, &cur), "GetCurrentMediaType");
            UINT32 w = 0, h = 0;
            hr_check(MFGetAttributeSize(cur.Get(), MF_MT_FRAME_SIZE, &w, &h), "GetSize");
            LONG stride = 0;
            if (FAILED(cur->GetUINT32(MF_MT_DEFAULT_STRIDE, reinterpret_cast<UINT32*>(&stride))) || stride == 0) {
                stride = LONG(w * 4);
            }
            bool bottom_up = stride < 0;
            uint32_t abs_stride = uint32_t(std::abs(stride));

            auto t_start = std::chrono::steady_clock::now();
            int64_t first_ts = -1;

            while (running.load()) {
                if (is_camera && setup_new.exchange(false)) {
                    std::string now;
                    { std::lock_guard<std::mutex> lk(setup_mu); now = setup; }
                    if (now != set_up) CameraKnobs(camera_now().Get()).apply(now, set_up);
                    set_up = now;
                }
                if (!is_camera && !playing.load()) {
                    std::this_thread::sleep_for(std::chrono::milliseconds(20));
                    continue;
                }
                DWORD stream_idx = 0, flags = 0;
                LONGLONG ts = 0;
                ComPtr<IMFSample> sample;
                HRESULT hr = reader->ReadSample(MF_SOURCE_READER_FIRST_VIDEO_STREAM, 0, &stream_idx, &flags, &ts, &sample);
                if (FAILED(hr)) {
                    if (is_camera) { lost.store(true); set_error("Camera stream disconnected."); }
                    else set_error("Media playback error.");
                    break;
                }
                if (flags & MF_SOURCE_READERF_ENDOFSTREAM) {
                    if (!is_camera && loop.load()) {
                        PROPVARIANT var{};
                        var.vt = VT_I8;
                        var.hVal.QuadPart = 0;
                        reader->SetCurrentPosition(GUID_NULL, var);
                        t_start = std::chrono::steady_clock::now();
                        first_ts = -1;
                        continue;
                    }
                    break;
                }
                if (!sample) continue;
                if (!is_camera) {
                    if (first_ts < 0) { first_ts = ts; t_start = std::chrono::steady_clock::now(); }
                    auto target = t_start + std::chrono::microseconds(std::max<int64_t>(0, (ts - first_ts) / 10));
                    auto now = std::chrono::steady_clock::now();
                    if (target > now) {
                        auto wait_ms = std::chrono::duration_cast<std::chrono::milliseconds>(target - now).count();
                        if (wait_ms > 0 && wait_ms < 2000) {
                            while (running.load() && (now = std::chrono::steady_clock::now()) < target)
                                std::this_thread::sleep_for(std::min<std::chrono::steady_clock::duration>(target - now, std::chrono::milliseconds(50)));
                        }
                    }
                }
                ComPtr<IMFMediaBuffer> buf;
                if (SUCCEEDED(sample->ConvertToContiguousBuffer(&buf)) && buf) {
                    BYTE* ptr = nullptr;
                    DWORD max_l = 0, cur_l = 0;
                    if (SUCCEEDED(buf->Lock(&ptr, &max_l, &cur_l)) && ptr && cur_l >= abs_stride * h) {
                        std::lock_guard<std::mutex> lk(frame_mu);
                        frame_buf.resize(size_t(w) * h * 4);
                        for (uint32_t y = 0; y < h; ++y) {
                            uint32_t sy = bottom_up ? (h - 1 - y) : y;
                            std::memcpy(frame_buf.data() + size_t(y) * w * 4, ptr + size_t(sy) * abs_stride, size_t(w) * 4);
                        }
                        fw = w; fh = h; fstride = w * 4; has_new = true;
                        nat_w.store(w); nat_h.store(h);
                        last_frame_qpc.store(uint64_t(qpc_100ns()));
                        buf->Unlock();
                    }
                }
            }
        } catch (const std::exception& e) {
            lost.store(true);
            set_error(e.what());
        }
        if (SUCCEEDED(hr_co)) CoUninitialize();
    }

public:
    explicit MediaReaderSource(const LayerPlan& l)
        : path(l.file_path), is_camera(l.kind == "camera"), cam_name(l.camera_name), cam_symbolic_link(l.camera_symbolic_link), cam_index(l.camera_index)
    {
        id = l.id; kind = l.kind;
        loop.store(l.loop);
        playing.store(l.playing);
        if (is_camera) { setup = l.text; setup_new.store(!setup.empty()); }
        if (!is_camera && path.empty()) throw std::runtime_error("No media file selected.");
    }
    // The thread keeps this object alive, so it can be left behind if it never returns.
    void begin() {
        running.store(true);
        worker = std::thread([self = shared_from_this()] {
            self->run_loop();
            std::lock_guard<std::mutex> lk(self->end_mu);
            self->camera.Reset();
            self->ended = true;
            self->end_cv.notify_all();
        });
    }
    ~MediaReaderSource() override { if (worker.joinable()) worker.detach(); }
    void update_plan(const LayerPlan& l) override {
        loop.store(l.loop);
        playing.store(l.playing);
        if (!is_camera) return;
        std::lock_guard<std::mutex> lk(setup_mu);
        if (setup != l.text) { setup = l.text; setup_new.store(true); }
    }
    const LayerTex* poll_texture(GpuDevice& gpu) override {
        std::lock_guard<std::mutex> lk(frame_mu);
        if (has_new && !frame_buf.empty() && fw > 0 && fh > 0) {
            // RGB32/XRGB has undefined alpha byte â€” treat as opaque!
            for (size_t i = 3; i < frame_buf.size(); i += 4) frame_buf[i] = 255;
            update_bgra_texture(gpu.dev.Get(), gpu.ctx.Get(), tex, fw, fh, frame_buf.data(), fstride, true);
            has_new = false;
        }
        return tex.srv ? &tex : nullptr;
    }
    // A camera that another program holds, or that was unplugged, can keep a read waiting
    // forever. Turning replay off must not wait for it.
    void stop() override {
        running.store(false);
        tex = {};
        if (!worker.joinable()) return;
        auto over = [this](int ms) {
            std::unique_lock<std::mutex> lk(end_mu);
            return end_cv.wait_for(lk, std::chrono::milliseconds(ms), [this] { return ended; });
        };
        if (!over(300)) {
            ComPtr<IMFMediaSource> src;
            { std::lock_guard<std::mutex> lk(end_mu); src = camera; }
            HMODULE self = nullptr; // this code stays loaded for the threads left behind
            GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                reinterpret_cast<LPCWSTR>(&wanted_adapter), &self);
            if (src) std::thread([src] { src->Shutdown(); }).detach();
            if (!over(1200)) { worker.detach(); return; }
        }
        worker.join();
    }
};

// ---------------- 5. Offscreen Browser Frame Push Source ----------------
class BrowserFrameSource : public SourceInstance {
    std::mutex mu;
    std::vector<uint8_t> pixels;
    uint32_t pw = 0, ph = 0;
    bool has_new = false;
    LayerTex tex;
public:
    explicit BrowserFrameSource(const LayerPlan& l) {
        id = l.id; kind = l.kind;
    }
    void push_png_file(const std::string& path) {
        try {
            ComPtr<IWICImagingFactory> wic;
            hr_check(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&wic)), "WIC");
            ComPtr<IWICBitmapDecoder> dec;
            hr_check(wic->CreateDecoderFromFilename(utf8_to_wide(path).c_str(), nullptr, GENERIC_READ, WICDecodeMetadataCacheOnDemand, &dec), "WIC dec");
            ComPtr<IWICBitmapFrameDecode> frame;
            hr_check(dec->GetFrame(0, &frame), "WIC frame");
            ComPtr<IWICFormatConverter> conv;
            hr_check(wic->CreateFormatConverter(&conv), "WIC conv");
            hr_check(conv->Initialize(frame.Get(), GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, nullptr, 0.0, WICBitmapPaletteTypeCustom), "WIC init");
            UINT w = 0, h = 0;
            hr_check(conv->GetSize(&w, &h), "WIC sz");
            if (!w || !h || w > 3840 || h > 2160) return;
            std::vector<uint8_t> buf(size_t(w) * h * 4);
            hr_check(conv->CopyPixels(nullptr, w * 4, UINT(buf.size()), buf.data()), "WIC copy");
            std::lock_guard<std::mutex> lk(mu);
            pixels = std::move(buf);
            pw = w; ph = h; has_new = true;
            nat_w.store(w); nat_h.store(h);
            last_frame_qpc.store(uint64_t(qpc_100ns()));
        } catch (const std::exception& e) {
            set_error(e.what());
        }
    }
    const LayerTex* poll_texture(GpuDevice& gpu) override {
        std::lock_guard<std::mutex> lk(mu);
        if (has_new && !pixels.empty() && pw && ph) {
            update_bgra_texture(gpu.dev.Get(), gpu.ctx.Get(), tex, pw, ph, pixels.data(), pw * 4, true);
            has_new = false;
        }
        return tex.srv ? &tex : nullptr;
    }
    void stop() override { tex = {}; }
};

} // namespace rc
#include "pad_source.hpp"
namespace rc {

// ---------------- Source Registry (deduplicates across scenes, enforces lease-only!) ----------------
class SourceRegistry {
    // Only the render thread mutates the registry. Host callbacks take shared
    // ownership under a short lock, then work outside the map lock.
    std::mutex active_mu;
    std::unordered_map<std::string, std::shared_ptr<SourceInstance>> active;
    std::unordered_map<std::string, std::chrono::steady_clock::time_point> retry_after;
    std::unordered_map<std::string, std::string> source_keys;
    uint32_t target_fps = 60;
    uint32_t canvas_h = 1080;

    static std::string binding_key(const LayerPlan& l) {
        if (l.kind == "display") return "display:" + std::to_string(l.hmonitor) + ":" + l.monitor_device;
        if (l.kind == "game" || l.kind == "window") return "win:" + std::to_string(l.hwnd) + ":" + std::to_string(l.pid) + ":" + std::to_string(l.process_birth_filetime);
        if (l.kind == "camera") return "cam:" + (l.camera_symbolic_link.empty() ? l.camera_name + ":" + std::to_string(l.camera_index) : l.camera_symbolic_link) + ":" + camera_word(l.text, "mode");
        if (l.kind == "image") return "img:" + l.file_path;
        if (l.kind == "media") return "media:" + l.file_path;
        if (l.kind == "text") return "text:" + l.id;
        if (l.kind == "browser") return "browser:" + l.id + ":" + l.browser_url;
        return l.kind + ":" + l.id;
    }

public:
    void set_profile(uint32_t fps, uint32_t ch) { target_fps = fps; canvas_h = ch; }

    // Reconcile visible layers: keep existing matching sources alive, stop hidden/removed ones!
    // allow_camera = false while nobody previews, replays or records (keeps the camera light off)
    void sync(const std::vector<const LayerPlan*>& visible_layers, GpuDevice& gpu, bool allow_live_capture, bool allow_camera) {
        std::unordered_set<std::string> keep;
        for (const auto* lp : visible_layers) {
            const auto& l = *lp;
            bool is_wgc = (l.kind == "game" || l.kind == "window" || l.kind == "display");
            bool is_cam = (l.kind == "camera");
            if (is_wgc && !allow_live_capture) continue;
            if (is_cam && !allow_camera) continue;
            if (is_wgc && l.kind != "display" && !l.hwnd) continue;
            if (l.kind == "display" && !l.hmonitor) continue;
            if ((l.kind == "image" || l.kind == "media") && l.file_path.empty()) continue;

            keep.insert(l.id);
            std::string key = binding_key(l);
            auto existing = find_shared(l.id);
            if (existing && source_keys[l.id] == key) {
                if (!existing->lost.load()) {
                    retry_after.erase(l.id);
                    existing->update_plan(l);
                    continue;
                }
                // Only the same camera or file is tried again.
                const auto now = std::chrono::steady_clock::now();
                auto [retry, inserted] = retry_after.try_emplace(l.id, now + std::chrono::seconds(2));
                if (now < retry->second) continue;
            }
            if (existing) {
                {
                    std::lock_guard<std::mutex> lk(active_mu);
                    active.erase(l.id);
                }
                existing->stop();
                source_keys.erase(l.id);
                retry_after.erase(l.id);
            }
            try {
                std::shared_ptr<SourceInstance> inst;
                if (is_wgc) inst = std::make_shared<WgcSource>(l, target_fps, gpu);
                else if (l.kind == "image") inst = std::make_shared<ImageSource>(l);
                else if (l.kind == "text") inst = std::make_shared<TextSource>(l, canvas_h);
                else if (l.kind == "pad") inst = std::make_shared<PadSource>(l, canvas_h);
                else if (l.kind == "media" || is_cam) {
                    auto media = std::make_shared<MediaReaderSource>(l);
                    media->begin();
                    inst = std::move(media);
                }
                else if (l.kind == "browser") inst = std::make_shared<BrowserFrameSource>(l);
                if (inst) {
                    {
                        std::lock_guard<std::mutex> lk(active_mu);
                        active[l.id] = std::move(inst);
                    }
                    source_keys[l.id] = std::move(key);
                }
            } catch (const std::exception& e) {
                // Keep a lightweight error stub so UI sees why it failed without retrying every frame
                struct FailedStub : SourceInstance {
                    const LayerTex* poll_texture(GpuDevice&) override { return nullptr; }
                    void stop() override {}
                };
                auto stub = std::make_shared<FailedStub>();
                stub->id = l.id; stub->kind = l.kind; stub->lost.store(true); stub->set_error(e.what());
                {
                    std::lock_guard<std::mutex> lk(active_mu);
                    active[l.id] = std::move(stub);
                }
                source_keys[l.id] = std::move(key);
                retry_after[l.id] = std::chrono::steady_clock::now() + std::chrono::seconds(2);
            }
        }
        // Release hidden or removed sources immediately!
        std::vector<std::shared_ptr<SourceInstance>> removed;
        {
            std::lock_guard<std::mutex> lk(active_mu);
            for (auto it = active.begin(); it != active.end(); ) {
                if (!keep.count(it->first)) {
                    removed.push_back(std::move(it->second));
                    source_keys.erase(it->first);
                    retry_after.erase(it->first);
                    it = active.erase(it);
                } else {
                    ++it;
                }
            }
        }
        for (auto& source : removed) source->stop();
    }

private:
    std::shared_ptr<SourceInstance> find_shared(const std::string& id) {
        std::lock_guard<std::mutex> lk(active_mu);
        auto it = active.find(id);
        return it == active.end() ? nullptr : it->second;
    }

public:
    // Render thread only. Host threads never erase or replace registry entries.
    SourceInstance* get(const std::string& id) { return find_shared(id).get(); }

    void push_browser_frame(const std::string& id, const std::string& png_path) {
        if (auto source = std::dynamic_pointer_cast<BrowserFrameSource>(find_shared(id)))
            source->push_png_file(png_path);
    }

    std::vector<SourceStatus> statuses() {
        std::vector<std::shared_ptr<SourceInstance>> snapshot;
        {
            std::lock_guard<std::mutex> lk(active_mu);
            snapshot.reserve(active.size());
            for (auto& [k, v] : active) snapshot.push_back(v);
        }
        std::vector<SourceStatus> out;
        out.reserve(snapshot.size());
        for (auto& source : snapshot) out.push_back(source->status());
        return out;
    }

    void stop_all() {
        std::unordered_map<std::string, std::shared_ptr<SourceInstance>> removed;
        {
            std::lock_guard<std::mutex> lk(active_mu);
            removed.swap(active);
            source_keys.clear();
            retry_after.clear();
        }
        for (auto& [k, v] : removed) v->stop();
    }
};

} // namespace rc
