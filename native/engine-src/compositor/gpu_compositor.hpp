#pragma once
#include "common.hpp"
#include <wincodec.h>
#pragma comment(lib, "windowscodecs.lib")

namespace rc {

struct LayerTex {
    ComPtr<ID3D11Texture2D> tex;
    ComPtr<ID3D11ShaderResourceView> srv;
    uint32_t width = 0;
    uint32_t height = 0;
    bool premultiplied = false;
    bool flip_y = false;
    bool force_opaque = false;
};

struct LayerRectCb {
    float dest[4];       // x0, y0, x1, y1 in canvas pixels
    float uv[4];         // u0, v0, du, dv
    float clamp_uv[4];   // minU, minV, maxU, maxV
    float params[4];     // opacity, premul(0/1), flipY(0/1), force opaque(0/1)
    float turn[4];       // cos, sin, centre x, centre y (canvas pixels)
    float look[4];       // brightness, contrast factor, saturation factor, flags (1 flipH, 2 flipV, 4 darken)
    float canvas[4];     // width, height
};
static_assert(sizeof(LayerRectCb) == 112);

struct PreviewSwapCb {
    float scale_uv[4];
};
static_assert(sizeof(PreviewSwapCb) == 16);

constexpr const char* kCompositorHlsl = R"(
cbuffer LayerCB : register(b0) {
    float4 dest;
    float4 uv_rect;
    float4 clamp_uv;
    float4 params;
    float4 turn;
    float4 look;
    float4 canvas;
};
Texture2D srcTex : register(t0);
SamplerState linSamp : register(s0);

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs_layer(uint id : SV_VertexID) {
    float2 c = float2((id & 1) ? 1.0 : 0.0, (id & 2) ? 1.0 : 0.0);
    VSOut o;
    float2 px = float2(lerp(dest.x, dest.z, c.x), lerp(dest.y, dest.w, c.y));
    float2 d = px - turn.zw;
    px = turn.zw + float2(d.x * turn.x - d.y * turn.y, d.x * turn.y + d.y * turn.x);
    o.pos = float4(px.x / canvas.x * 2.0 - 1.0, 1.0 - px.y / canvas.y * 2.0, 0.0, 1.0);
    o.uv = uv_rect.xy + c * uv_rect.zw;
    return o;
}

float4 ps_layer(VSOut i) : SV_Target {
    float2 u = clamp(i.uv, clamp_uv.xy, clamp_uv.zw);
    // Mirror after clamping, so a crop stays on the edge the person sees.
    int bits = int(look.w + 0.5);
    if (bits & 1) u.x = 1.0 - u.x;
    if (bits & 2) u.y = 1.0 - u.y;
    if (params.z > 0.5) u.y = 1.0 - u.y;
    float4 col = srcTex.SampleLevel(linSamp, u, 0);
    float op = params.x;
    float a = params.w > 0.5 ? 1.0 : col.a;
    float3 rgb = col.rgb;
    if (look.x != 0.0 || look.y != 1.0 || look.z != 1.0) {
        if (params.w <= 0.5 && params.y > 0.5) rgb /= max(a, 0.0001);
        rgb = (rgb - 0.5) * look.y + 0.5 + look.x;
        rgb = saturate(lerp(dot(rgb, float3(0.2126, 0.7152, 0.0722)).xxx, rgb, look.z));
        if (params.w <= 0.5 && params.y > 0.5) rgb *= a;
    }
    if (params.w <= 0.5 && params.y <= 0.5) rgb *= a;
    rgb *= op;
    a *= op;
    if (bits & 4) rgb += 1.0 - a; // darken: a see-through part changes nothing
    return float4(rgb, a);
}

// How much each place of a layer covers, as a grey picture.
float4 ps_cover(VSOut i) : SV_Target { return ps_layer(i).aaaa; }

VSOut vs_fs(uint id : SV_VertexID) {
    VSOut o;
    float2 p = float2((id << 1) & 2, id & 2);
    o.pos = float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = p;
    return o;
}

float4 ps_plain(VSOut i) : SV_Target { return float4(srcTex.SampleLevel(linSamp, i.uv, 0).rgb, 1.0); }

// Converts BGRA shader view (actually RGBA sampled in HLSL) -> swapped BGRA so raw readback is RGBA8
float4 ps_rgba_copy(VSOut i) : SV_Target {
    float4 c = srcTex.SampleLevel(linSamp, i.uv, 0);
    // Target is B8G8R8A8_UNORM: writing (b, g, r, a) stores bytes [R, G, B, A] in memory!
    return float4(c.b, c.g, c.r, 1.0);
}

// Linear-light fade blend between outgoing (t0) and incoming (t1)
Texture2D texB : register(t1);
float4 ps_fade(VSOut i) : SV_Target {
    float3 a = srcTex.SampleLevel(linSamp, i.uv, 0).rgb;
    float3 b = texB.SampleLevel(linSamp, i.uv, 0).rgb;
    float alpha = saturate(params.x);
    float3 lin = lerp(pow(saturate(a), 2.2), pow(saturate(b), 2.2), alpha);
    return float4(pow(saturate(lin), 1.0 / 2.2), 1.0);
}
)";

