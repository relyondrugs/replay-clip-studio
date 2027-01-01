#pragma once
// Sends the finished picture to the virtual camera. Nothing is drawn or copied while
// no program is looking at the camera.
#include "gpu_compositor.hpp"
#include "../camera/share.hpp"

namespace rc {

inline constexpr const char* kCameraOutHlsl = R"(
Texture2D src : register(t0);
SamplerState smp : register(s0);
cbuffer Cb : register(b0) { float2 size; float2 part; }; // camera size; share of it that the picture fills
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 p = float2((id << 1) & 2, id & 2);
    return float4(p * float2(2, -2) + float2(-1, 1), 0, 1);
}
float3 at(float2 px) {
    float2 uv = (px / size - 0.5) / part + 0.5;
    if (any(uv < 0) || any(uv > 1)) return 0;
    return saturate(src.SampleLevel(smp, uv, 0).rgb);
}
// Four samples, so that a large picture made small stays smooth.
float3 soft(float2 px, float r) {
    return (at(px + float2(-r, -r)) + at(px + float2(r, -r)) + at(px + float2(-r, r)) + at(px + float2(r, r))) * 0.25;
}
float ps(float4 pos : SV_Position) : SV_Target {
    if (pos.y < size.y) return (16 + 219 * dot(soft(pos.xy, 0.25), float3(0.2126, 0.7152, 0.0722))) / 255;
    float2 c = floor(float2(pos.x * 0.5, pos.y - size.y));
    float3 rgb = soft(c * 2 + 1, 0.5);
    float y = dot(rgb, float3(0.2126, 0.7152, 0.0722));
    bool v = frac(floor(pos.x) * 0.5) > 0.25;
    return (128 + 224 * (v ? (rgb.r - y) / 1.5748 : (rgb.b - y) / 1.8556)) / 255;
}
)";

class CameraOut {
    HANDLE map = nullptr;
    rcam::Head* head = nullptr;
    uint32_t w = 0, h = 0;
    uint64_t number = 0;
    int64_t last = 0, asked_at = 0;
    LONG asked = 0, most = 0;
    ComPtr<ID3D11VertexShader> vs;
    ComPtr<ID3D11PixelShader> ps;
    ComPtr<ID3D11Buffer> cb;
    ComPtr<ID3D11Texture2D> tex, back[2];
    ComPtr<ID3D11RenderTargetView> rtv;
    bool waiting[2]{};
    unsigned turn = 0;

