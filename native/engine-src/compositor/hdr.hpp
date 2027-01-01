#pragma once
#include "gpu_compositor.hpp"

namespace rc {

// Which screens show HDR, and how bright Windows makes ordinary white on them.
// Asking Windows can take a few milliseconds, so after the first time it happens on
// another thread and capture keeps using the last answer.
class HdrScreens {
    std::mutex mu;
    std::map<std::wstring, float> white; // screen name -> nits of ordinary white; only HDR screens
    std::atomic<int64_t> asked{0};
    std::atomic<bool> busy{false};

    static std::map<std::wstring, float> look() {
        std::map<std::wstring, float> out;
        std::vector<DISPLAYCONFIG_PATH_INFO> paths;
        std::vector<DISPLAYCONFIG_MODE_INFO> modes;
        for (int i = 0; i < 4; ++i) {
            UINT32 np = 0, nm = 0;
            if (GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &np, &nm) != ERROR_SUCCESS) return out;
            paths.resize(np); modes.resize(nm);
            const LONG r = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &np, paths.data(), &nm, modes.data(), nullptr);
            paths.resize(np);
            if (r == ERROR_SUCCESS) break;
            paths.clear();
            if (r != ERROR_INSUFFICIENT_BUFFER) return out;
        }
        for (const auto& p : paths) {
            DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO c{};
            c.header = { DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, sizeof(c), p.targetInfo.adapterId, p.targetInfo.id };
            // "Wide color enforced" is automatic color management on an ordinary screen, not HDR.
            if (DisplayConfigGetDeviceInfo(&c.header) != ERROR_SUCCESS || !c.advancedColorEnabled || c.wideColorEnforced) continue;
            DISPLAYCONFIG_SOURCE_DEVICE_NAME n{};
            n.header = { DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, sizeof(n), p.sourceInfo.adapterId, p.sourceInfo.id };
            if (DisplayConfigGetDeviceInfo(&n.header) != ERROR_SUCCESS) continue;
            DISPLAYCONFIG_SDR_WHITE_LEVEL w{};
            w.header = { DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, sizeof(w), p.targetInfo.adapterId, p.targetInfo.id };
            float nits = 200.0f;
            if (DisplayConfigGetDeviceInfo(&w.header) == ERROR_SUCCESS && w.SDRWhiteLevel) nits = float(w.SDRWhiteLevel) * 0.08f;
            out[n.viewGdiDeviceName] = std::clamp(nits, 80.0f, 300.0f); // games rarely follow a brighter setting, and would turn out dark
        }
        return out;
    }
    void ask() {
        auto now = look();
        { std::lock_guard<std::mutex> lk(mu); white = std::move(now); }
        asked.store(qpc_100ns());
    }
public:
    static HdrScreens& get() { static auto* one = new HdrScreens; return *one; }
    // Nits of ordinary white, or 0 for a screen without HDR.
    float of(HMONITOR m) {
#ifdef RCS_HDR_TEST
        return RCS_HDR_TEST;
#endif
        if (!m) return 0.0f;
        const int64_t at = asked.load();
        if (!at) ask();
        else if (qpc_100ns() - at > 20000000LL && !busy.exchange(true)) {
            const auto again = [](PTP_CALLBACK_INSTANCE, void* p) {
                auto* me = static_cast<HdrScreens*>(p);
                try { me->ask(); } catch (...) {}
                me->busy.store(false);
            };
            if (!TrySubmitThreadpoolCallback(again, this, nullptr)) busy.store(false);
        }
        std::lock_guard<std::mutex> lk(mu);
        if (white.empty()) return 0.0f;
        MONITORINFOEXW i{}; i.cbSize = sizeof(i);
        if (!GetMonitorInfoW(m, reinterpret_cast<MONITORINFO*>(&i))) return 0.0f;
        const auto it = white.find(i.szDevice);
        return it == white.end() ? 0.0f : it->second;
    }
};

constexpr const char* kHdrHlsl = R"(
cbuffer CB : register(b0) { float4 k; }; // gain, knee, peak, 0
Texture2D<float4> src : register(t0);
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 p = float2((id << 1) & 2, id & 2);
    return float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