// Compute exact destination NDC rect and source UV rect matching Hybrid Black's CSS layout.
inline bool compute_layer_draw(
    const LayerPlan& l,
    uint32_t canvas_w,
    uint32_t canvas_h,
    uint32_t src_w,
    uint32_t src_h,
    LayerRectCb& cb)
{
    if (!l.visible || l.opacity <= 0.001f || !canvas_w || !canvas_h || !src_w || !src_h) return false;

    // Hybrid Black container box in canvas pixels:
    // left = (50 + pos.x)%, top = (50 + pos.y)%, width = scale%,
    // height = (kind=="text" ? max(14, round(scale * 0.48)) : scale)%, centered (-50%, -50%)
    const double cw = double(canvas_w);
    const double ch = double(canvas_h);
    const double box_w = cw * (double(l.scale) / 100.0);
    const double h_pct = l.scale_y > 0.0f ? double(l.scale_y) : (l.kind == "text") ? std::max(14.0, std::round(double(l.scale) * 0.48)) : double(l.scale);
    const double box_h = ch * (h_pct / 100.0);
    const double cx = cw * (0.5 + double(l.pos_x) / 100.0);
    const double cy = ch * (0.5 + double(l.pos_y) / 100.0);
    const double box_x0 = cx - box_w * 0.5;
    const double box_y0 = cy - box_h * 0.5;

    // Fit the complete source once. Trimming one edge must not recenter the other.
    double dst_x0=box_x0, dst_y0=box_y0, dst_w=box_w, dst_h=box_h;
    double su0=0.0, sv0=0.0, suw=1.0, svh=1.0;
    if (!src_w || !src_h || dst_w<1.0 || dst_h<1.0) return false;

    // For text overlays, the rendered texture already matches its own aspect cleanly -> always contain inside box
    std::string fit = l.kind == "text" ? "contain" : l.fit_mode;
    const double eff_sw = double(src_w) * suw;
    const double eff_sh = double(src_h) * svh;
    const bool wider = (eff_sw * dst_h) > (dst_w * eff_sh);

    if (fit == "contain") {
        const double ow = wider ? dst_w : (dst_h * eff_sw / eff_sh);
        const double oh = wider ? (dst_w * eff_sh / eff_sw) : dst_h;
        dst_x0 += (dst_w - ow) * 0.5;
        dst_y0 += (dst_h - oh) * 0.5;
        dst_w = ow;
        dst_h = oh;
    } else if (fit == "cover") {
        if (wider) {
            double new_suw = suw * ((dst_w / dst_h) / (eff_sw / eff_sh));
            su0 += (suw - new_suw) * 0.5;
            suw = new_suw;
        } else {
            double new_svh = svh * ((eff_sw / eff_sh) / (dst_w / dst_h));
            sv0 += (svh - new_svh) * 0.5;
            svh = new_svh;
        }
    }
    const double left=l.crop_l/100.0, top=l.crop_t/100.0;
    const double wf=1.0-left-l.crop_r/100.0, hf=1.0-top-l.crop_b/100.0;
    dst_x0+=dst_w*left; dst_y0+=dst_h*top;
    su0+=suw*left; sv0+=svh*top;
    dst_w*=wf; dst_h*=hf; suw*=wf; svh*=hf;
    if (dst_w<1.0 || dst_h<1.0) return false;
    // The vertex shader turns these canvas pixels and maps them to NDC.
    cb.dest[0] = float(dst_x0);
    cb.dest[1] = float(dst_y0);
    cb.dest[2] = float(dst_x0 + dst_w);
    cb.dest[3] = float(dst_y0 + dst_h);
    const double rad = double(l.rotation) * 3.14159265358979323846 / 180.0;
    cb.turn[0] = l.rotation == 0.0f ? 1.0f : float(std::cos(rad));
    cb.turn[1] = l.rotation == 0.0f ? 0.0f : float(std::sin(rad));
    cb.turn[2] = float(cx);
    cb.turn[3] = float(cy);
    cb.look[0] = l.brightness * 0.005f;
    cb.look[1] = 1.0f + l.contrast * (l.contrast > 0.0f ? 0.02f : 0.01f);
    cb.look[2] = 1.0f + l.saturation * (l.saturation > 0.0f ? 0.02f : 0.01f);
    cb.look[3] = float((l.flip_h ? 1 : 0) | (l.flip_v ? 2 : 0) | (l.blend == 5 ? 4 : 0));
    cb.canvas[0] = float(canvas_w);
    cb.canvas[1] = float(canvas_h);

    cb.uv[0] = float(su0);
    cb.uv[1] = float(sv0);
    cb.uv[2] = float(suw);
    cb.uv[3] = float(svh);

    const float half_u = 0.5f / float(src_w);
    const float half_v = 0.5f / float(src_h);
    cb.clamp_uv[0] = std::max(half_u, float(su0) + half_u);
    cb.clamp_uv[1] = std::max(half_v, float(sv0) + half_v);
    cb.clamp_uv[2] = std::min(1.0f - half_u, float(su0 + suw) - half_u);
    cb.clamp_uv[3] = std::min(1.0f - half_v, float(sv0 + svh) - half_v);

    cb.params[0] = l.opacity;
    cb.params[1] = 1.0f;
    cb.params[2] = 0.0f;
    cb.params[3] = 0.0f;
    return true;
}