    static ComPtr<ID3DBlob> shader(const char* entry, const char* target) {
        ComPtr<ID3DBlob> code, err;
        hr_check(D3DCompile(kCameraOutHlsl, std::strlen(kCameraOutHlsl), nullptr, nullptr, nullptr, entry, target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &err), "virtual camera shader");
        return code;
    }
    void sizes(GpuDevice& g, uint32_t nw, uint32_t nh) {
        if (!vs) {
            auto a = shader("vs", "vs_5_0"), b = shader("ps", "ps_5_0");
            hr_check(g.dev->CreateVertexShader(a->GetBufferPointer(), a->GetBufferSize(), nullptr, &vs), "camera vs");
            hr_check(g.dev->CreatePixelShader(b->GetBufferPointer(), b->GetBufferSize(), nullptr, &ps), "camera ps");
            D3D11_BUFFER_DESC d{ 16, D3D11_USAGE_DEFAULT, D3D11_BIND_CONSTANT_BUFFER, 0, 0, 0 };
            hr_check(g.dev->CreateBuffer(&d, nullptr, &cb), "camera cb");
        }
        if (nw == w && nh == h) return;
        drop();
        D3D11_TEXTURE2D_DESC d{};
        d.Width = nw; d.Height = nh * 3 / 2;
        d.MipLevels = d.ArraySize = d.SampleDesc.Count = 1;
        d.Format = DXGI_FORMAT_R8_UNORM;
        d.BindFlags = D3D11_BIND_RENDER_TARGET;
        hr_check(g.dev->CreateTexture2D(&d, nullptr, &tex), "camera picture");
        hr_check(g.dev->CreateRenderTargetView(tex.Get(), nullptr, &rtv), "camera target");
        d.BindFlags = 0; d.Usage = D3D11_USAGE_STAGING; d.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        for (auto& b : back) hr_check(g.dev->CreateTexture2D(&d, nullptr, &b), "camera copy");
        w = nw; h = nh;
    }
    void drop() {
        tex.Reset(); rtv.Reset();
        for (auto& b : back) b.Reset();
        waiting[0] = waiting[1] = false;
        w = h = 0;
    }
    void publish(GpuDevice& g, unsigned i) {
        D3D11_MAPPED_SUBRESOURCE m{};
        const HRESULT hr = g.ctx->Map(back[i].Get(), 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, &m);
        if (hr == DXGI_ERROR_WAS_STILL_DRAWING) return;
        waiting[i] = false;
        hr_check(hr, "camera read");
        const uint64_t n = number + 1;
        auto* to = rcam::slot(head, n);
        for (uint32_t y = 0; y < h * 3 / 2; ++y) std::memcpy(to + size_t(y) * w, static_cast<uint8_t*>(m.pData) + size_t(y) * m.RowPitch, w);
        g.ctx->Unmap(back[i].Get(), 0);
        head->w[n % rcam::kSlots] = w; head->h[n % rcam::kSlots] = h;
        InterlockedExchange64(&head->newest, LONG64(n));
        number = n;
    }
public:
    ~CameraOut() { stop(); }
    bool on() const { return head != nullptr; }
    void start() {
        if (head) return;
        map = CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE, 0, rcam::kBytes, rcam::kName);
        const bool was_there = map && GetLastError() == ERROR_ALREADY_EXISTS;
        auto* p = map ? static_cast<rcam::Head*>(MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, rcam::kBytes)) : nullptr;
        const bool taken = p && was_there && p->magic == rcam::kMagic && p->live && GetTickCount64() - uint64_t(p->beat) < 3000;
        if (!p || taken) {
            if (p) UnmapViewOfFile(p);
            if (map) CloseHandle(map);
            map = nullptr;
            throw std::runtime_error(taken ? "Another copy of this app is using the virtual camera." : "The virtual camera could not start.");
        }
        p->magic = rcam::kMagic;
        number = uint64_t(p->newest); // a reader that stayed goes on from here
        p->beat = LONG64(GetTickCount64());
        InterlockedExchange(&p->live, 1);
        head = p; asked = most = 0; asked_at = last = 0;
    }
    void stop() {
        if (!head) return;
        InterlockedExchange(&head->live, 0);
        UnmapViewOfFile(head); CloseHandle(map);
        head = nullptr; map = nullptr;
        drop();
    }
    // Is any program showing the camera? Also the sign of life for it.
    bool watched(int64_t now) {
        if (!head) return false;
        InterlockedExchange64(&head->beat, LONG64(GetTickCount64()));
        // Readers say their height with every picture; the tallest of the last second counts.
        const LONG v = std::clamp<LONG>(InterlockedExchange(&head->want_h, 0), 0, rcam::kMaxH);
        most = std::max(most, v);
        if (v > asked) { asked = v; asked_at = now; }
        else if (now - asked_at > 10000000LL) { asked = most; most = 0; asked_at = now; if (!asked && w) drop(); }
        return asked > 0;
    }
    // After the picture was drawn, on the render thread.
    void send(GpuDevice& g, ID3D11ShaderResourceView* picture, ID3D11SamplerState* smooth, uint32_t pw, uint32_t ph, int64_t now) {
        constexpr int64_t period = 10000000 / 30;
        if (!head || !asked || now - last < period - 40000) return;
        last = now - last > period * 3 ? now : last + period;
        const uint32_t nh = uint32_t(asked) & ~7u;
        sizes(g, (nh * 16 / 9) & ~7u, nh);
        const unsigned i = turn++ % 2, other = i ^ 1;
        if (waiting[other]) publish(g, other);
        if (waiting[i]) publish(g, i);
        if (waiting[i]) return; // the graphics card is behind; skip one
        float c[4] = { float(w), float(h), 1, 1 };
        const float a = float(pw) / float(ph), b = float(w) / float(h);
        if (a > b) c[3] = b / a; else c[2] = a / b;
        auto* ctx = g.ctx.Get();
        ctx->UpdateSubresource(cb.Get(), 0, nullptr, c, 0, 0);
        D3D11_VIEWPORT view{ 0, 0, float(w), float(h * 3 / 2), 0, 1 };
        ctx->RSSetViewports(1, &view);
        ctx->RSSetState(nullptr);
        ctx->IASetInputLayout(nullptr);
        ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx->VSSetShader(vs.Get(), nullptr, 0);
        ctx->PSSetShader(ps.Get(), nullptr, 0);
        ctx->PSSetSamplers(0, 1, &smooth);
        ctx->PSSetConstantBuffers(0, 1, cb.GetAddressOf());
        ctx->PSSetShaderResources(0, 1, &picture);
        ctx->OMSetBlendState(nullptr, nullptr, 0xFFFFFFFF);
        ID3D11RenderTargetView* to = rtv.Get();
        ctx->OMSetRenderTargets(1, &to, nullptr);
        ctx->Draw(3, 0);
        ID3D11ShaderResourceView* none = nullptr; to = nullptr;
        ctx->PSSetShaderResources(0, 1, &none);
        ctx->OMSetRenderTargets(1, &to, nullptr);
        ctx->CopyResource(back[i].Get(), tex.Get());
        ctx->Flush();
        waiting[i] = true;
    }
};

} // namespace rc