// Linear light where 1.0 is 80 nits becomes an ordinary picture. Up to the knee nothing
// changes but the scale; above it highlights are folded in, keeping their hue.
float4 ps(float4 at : SV_Position) : SV_Target {
    float3 c = max(src.Load(int3(at.xy, 0)).rgb, 0.0) * k.x;
    float m = max(c.r, max(c.g, c.b));
    if (m > k.y) {
        float room = 1.0 - k.y;
        float t = (min(m, k.z) - k.y) / room, top = (k.z - k.y) / room;
        float to = k.y + room * t * (1.0 + t / (top * top)) / (1.0 + t);
        c *= to / m;
        // Something far brighter than white looks white, not like a flat bright color.
        c = lerp(c, to.xxx, saturate((m - 1.0) / (k.z - 1.0)) * 0.5);
    }
    c = saturate(c);
    c = c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
    return float4(c, 1.0);
}
)";

class HdrToSdr {
    ComPtr<ID3D11VertexShader> vs;
    ComPtr<ID3D11PixelShader> ps;
    ComPtr<ID3D11Buffer> cb;
    ComPtr<ID3D11RasterizerState> rast;
    ComPtr<ID3D11Texture2D> seen; // the picture last viewed; Windows reuses two
    ComPtr<ID3D11ShaderResourceView> view;
public:
    explicit HdrToSdr(ID3D11Device* dev) {
        const auto make = [](const char* entry, const char* target) {
            ComPtr<ID3DBlob> b, e;
            hr_check(D3DCompile(kHdrHlsl, std::strlen(kHdrHlsl), nullptr, nullptr, nullptr, entry, target, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &b, &e), "HDR shader");
            return b;
        };
        auto v = make("vs", "vs_5_0"), p = make("ps", "ps_5_0");
        hr_check(dev->CreateVertexShader(v->GetBufferPointer(), v->GetBufferSize(), nullptr, &vs), "HDR shader");
        hr_check(dev->CreatePixelShader(p->GetBufferPointer(), p->GetBufferSize(), nullptr, &ps), "HDR shader");
        D3D11_BUFFER_DESC bd{ 16, D3D11_USAGE_DEFAULT, D3D11_BIND_CONSTANT_BUFFER };
        hr_check(dev->CreateBuffer(&bd, nullptr, &cb), "HDR values");
        D3D11_RASTERIZER_DESC rd{};
        rd.FillMode = D3D11_FILL_SOLID; rd.CullMode = D3D11_CULL_NONE; rd.DepthClipEnable = TRUE;
        hr_check(dev->CreateRasterizerState(&rd, &rast), "HDR state");
    }
    // Changes what is bound, so never call this in the middle of drawing a scene.
    void convert(ID3D11Device* dev, ID3D11DeviceContext* ctx, ID3D11Texture2D* from, ID3D11RenderTargetView* to, uint32_t w, uint32_t h, float white_nits) {
        if (seen.Get() != from) {
            view.Reset(); seen = from;
            hr_check(dev->CreateShaderResourceView(from, nullptr, &view), "HDR picture");
        }
        const float peak = std::max(2.0f, 1000.0f / white_nits);
        const float v[4] = { 80.0f / white_nits, 0.8f, peak, 0.0f };
        ctx->UpdateSubresource(cb.Get(), 0, nullptr, v, 0, 0);
        const D3D11_VIEWPORT vp{ 0, 0, float(w), float(h), 0, 1 };
        ctx->RSSetViewports(1, &vp);
        ctx->RSSetState(rast.Get());
        ctx->IASetInputLayout(nullptr);
        ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx->VSSetShader(vs.Get(), nullptr, 0);
        ctx->PSSetShader(ps.Get(), nullptr, 0);
        ctx->PSSetConstantBuffers(0, 1, cb.GetAddressOf());
        ctx->PSSetShaderResources(0, 1, view.GetAddressOf());
        const float bf[4]{};
        ctx->OMSetBlendState(nullptr, bf, 0xFFFFFFFF);
        ctx->OMSetRenderTargets(1, &to, nullptr);
        ctx->Draw(3, 0);
        ID3D11ShaderResourceView* no = nullptr;
        ctx->PSSetShaderResources(0, 1, &no);
        ID3D11RenderTargetView* none = nullptr;
        ctx->OMSetRenderTargets(1, &none, nullptr);
    }
    void forget() { view.Reset(); seen.Reset(); }
};

} // namespace rc