// Vendor and device number: the same card keeps its id after a restart.
inline std::string adapter_id(const DXGI_ADAPTER_DESC1& d) {
    char b[32];
    std::snprintf(b, sizeof(b), "%04x:%04x", d.VendorId, d.DeviceId);
    return b;
}
// Set by the host before the engine is created; empty = automatic.
inline std::string& wanted_adapter() { static std::string id; return id; }

// Hardware video encoders Windows lists for one card. By default only those the driver ties to
// exactly this card. `same_maker` also takes those it only ties to the maker of the card.
inline std::vector<ComPtr<IMFActivate>> hardware_encoders(const DXGI_ADAPTER_DESC1& card, const GUID& format, bool same_maker = false) {
#ifdef RCS_ENCODER_TEST
    if (RCS_ENCODER_TEST(card)) return {}; // acts like a PC without them
#endif
    MFT_REGISTER_TYPE_INFO in{ MFMediaType_Video, MFVideoFormat_NV12 }, out{ MFMediaType_Video, format };
    const UINT32 flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    IMFActivate** all = nullptr;
    UINT32 count = 0;
    if (same_maker) hr_check(MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, &in, &out, &all, &count), "Search for video encoders");
    else {
        ComPtr<IMFAttributes> a;
        hr_check(MFCreateAttributes(&a, 1), "encoder discovery attributes");
        hr_check(a->SetBlob(MFT_ENUM_ADAPTER_LUID, reinterpret_cast<const BYTE*>(&card.AdapterLuid), sizeof(LUID)), "encoder adapter identity");
        hr_check(MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, &in, &out, a.Get(), &all, &count), "Search for video encoders of the card");
    }
    std::vector<ComPtr<IMFActivate>> list(count);
    for (UINT32 i = 0; i < count; ++i) list[i].Attach(all[i]);
    CoTaskMemFree(all);
    if (same_maker) {
        wchar_t maker[16];
        swprintf_s(maker, L"VEN_%04X", card.VendorId);
        std::erase_if(list, [&](const auto& e) {
            wchar_t id[64]{};
            return FAILED(e->GetString(MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, id, 64, nullptr)) || _wcsicmp(id, maker);
        });
    }
    return list;
}
inline bool can_encode(const DXGI_ADAPTER_DESC1& card) {
    try { return !hardware_encoders(card, MFVideoFormat_H264).empty(); } catch (const std::exception&) { return false; }
}

class GpuDevice {
public:
    std::vector<std::pair<std::string, std::string>> all; // id, name

    ComPtr<IDXGIAdapter3> adapter;
    DXGI_ADAPTER_DESC1 desc{};
    ComPtr<ID3D11Device> dev;
    ComPtr<ID3D11DeviceContext> ctx;
    ComPtr<ID3D11VideoDevice> vd;
    ComPtr<ID3D11VideoContext1> vc;
    bool is_nvidia = false;

    GpuDevice() {
        ComPtr<IDXGIFactory1> factory;
        hr_check(CreateDXGIFactory1(IID_PPV_ARGS(&factory)), "CreateDXGIFactory1");

        for (UINT i = 0;; ++i) {
            ComPtr<IDXGIAdapter1> cand;
            if (factory->EnumAdapters1(i, &cand) == DXGI_ERROR_NOT_FOUND) break;
            DXGI_ADAPTER_DESC1 d{};
            cand->GetDesc1(&d);
            if (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) continue;
            auto id = adapter_id(d);
            if (std::none_of(all.begin(), all.end(), [&](const auto& a) { return a.first == id; }))
                all.emplace_back(id, wide_to_utf8(d.Description));
        }
        // Prefer NVIDIA, otherwise any hardware adapter. One that does not work is passed over, and
        // so is one that cannot make video (GT 1030, MX laptops) while another card can.
        std::string why;
        for (int pass = 0; pass < 4 && !vc; ++pass) {
            for (UINT i = 0; !vc; ++i) {
                ComPtr<IDXGIAdapter1> cand;
                if (factory->EnumAdapters1(i, &cand) == DXGI_ERROR_NOT_FOUND) break;
                DXGI_ADAPTER_DESC1 d{};
                cand->GetDesc1(&d);
                if (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) continue;
                const bool nvidia = d.VendorId == 0x10de;
                if (!wanted_adapter().empty()) { if (pass || adapter_id(d) != wanted_adapter()) continue; }
                else if (nvidia != (pass % 2 == 0) || (pass < 2 && !can_encode(d))) continue;
                try {
                    open(cand.Get());
                    desc = d;
                    is_nvidia = nvidia;
                } catch (const std::exception& e) {
                    if (why.empty()) why = wide_to_utf8(d.Description) + ": " + e.what();
                    vc.Reset(); vd.Reset(); ctx.Reset(); dev.Reset(); adapter.Reset();
                }
            }
        }
        if (!vc) throw std::runtime_error(!why.empty() ? why : wanted_adapter().empty() ? "No hardware DXGI adapter found"
            : "The chosen graphics card was not found. Pick another one in Settings, Recording.");

        ComPtr<ID3D11Multithread> mt;
        if (SUCCEEDED(ctx.As(&mt))) mt->SetMultithreadProtected(TRUE);

        // A game can fill the whole graphics card; this small copy goes first.
        ComPtr<IDXGIDevice> dxgi;
        if (SUCCEEDED(dev.As(&dxgi))) dxgi->SetGPUThreadPriority(7);

    }

private:
    void open(IDXGIAdapter1* chosen) {
        hr_check(chosen->QueryInterface(IID_PPV_ARGS(&adapter)), "Query IDXGIAdapter3");
        D3D_FEATURE_LEVEL levels[] = { D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0 };
        HRESULT hr = E_FAIL;
        for (UINT flags : { UINT(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT), UINT(D3D11_CREATE_DEVICE_BGRA_SUPPORT) }) {
            dev.Reset(); ctx.Reset();
            hr = D3D11CreateDevice(chosen, D3D_DRIVER_TYPE_UNKNOWN, nullptr, flags,
                levels, 2, D3D11_SDK_VERSION, &dev, nullptr, &ctx);
            if (SUCCEEDED(hr)) break;
        }
        hr_check(hr, "D3D11CreateDevice");
        hr_check(dev.As(&vd), "Query ID3D11VideoDevice");
        hr_check(ctx.As(&vc), "Query ID3D11VideoContext1");
    }
};

class ProgramRenderer {
public:
    GpuDevice& gpu;
    uint32_t W = 0, H = 0, FPS = 60;

    ComPtr<ID3D11VertexShader> vs_layer, vs_fs;
    ComPtr<ID3D11PixelShader> ps_layer, ps_rgba_copy, ps_fade;
    ComPtr<ID3D11Buffer> cb;
    ComPtr<ID3D11SamplerState> sampler, sampler_sharp;
    ComPtr<ID3D11BlendState> blend_premul;
    std::array<ComPtr<ID3D11BlendState>, 5> blend_more; // add, screen, multiply, lighten, darken
    ComPtr<ID3D11BlendState> blend_opaque;
    ComPtr<ID3D11RasterizerState> rast;

    ComPtr<ID3D11Texture2D> canvas, canvas_prev, canvas_curr;
    ComPtr<ID3D11RenderTargetView> rtv_canvas, rtv_prev, rtv_curr;
    ComPtr<ID3D11ShaderResourceView> srv_prev, srv_curr, srv_canvas;
    ComPtr<ID3D11VideoProcessorEnumerator> vp_enum;
    ComPtr<ID3D11VideoProcessor> vp;
    ComPtr<ID3D11VideoProcessorInputView> vp_in;

    // Preview readback pipeline (bounded, GPU-scaled + R/B swapped so bytes are RGBA8)
    uint32_t pv_w = 0, pv_h = 0;
    ComPtr<ID3D11Texture2D> pv_tex;
    ComPtr<ID3D11RenderTargetView> pv_rtv;
    // A single in-flight GPU copy, never overwritten before completion.
    ComPtr<ID3D11Texture2D> pv_staging;
    ComPtr<ID3D11Query> pv_done;
    bool pv_pending = false;
    bool pv_discard = false;
    static ComPtr<ID3DBlob> compile(const char* entry, const char* target) {
        ComPtr<ID3DBlob> blob, err;
        HRESULT hr = D3DCompile(
            kCompositorHlsl, std::strlen(kCompositorHlsl), nullptr, nullptr, nullptr,
            entry, target, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &blob, &err);
        if (FAILED(hr)) {
            std::string msg = err ? std::string(static_cast<char*>(err->GetBufferPointer()), err->GetBufferSize()) : "shader compile failed";
            throw std::runtime_error(msg);
        }
        return blob;
    }

    ProgramRenderer(GpuDevice& g, uint32_t w, uint32_t h, uint32_t fps) : gpu(g), W(w), H(h), FPS(fps) {
        auto vbl = compile("vs_layer", "vs_5_0");
        auto vbf = compile("vs_fs", "vs_5_0");
        auto psl = compile("ps_layer", "ps_5_0");
        auto psr = compile("ps_rgba_copy", "ps_5_0");
        auto psf = compile("ps_fade", "ps_5_0");

        hr_check(g.dev->CreateVertexShader(vbl->GetBufferPointer(), vbl->GetBufferSize(), nullptr, &vs_layer), "vs_layer");
        hr_check(g.dev->CreateVertexShader(vbf->GetBufferPointer(), vbf->GetBufferSize(), nullptr, &vs_fs), "vs_fs");
        hr_check(g.dev->CreatePixelShader(psl->GetBufferPointer(), psl->GetBufferSize(), nullptr, &ps_layer), "ps_layer");
        hr_check(g.dev->CreatePixelShader(psr->GetBufferPointer(), psr->GetBufferSize(), nullptr, &ps_rgba_copy), "ps_rgba_copy");
        hr_check(g.dev->CreatePixelShader(psf->GetBufferPointer(), psf->GetBufferSize(), nullptr, &ps_fade), "ps_fade");

        D3D11_BUFFER_DESC bd{};
        bd.ByteWidth = sizeof(LayerRectCb);
        bd.Usage = D3D11_USAGE_DEFAULT;
        bd.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
        hr_check(g.dev->CreateBuffer(&bd, nullptr, &cb), "cb");

        D3D11_SAMPLER_DESC sd{};
        sd.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
        sd.AddressU = sd.AddressV = sd.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
        sd.MaxLOD = D3D11_FLOAT32_MAX;
        hr_check(g.dev->CreateSamplerState(&sd, &sampler), "sampler");
        sd.Filter = D3D11_FILTER_MIN_MAG_MIP_POINT;
        hr_check(g.dev->CreateSamplerState(&sd, &sampler_sharp), "sampler_sharp");

        D3D11_BLEND_DESC bdp{};
        bdp.RenderTarget[0].BlendEnable = TRUE;
        bdp.RenderTarget[0].SrcBlend = D3D11_BLEND_ONE;
        bdp.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
        bdp.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
        bdp.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
        bdp.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
        bdp.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
        bdp.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL;
        hr_check(g.dev->CreateBlendState(&bdp, &blend_premul), "blend_premul");
        const struct { D3D11_BLEND src, dst; D3D11_BLEND_OP op; } more[5] = {
            { D3D11_BLEND_ONE, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD },
            { D3D11_BLEND_ONE, D3D11_BLEND_INV_SRC_COLOR, D3D11_BLEND_OP_ADD },
            { D3D11_BLEND_DEST_COLOR, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_OP_ADD },
            { D3D11_BLEND_ONE, D3D11_BLEND_ONE, D3D11_BLEND_OP_MAX },
            { D3D11_BLEND_ONE, D3D11_BLEND_ONE, D3D11_BLEND_OP_MIN },
        };
        for (size_t i = 0; i < 5; ++i) {
            auto b = bdp;
            b.RenderTarget[0].SrcBlend = more[i].src;
            b.RenderTarget[0].DestBlend = more[i].dst;
            b.RenderTarget[0].BlendOp = more[i].op;
            b.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ZERO;
            b.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_ONE;
            hr_check(g.dev->CreateBlendState(&b, &blend_more[i]), "blend_more");
        }

        D3D11_BLEND_DESC bdo{};
        bdo.RenderTarget[0].BlendEnable = FALSE;
        bdo.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL;
        hr_check(g.dev->CreateBlendState(&bdo, &blend_opaque), "blend_opaque");

        D3D11_RASTERIZER_DESC rd{};
        rd.FillMode = D3D11_FILL_SOLID;
        rd.CullMode = D3D11_CULL_NONE;
        rd.DepthClipEnable = TRUE;
        hr_check(g.dev->CreateRasterizerState(&rd, &rast), "rast");

        resize(w, h, fps);
    }

    void resize(uint32_t w, uint32_t h, uint32_t fps) {
        W = even_dim(w);
        H = even_dim(h);
        FPS = fps;
        canvas.Reset(); canvas_prev.Reset(); canvas_curr.Reset();
        rtv_canvas.Reset(); rtv_prev.Reset(); rtv_curr.Reset();
        srv_prev.Reset(); srv_curr.Reset(); srv_canvas.Reset();
        vp_in.Reset(); vp.Reset(); vp_enum.Reset();

        D3D11_TEXTURE2D_DESC td{};
        td.Width = W; td.Height = H;
        td.MipLevels = td.ArraySize = td.SampleDesc.Count = 1;
        td.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        td.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        hr_check(gpu.dev->CreateTexture2D(&td, nullptr, &canvas), "canvas");
        hr_check(gpu.dev->CreateRenderTargetView(canvas.Get(), nullptr, &rtv_canvas), "rtv_canvas");
        hr_check(gpu.dev->CreateShaderResourceView(canvas.Get(), nullptr, &srv_canvas), "srv_canvas");

        hr_check(gpu.dev->CreateTexture2D(&td, nullptr, &canvas_prev), "canvas_prev");
        hr_check(gpu.dev->CreateRenderTargetView(canvas_prev.Get(), nullptr, &rtv_prev), "rtv_prev");
        hr_check(gpu.dev->CreateShaderResourceView(canvas_prev.Get(), nullptr, &srv_prev), "srv_prev");

        hr_check(gpu.dev->CreateTexture2D(&td, nullptr, &canvas_curr), "canvas_curr");
        hr_check(gpu.dev->CreateRenderTargetView(canvas_curr.Get(), nullptr, &rtv_curr), "rtv_curr");
        hr_check(gpu.dev->CreateShaderResourceView(canvas_curr.Get(), nullptr, &srv_curr), "srv_curr");

        D3D11_VIDEO_PROCESSOR_CONTENT_DESC cd{};
        cd.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
        cd.InputWidth = W; cd.InputHeight = H;
        cd.OutputWidth = W; cd.OutputHeight = H;
        cd.InputFrameRate = { FPS, 1 };
        cd.OutputFrameRate = { FPS, 1 };
        cd.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
        hr_check(gpu.vd->CreateVideoProcessorEnumerator(&cd, &vp_enum), "CreateVideoProcessorEnumerator");
        hr_check(gpu.vd->CreateVideoProcessor(vp_enum.Get(), 0, &vp), "CreateVideoProcessor");
        gpu.vc->VideoProcessorSetStreamFrameFormat(vp.Get(), 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        gpu.vc->VideoProcessorSetStreamColorSpace1(vp.Get(), 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
        gpu.vc->VideoProcessorSetOutputColorSpace1(vp.Get(), DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
        RECT rc{ 0, 0, LONG(W), LONG(H) };
        gpu.vc->VideoProcessorSetStreamSourceRect(vp.Get(), 0, TRUE, &rc);
        gpu.vc->VideoProcessorSetStreamDestRect(vp.Get(), 0, TRUE, &rc);
        gpu.vc->VideoProcessorSetOutputTargetRect(vp.Get(), TRUE, &rc);

        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC ivd{};
        ivd.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
        hr_check(gpu.vd->CreateVideoProcessorInputView(canvas.Get(), vp_enum.Get(), &ivd, &vp_in), "vp_in");

        pv_w = 0; pv_h = 0; // recreate preview target lazily
    }

    void ensure_preview_target(uint32_t max_w, uint32_t max_h) {
        double scale = std::min(1.0, std::min(double(max_w) / double(W), double(max_h) / double(H)));
        uint32_t tw = even_dim(static_cast<uint32_t>(std::round(W * scale)), 64, 1920);
        uint32_t th = even_dim(static_cast<uint32_t>(std::round(H * scale)), 64, 1080);
        if (tw == pv_w && th == pv_h && pv_tex) return;
        pv_w = tw; pv_h = th;
        pv_tex.Reset(); pv_rtv.Reset();
        pv_staging.Reset(); pv_done.Reset(); pv_pending=false; pv_discard=false;

        D3D11_TEXTURE2D_DESC td{};
        td.Width = pv_w; td.Height = pv_h;
        td.MipLevels = td.ArraySize = td.SampleDesc.Count = 1;
        td.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        td.BindFlags = D3D11_BIND_RENDER_TARGET;
        hr_check(gpu.dev->CreateTexture2D(&td, nullptr, &pv_tex), "pv_tex");
        hr_check(gpu.dev->CreateRenderTargetView(pv_tex.Get(), nullptr, &pv_rtv), "pv_rtv");

        td.BindFlags = 0;
        td.Usage = D3D11_USAGE_STAGING;
        td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        hr_check(gpu.dev->CreateTexture2D(&td, nullptr, &pv_staging), "pv_staging");
        D3D11_QUERY_DESC q{D3D11_QUERY_EVENT,0};
        hr_check(gpu.dev->CreateQuery(&q, &pv_done), "pv_complete");
    }
    void draw_scene_to(ID3D11RenderTargetView* target, const std::vector<LayerPlan>& layers, const std::function<const LayerTex*(const LayerPlan&)>& resolver) {
        auto* ctx = gpu.ctx.Get();
        const float black[4] = { 0.0f, 0.0f, 0.0f, 1.0f };
        ctx->ClearRenderTargetView(target, black);

        D3D11_VIEWPORT vp_rect{ 0, 0, float(W), float(H), 0.0f, 1.0f };
        ctx->RSSetViewports(1, &vp_rect);
        ctx->RSSetState(rast.Get());
        ctx->IASetInputLayout(nullptr);
        ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        ctx->VSSetShader(vs_layer.Get(), nullptr, 0);
        ctx->VSSetConstantBuffers(0, 1, cb.GetAddressOf());
        ctx->PSSetShader(ps_layer.Get(), nullptr, 0);
        ctx->PSSetSamplers(0, 1, sampler.GetAddressOf());
        ctx->PSSetConstantBuffers(0, 1, cb.GetAddressOf());
        const float bf[4] = { 0, 0, 0, 0 };
        ctx->OMSetBlendState(blend_premul.Get(), bf, 0xFFFFFFFF);
        ctx->OMSetRenderTargets(1, &target, nullptr);

        for (const auto& layer : layers) {
            if (!layer.visible || layer.opacity <= 0.001f) continue;
            const LayerTex* tex = resolver(layer);
            if (!tex || !tex->srv || !tex->width || !tex->height) continue;
            LayerRectCb rcb{};
            if (!compute_layer_draw(layer, W, H, tex->width, tex->height, rcb)) continue;
            rcb.params[1] = tex->premultiplied ? 1.0f : 0.0f;
            rcb.params[2] = tex->flip_y ? 1.0f : 0.0f;
            rcb.params[3] = tex->force_opaque ? 1.0f : 0.0f;
            ctx->UpdateSubresource(cb.Get(), 0, nullptr, &rcb, 0, 0);
            ID3D11ShaderResourceView* sr = tex->srv.Get();
            ctx->PSSetShaderResources(0, 1, &sr);
            ctx->PSSetSamplers(0, 1, layer.sharp ? sampler_sharp.GetAddressOf() : sampler.GetAddressOf());
            ctx->OMSetBlendState(layer.blend ? blend_more[size_t(layer.blend) - 1].Get() : blend_premul.Get(), bf, 0xFFFFFFFF);
            ctx->Draw(4, 0);
        }

        ID3D11ShaderResourceView* null_sr = nullptr;
        ctx->PSSetShaderResources(0, 1, &null_sr);
        ID3D11RenderTargetView* null_rtv = nullptr;
        ctx->OMSetRenderTargets(1, &null_rtv, nullptr);
    }

    // Writes a full-size PNG of the whole picture or of one source's own texture.
    void save_png(ID3D11Texture2D* tex, bool opaque, bool flip_y, const std::string& path) {
        D3D11_TEXTURE2D_DESC td{};
        tex->GetDesc(&td);
        const bool rgba = td.Format == DXGI_FORMAT_R8G8B8A8_UNORM;
        if (!rgba && td.Format != DXGI_FORMAT_B8G8R8A8_UNORM) throw std::runtime_error("This source cannot be saved as a picture.");
        td.MipLevels = td.ArraySize = td.SampleDesc.Count = 1;
        td.BindFlags = td.MiscFlags = 0;
        td.Usage = D3D11_USAGE_STAGING;
        td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        ComPtr<ID3D11Texture2D> copy;
        hr_check(gpu.dev->CreateTexture2D(&td, nullptr, &copy), "picture copy");
        gpu.ctx->CopySubresourceRegion(copy.Get(), 0, 0, 0, 0, tex, 0, nullptr);
        std::vector<uint8_t> px(size_t(td.Width) * td.Height * 4);
        D3D11_MAPPED_SUBRESOURCE m{};
        hr_check(gpu.ctx->Map(copy.Get(), 0, D3D11_MAP_READ, 0, &m), "picture read");
        for (UINT y = 0; y < td.Height; ++y) {
            auto* row = &px[size_t(y) * td.Width * 4];
            std::memcpy(row, static_cast<uint8_t*>(m.pData) + size_t(flip_y ? td.Height - 1 - y : y) * m.RowPitch, size_t(td.Width) * 4);
            for (UINT x = 0; x < td.Width; ++x) {
                if (rgba) std::swap(row[x * 4], row[x * 4 + 2]);
                if (opaque) row[x * 4 + 3] = 255;
            }
        }
        gpu.ctx->Unmap(copy.Get(), 0);
        ComPtr<IWICImagingFactory> wic;
        hr_check(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&wic)), "WIC");
        ComPtr<IWICStream> out;
        ComPtr<IWICBitmapEncoder> enc;
        ComPtr<IWICBitmapFrameEncode> frame;
        hr_check(wic->CreateStream(&out), "PNG stream");
        hr_check(out->InitializeFromFilename(utf8_to_wide(path).c_str(), GENERIC_WRITE), "PNG file");
        hr_check(wic->CreateEncoder(GUID_ContainerFormatPng, nullptr, &enc), "PNG encoder");
        hr_check(enc->Initialize(out.Get(), WICBitmapEncoderNoCache), "PNG start");
        hr_check(enc->CreateNewFrame(&frame, nullptr), "PNG frame");
        hr_check(frame->Initialize(nullptr), "PNG frame start");
        hr_check(frame->SetSize(td.Width, td.Height), "PNG size");
        WICPixelFormatGUID f = GUID_WICPixelFormat32bppBGRA;
        hr_check(frame->SetPixelFormat(&f), "PNG format");
        if (f != GUID_WICPixelFormat32bppBGRA) throw std::runtime_error("PNG format is unavailable.");
        hr_check(frame->WritePixels(td.Height, td.Width * 4, UINT(px.size()), px.data()), "PNG write");
        hr_check(frame->Commit(), "PNG frame end");
        hr_check(enc->Commit(), "PNG end");
    }

    // Render a single scene or cross-fade outgoing -> incoming onto `canvas`.
    void render_program(
        const std::vector<LayerPlan>& curr_layers,
        const std::vector<LayerPlan>* prev_layers,
        float fade_alpha,
        const std::function<const LayerTex*(const LayerPlan&)>& resolver)
    {
        if (!prev_layers || fade_alpha >= 0.999f) {
            draw_scene_to(rtv_canvas.Get(), curr_layers, resolver);
            return;
        }
        if (fade_alpha <= 0.001f) {
            draw_scene_to(rtv_canvas.Get(), *prev_layers, resolver);
            return;
        }
        draw_scene_to(rtv_prev.Get(), *prev_layers, resolver);
        draw_scene_to(rtv_curr.Get(), curr_layers, resolver);

        auto* ctx = gpu.ctx.Get();
        D3D11_VIEWPORT vp_rect{ 0, 0, float(W), float(H), 0.0f, 1.0f };
        ctx->RSSetViewports(1, &vp_rect);
        ctx->RSSetState(rast.Get());
        ctx->IASetInputLayout(nullptr);
        ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx->VSSetShader(vs_fs.Get(), nullptr, 0);
        ctx->PSSetShader(ps_fade.Get(), nullptr, 0);
        ctx->PSSetSamplers(0, 1, sampler.GetAddressOf());
        LayerRectCb rcb{};
        rcb.params[0] = fade_alpha;
        ctx->UpdateSubresource(cb.Get(), 0, nullptr, &rcb, 0, 0);
        ctx->PSSetConstantBuffers(0, 1, cb.GetAddressOf());
        ID3D11ShaderResourceView* srs[2] = { srv_prev.Get(), srv_curr.Get() };
        ctx->PSSetShaderResources(0, 2, srs);
        const float bf[4] = { 0, 0, 0, 0 };
        ctx->OMSetBlendState(blend_opaque.Get(), bf, 0xFFFFFFFF);
        ID3D11RenderTargetView* target = rtv_canvas.Get();
        ctx->OMSetRenderTargets(1, &target, nullptr);
        ctx->Draw(3, 0);
        ID3D11ShaderResourceView* nulls[2] = { nullptr, nullptr };
        ctx->PSSetShaderResources(0, 2, nulls);
        ID3D11RenderTargetView* null_rtv = nullptr;
        ctx->OMSetRenderTargets(1, &null_rtv, nullptr);
    }

    // The old staging texture can contain a different selected source. Drop it
    // before the first frame of a new preview generation.
    void reset_preview_readback() { pv_discard = pv_pending; }
    // Nothing shows the preview any more: give its pictures back.
    void release_preview() {
        pv_tex.Reset(); pv_rtv.Reset(); pv_staging.Reset(); pv_done.Reset();
        pv_pending = pv_discard = false;
    }

    // Converts program canvas -> RGBA8 packed bytes in `out` at up to (max_w x max_h).
    bool readback_preview_rgba(uint32_t max_w, uint32_t max_h, std::vector<uint8_t>& out, uint32_t& out_w, uint32_t& out_h, bool submit_preview_only = true) {
        ensure_preview_target(max_w, max_h);
        auto* ctx = gpu.ctx.Get();
        bool have_output = false;
        if (pv_pending) {
            BOOL done = FALSE;
            HRESULT status = ctx->GetData(pv_done.Get(), &done, sizeof(done), D3D11_ASYNC_GETDATA_DONOTFLUSH);
            if (status == S_FALSE) return false; // drop this preview tick, not a capture frame
            hr_check(status, "preview completion status");
            if (!done) return false;
            if (!pv_discard) {
                const size_t row_bytes = size_t(pv_w) * 4;
                out.resize(row_bytes * pv_h);
                D3D11_MAPPED_SUBRESOURCE m{};
                HRESULT mapped = ctx->Map(pv_staging.Get(), 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, &m);
                if (mapped == DXGI_ERROR_WAS_STILL_DRAWING) return false;
                hr_check(mapped, "preview staging read");
                for (uint32_t y = 0; y < pv_h; ++y)
                    std::memcpy(out.data()+y*row_bytes, static_cast<const uint8_t*>(m.pData)+size_t(y)*m.RowPitch,row_bytes);
                ctx->Unmap(pv_staging.Get(),0);
                out_w=pv_w; out_h=pv_h; have_output=true;
            }
            pv_pending=false; pv_discard=false;
        }
        D3D11_VIEWPORT vp_rect{ 0, 0, float(pv_w), float(pv_h), 0.0f, 1.0f };
        ctx->RSSetViewports(1, &vp_rect);
        ctx->RSSetState(rast.Get());
        ctx->IASetInputLayout(nullptr);
        ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx->VSSetShader(vs_fs.Get(), nullptr, 0);
        ctx->PSSetShader(ps_rgba_copy.Get(), nullptr, 0);
        ctx->PSSetSamplers(0, 1, sampler.GetAddressOf());
        ID3D11ShaderResourceView* sr = srv_canvas.Get();
        ctx->PSSetShaderResources(0, 1, &sr);
        const float bf[4] = { 0, 0, 0, 0 };
        ctx->OMSetBlendState(blend_opaque.Get(), bf, 0xFFFFFFFF);
        ID3D11RenderTargetView* target = pv_rtv.Get();
        ctx->OMSetRenderTargets(1, &target, nullptr);
        ctx->Draw(3, 0);
        ID3D11ShaderResourceView* null_sr = nullptr;
        ctx->PSSetShaderResources(0, 1, &null_sr);
        ID3D11RenderTargetView* null_rtv = nullptr;
        ctx->OMSetRenderTargets(1, &null_rtv, nullptr);

        ctx->CopyResource(pv_staging.Get(),pv_tex.Get());
        ctx->End(pv_done.Get());
        // No Present or encoding in standalone preview. Submit once per new
        // copy, not while waiting. The preview copy follows encoder submission, so submit it in both modes.
        if (submit_preview_only) ctx->Flush();
        pv_pending=true;
        return have_output;
    }
    // Converts program canvas BGRA -> encoder NV12 VideoProcessorOutputView on GPU.
    void blit_to_nv12(ID3D11VideoProcessorOutputView* nv12_view) {
        D3D11_VIDEO_PROCESSOR_STREAM stream{};
        stream.Enable = TRUE;
        stream.pInputSurface = vp_in.Get();
        hr_check(gpu.vc->VideoProcessorBlt(vp.Get(), nv12_view, 0, 1, &stream), "VideoProcessorBlt");
    }
};

} // namespace rc
