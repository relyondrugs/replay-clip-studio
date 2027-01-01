#pragma once
#include "encoder_mux.hpp"
#include "sources.hpp"

namespace rc {

// Keeps the things that lie over the game apart from it, so the Editor can move or remove
// them after the clip was made. The clip itself stays an ordinary video with everything in
// it. Beside it goes a second video of the same size. For every camera, text and so on it
// holds three small pictures: the thing itself, how much it covers, and what was behind it.
// A list says where they are, and where they were in the clip.
struct PartLayer {
    std::string id, kind, name;
    int box[4]{};   // x, y, w, h in the clip; the edge around the thing is part of it
    int pic[4]{};   // the same without the edge, for a thing that covers everything in there
    bool solid = false;
    int look[4]{}, cover[4]{}, back[4]{}; // places in the second video
    bool same(const PartLayer& o) const {
        return id == o.id && solid == o.solid && !std::memcmp(box, o.box, sizeof(box)) && !std::memcmp(pic, o.pic, sizeof(pic));
    }
};
struct PartLayout {
    int64_t at = 0;
    std::vector<PartLayer> layers;
};

inline std::filesystem::path parts_path(const std::string& clip) {
    const std::filesystem::path p(utf8_to_wide(clip));
    return p.parent_path() / L".replay-parts" / (p.filename().wstring() + L".parts");
}

class PartsMaker {
    static constexpr int kEdge = 6, kGap = 16;
    static constexpr size_t kMost = 8, kLayouts = 400;
    GpuDevice& gpu;
    ProgramRenderer ren;
    ComPtr<ID3D11PixelShader> ps_cover, ps_plain;
    ComPtr<ID3D11RasterizerState> inside;
    std::unique_ptr<VideoEncoder> enc;
    ReplayRing ring;
    DirectRecorder rec;
    bool rec_want = false, rec_led = false;
    std::vector<VideoPacket> early; // until the recording itself has begun
    std::mutex mu;
    std::vector<PartLayout> layouts; // guarded by mu
    int64_t changed_at = 0;
    bool full = false;

    struct Found { PartLayer part; const LayerPlan* plan; const LayerTex* tex; LayerRectCb cb; };

    static bool stays(const LayerPlan& l) {
        return l.kind == "game" || l.kind == "window" || l.kind == "display" || l.blend != 0;
    }
    static void bounds(const LayerRectCb& cb, const float r[4], double out[4]) {
        out[0] = out[1] = 1e9; out[2] = out[3] = -1e9;
        for (int i = 0; i < 4; ++i) {
            const double dx = double(r[i & 1 ? 2 : 0]) - cb.turn[2], dy = double(r[i & 2 ? 3 : 1]) - cb.turn[3];
            const double x = cb.turn[2] + dx * cb.turn[0] - dy * cb.turn[1], y = cb.turn[3] + dx * cb.turn[1] + dy * cb.turn[0];
            out[0] = std::min(out[0], x); out[1] = std::min(out[1], y);
            out[2] = std::max(out[2], x); out[3] = std::max(out[3], y);
        }
    }
    // Everything above the last game, window or screen can be moved.
    std::vector<Found> find(const std::vector<LayerPlan>& layers, const std::function<const LayerTex*(const LayerPlan&)>& picture, size_t& first) {
        std::vector<Found> out;
        first = 0;
        for (size_t i = 0; i < layers.size(); ++i) if (layers[i].visible && stays(layers[i])) first = i + 1;
        bool lowest = first == 0;
        for (size_t i = first; i < layers.size(); ++i) {
            const auto& l = layers[i];
            if (!l.visible || l.opacity <= 0.001f) continue;
            const LayerTex* t = picture(l);
            if (!t || !t->srv || !t->width || !t->height) continue;
            Found f{ {}, &l, t, {} };
            if (!compute_layer_draw(l, ren.W, ren.H, t->width, t->height, f.cb)) continue;
            f.cb.params[1] = t->premultiplied ? 1.0f : 0.0f;
            f.cb.params[2] = t->flip_y ? 1.0f : 0.0f;
            f.cb.params[3] = t->force_opaque ? 1.0f : 0.0f;
            // A picture behind everything is the background, not something lying on it.
            const bool covers = f.cb.dest[0] <= 1 && f.cb.dest[1] <= 1 && f.cb.dest[2] >= float(ren.W) - 1 && f.cb.dest[3] >= float(ren.H) - 1;
            if (lowest && covers && l.kind != "text" && l.kind != "pad") { lowest = false; first = i + 1; continue; }
            lowest = false;
            double b[4];
            if (l.kind == "text") { // letters change; the room for them does not
                const double w = ren.W * l.scale / 100.0, h = ren.H * (l.scale_y > 0 ? l.scale_y : std::max(14.0, std::round(l.scale * 0.48))) / 100.0;
                const float r[4] = { float(f.cb.turn[2] - w / 2), float(f.cb.turn[3] - h / 2), float(f.cb.turn[2] + w / 2), float(f.cb.turn[3] + h / 2) };
                bounds(f.cb, r, b);
            } else bounds(f.cb, f.cb.dest, b);
            auto& p = f.part;
            p.id = l.id; p.kind = l.kind; p.name = l.name;
            p.solid = (t->force_opaque || l.kind == "camera") && l.rotation == 0.0f && l.opacity >= 0.999f;
            // The pixels whose middle is covered, as the graphics card decides it.
            const int x0 = int(std::ceil(b[0] - 0.5)), y0 = int(std::ceil(b[1] - 0.5)), x1 = int(std::ceil(b[2] - 0.5)), y1 = int(std::ceil(b[3] - 0.5));
            if (x1 - x0 < 4 || y1 - y0 < 4) continue;
            p.pic[0] = x0; p.pic[1] = y0; p.pic[2] = x1 - x0; p.pic[3] = y1 - y0;
            // Even places, so that the pictures go back without touching their neighbours.
            p.box[0] = (x0 - kEdge) & ~1; p.box[1] = (y0 - kEdge) & ~1;
            p.box[2] = ((x1 + kEdge + 1) & ~1) - p.box[0]; p.box[3] = ((y1 + kEdge + 1) & ~1) - p.box[1];
            if (out.size() < kMost) out.push_back(std::move(f));
        }
        return out;
    }
    // Shelves of pictures; everything gets smaller together until it fits.
    bool pack(std::vector<PartLayer>& all) const {
        struct Put { int w, h; int* to; };
        for (double k = 1.0; k > 0.1; k *= 0.94) {
            std::vector<Put> put;
            for (auto& p : all) {
                const int w = std::max(4, int(std::lround(p.box[2] * k / 2)) * 2), h = std::max(4, int(std::lround(p.box[3] * k / 2)) * 2);
                put.push_back({ w, h, p.look }); put.push_back({ w, h, p.back });
                if (!p.solid) put.push_back({ w, h, p.cover });
            }
            std::stable_sort(put.begin(), put.end(), [](const Put& a, const Put& b) { return a.h > b.h; });
            const auto next = [](int n) { return (n + kGap + 15) & ~15; };
            int x = 0, y = 0, shelf = 0; bool ok = true;
            for (const auto& p : put) {
                if (x && x + p.w > int(ren.W)) { x = 0; y += next(shelf); shelf = 0; }
                if (x + p.w > int(ren.W) || y + p.h > int(ren.H)) { ok = false; break; }
                p.to[0] = x; p.to[1] = y; p.to[2] = p.w; p.to[3] = p.h;
                x += next(p.w); shelf = std::max(shelf, p.h);
            }
            if (ok) return true;
        }
        return false;
    }
    void aim(const PartLayer& p, const int at[4]) {
        const float sx = float(at[2]) / float(p.box[2]), sy = float(at[3]) / float(p.box[3]);
        const D3D11_VIEWPORT vp{ at[0] - p.box[0] * sx, at[1] - p.box[1] * sy, ren.W * sx, ren.H * sy, 0, 1 };
        const D3D11_RECT in{ at[0], at[1], at[0] + at[2], at[1] + at[3] };
        gpu.ctx->RSSetViewports(1, &vp);
        gpu.ctx->RSSetScissorRects(1, &in);
    }
    void draw(const std::vector<Found>& found, const std::vector<PartLayer>& placed) {
        auto* ctx = gpu.ctx.Get();
        const float black[4]{ 0, 0, 0, 1 }, bf[4]{};
        ID3D11RenderTargetView* to = ren.rtv_canvas.Get();
        ctx->ClearRenderTargetView(to, black);
        if (placed.empty()) return;
        ctx->RSSetState(inside.Get());
        ctx->IASetInputLayout(nullptr);
        ctx->OMSetRenderTargets(1, &to, nullptr);
        ctx->PSSetConstantBuffers(0, 1, ren.cb.GetAddressOf());
        ctx->VSSetConstantBuffers(0, 1, ren.cb.GetAddressOf());
        for (size_t i = 0; i < placed.size(); ++i) {
            const auto& f = found[i];
            const auto& p = placed[i];
            ctx->UpdateSubresource(ren.cb.Get(), 0, nullptr, &f.cb, 0, 0);
            ctx->OMSetBlendState(ren.blend_premul.Get(), bf, 0xFFFFFFFF);
            ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx->VSSetShader(ren.vs_layer.Get(), nullptr, 0);
            ctx->PSSetShaderResources(0, 1, f.tex->srv.GetAddressOf());
            ctx->PSSetSamplers(0, 1, f.plan->sharp ? ren.sampler_sharp.GetAddressOf() : ren.sampler.GetAddressOf());
            ctx->PSSetShader(ren.ps_layer.Get(), nullptr, 0);
            aim(p, p.look); ctx->Draw(4, 0);
            if (!p.solid) { ctx->PSSetShader(ps_cover.Get(), nullptr, 0); aim(p, p.cover); ctx->Draw(4, 0); }
            ctx->OMSetBlendState(ren.blend_opaque.Get(), bf, 0xFFFFFFFF);
            ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx->VSSetShader(ren.vs_fs.Get(), nullptr, 0);
            ctx->PSSetShader(ps_plain.Get(), nullptr, 0);
            ctx->PSSetSamplers(0, 1, ren.sampler.GetAddressOf());
            ctx->PSSetShaderResources(0, 1, ren.srv_curr.GetAddressOf());
            aim(p, p.back); ctx->Draw(3, 0);
        }
        ID3D11ShaderResourceView* no = nullptr;
        ctx->PSSetShaderResources(0, 1, &no);
        ID3D11RenderTargetView* none = nullptr;
        ctx->OMSetRenderTargets(1, &none, nullptr);
    }
    // The places for this picture. A new list begins when something changed; while it keeps
    // changing, such as during a drag in Capture, nothing can be moved for that moment.
    std::vector<PartLayer> settle(const std::vector<Found>& found, int64_t at, int64_t keep_from) {
        std::lock_guard<std::mutex> lk(mu);
        const auto same = [&] {
            const auto& l = layouts.back().layers;
            return l.size() == found.size() && std::equal(l.begin(), l.end(), found.begin(), [](const PartLayer& a, const Found& b) { return a.same(b.part); });
        };
        if (!layouts.empty() && same()) return layouts.back().layers;
        PartLayout next{ at, {} };
        const bool calm = !changed_at || at - changed_at > 2500000;
        if (calm && !full) {
            for (const auto& f : found) next.layers.push_back(f.part);
            if (!pack(next.layers)) next.layers.clear();
            changed_at = at;
        }
        size_t old = 0;
        while (old + 1 < layouts.size() && layouts[old + 1].at < keep_from) ++old;
        layouts.erase(layouts.begin(), layouts.begin() + old);
        full = layouts.size() >= kLayouts;
        if (layouts.empty() || !(next.layers.empty() && layouts.back().layers.empty())) layouts.push_back(next);
        return next.layers;
    }
    static void list(std::ostringstream& o, const char* name, const int v[4]) {
        o << ",\"" << name << "\":[" << v[0] << ',' << v[1] << ',' << v[2] << ',' << v[3] << ']';
    }
    std::string describe(const std::string& clip, int64_t from, int64_t to, int64_t own) {
        std::error_code ec;
        std::ostringstream o;
        o << "{\"v\":1,\"clip\":" << std::filesystem::file_size(std::filesystem::path(utf8_to_wide(clip)), ec)
          << ",\"w\":" << ren.W << ",\"h\":" << ren.H << ",\"offsetUs\":" << (own - from) / 10 << ",\"layouts\":[";
        std::lock_guard<std::mutex> lk(mu);
        bool any = false;
        for (size_t i = 0; i < layouts.size(); ++i) {
            if (layouts[i].at >= to || (i + 1 < layouts.size() && layouts[i + 1].at <= from)) continue;
            o << (any ? "," : "") << "{\"atUs\":" << std::max<int64_t>(0, layouts[i].at - from) / 10 << ",\"layers\":[";
            any = true;
            bool more = false;
            for (const auto& p : layouts[i].layers) {
                o << (more ? "," : "") << "{\"id\":" << json_escape(p.id) << ",\"kind\":" << json_escape(p.kind) << ",\"name\":" << json_escape(p.name);
                more = true;
                list(o, "box", p.box); list(o, "pic", p.pic); list(o, "look", p.look); list(o, "back", p.back);
                if (!p.solid) list(o, "cover", p.cover);
                o << '}';
            }
            o << "]}";
        }
        o << "]}";
        return o.str();
    }
    bool anything(int64_t from, int64_t to) {
        std::lock_guard<std::mutex> lk(mu);
        for (size_t i = 0; i < layouts.size(); ++i)
            if (layouts[i].at < to && (i + 1 == layouts.size() || layouts[i + 1].at > from) && !layouts[i].layers.empty()) return true;
        return false;
    }
    static void append_list(const std::string& path, const std::string& json) {
        std::ofstream f(std::filesystem::path(utf8_to_wide(path)), std::ios::binary | std::ios::app);
        f.exceptions(std::ios::badbit | std::ios::failbit);
        const UINT32 n = UINT32(json.size()), size = _byteswap_ulong(n + 20);
        f.write(reinterpret_cast<const char*>(&size), 4).write("free", 4).write(json.data(), n)
            .write(reinterpret_cast<const char*>(&n), 4).write("RCSPART1", 8);
    }
    static std::string folder(const std::string& clip) {
        const auto d = parts_path(clip).parent_path();
        std::filesystem::create_directories(d);
        SetFileAttributesW(d.c_str(), FILE_ATTRIBUTE_HIDDEN);
        return wide_to_utf8(d.wstring());
    }
    void finish(const std::string& made, const SaveResult& clip, int64_t own) {
        append_list(made, describe(clip.path, clip.start_qpc, clip.end_qpc, own));
        if (!MoveFileExW(utf8_to_wide(made).c_str(), parts_path(clip.path).c_str(), MOVEFILE_REPLACE_EXISTING))
            throw std::runtime_error("The separate sources could not be kept with the clip.");
    }

public:
    PartsMaker(GpuDevice& g, uint32_t w, uint32_t h, const EncodeProfile& prof, const std::string& encoder)
        : gpu(g), ren(g, w, h, prof.fps)
    {
        auto c = ProgramRenderer::compile("ps_cover", "ps_5_0");
        hr_check(g.dev->CreatePixelShader(c->GetBufferPointer(), c->GetBufferSize(), nullptr, &ps_cover), "cover shader");
        auto s = ProgramRenderer::compile("ps_plain", "ps_5_0");
        hr_check(g.dev->CreatePixelShader(s->GetBufferPointer(), s->GetBufferSize(), nullptr, &ps_plain), "plain shader");
        D3D11_RASTERIZER_DESC rd{};
        rd.FillMode = D3D11_FILL_SOLID; rd.CullMode = D3D11_CULL_NONE; rd.DepthClipEnable = TRUE; rd.ScissorEnable = TRUE;
        hr_check(g.dev->CreateRasterizerState(&rd, &inside), "scissor state");
        enc = std::make_unique<VideoEncoder>(g, ren, w, h, prof.fps, rate(prof), encoder);
        restart(prof, prof.replay_ms, prof.on_drive);
    }
    static uint32_t rate(const EncodeProfile& p) { return std::max<uint32_t>(4, p.bitrate_mbps * 6 / 10); }
    void restart(const EncodeProfile& p, uint32_t ms, bool on_drive) { ring.restart(ms, rate(p), false, on_drive); }
    void clear() { ring.clear(); }

    // After the clip's own picture was handed over, with the same time and the same pictures.
    void picture(const std::vector<LayerPlan>& layers, bool fading, const std::function<const LayerTex*(const LayerPlan&)>& tex, VideoEncoder& main,
                 int64_t at, int64_t dur, int64_t keep_from) {
        std::vector<Found> found;
        size_t first = 0;
        if (!fading) found = find(layers, tex, first);
        auto placed = settle(found, at, keep_from);
        if (!placed.empty()) {
            const std::vector<LayerPlan> under(layers.begin(), layers.begin() + first);
            ren.draw_scene_to(ren.rtv_curr.Get(), under, tex);
        }
        draw(found, placed);
        enc->same_epoch(main.epoch());
        enc->submit_canvas(ren, at, dur);
    }
    void drain(bool replaying, DirectRecorder& main, const std::function<bool()>& lead) {
        enc->drain_events([&](VideoPacket&& p) {
            if (rec_want) record(p, main, lead);
            if (replaying) ring.push_video(std::move(p));
        });
        ring.set_video_type(enc->output_type());
    }
    void record(const VideoPacket& p, DirectRecorder& main, const std::function<bool()>& lead) {
        if (rec.is_recording()) { rec.push_video_deferred(p, enc->output_type(), nullptr); return; }
        const int64_t began = main.began();
        if (!began || lead()) {
            // The two encoders do not finish at the same moment; keep the last two seconds.
            if (!began) {
                if (p.is_idr) {
                    size_t keys = 0, cut = 0;
                    for (size_t i = early.size(); i-- > 0;) if (early[i].is_idr && ++keys == 2) { cut = i; break; }
                    early.erase(early.begin(), early.begin() + cut);
                }
                if (!early.empty() || p.is_idr) early.push_back(p);
                return;
            }
            early.clear();
            rec.push_video_deferred(p, enc->output_type(), nullptr, [&] { return ring.between(began, INT64_MAX); });
            return;
        }
        early.push_back(p);
        size_t start = early.size();
        for (size_t i = 0; i < early.size(); ++i)
            if (early[i].is_idr && (start == early.size() || early[i].qpc_100ns <= began + 50000)) start = i;
        if (start == early.size()) { early.clear(); return; }
        for (size_t i = start; i < early.size(); ++i) rec.push_video_deferred(early[i], enc->output_type(), nullptr);
        early.clear();
    }
    void start_recording(const std::string& dir) {
        early.clear();
        try { rec.request_start(folder(dir + "\\x")); rec_want = true; }
        catch (const std::exception&) { rec_want = false; }
    }
    void stop_recording(const SaveResult& clip) {
        if (!rec_want) return;
        rec_want = false; early.clear();
        if (!rec.is_recording()) { rec.abort(); return; }
        const int64_t own = rec.began();
        const auto r = rec.stop();
        if (!r.ok) return;
        if (!clip.ok || !anything(clip.start_qpc, clip.end_qpc)) { DeleteFileW(utf8_to_wide(r.path).c_str()); return; }
        finish(r.path, clip, own);
    }
    RingSnapshot snapshot(int64_t from, int64_t to) { return anything(from, to) ? ring.between(from, to) : RingSnapshot{}; }
    // On the saving thread, once the clip itself is there.
    void save(const RingSnapshot& snap, const SaveResult& clip) {
        if (snap.video.empty() || !clip.ok) return;
        folder(clip.path);
        const auto r = save_snapshot_mp4(snap, {}, wide_to_utf8(parts_path(clip.path).wstring()) + ".mp4");
        if (!r.ok) throw std::runtime_error(r.error);
        finish(r.path, clip, snap.start_qpc);
    }
    uint64_t encoded() const { return enc->encoded(); }
    uint64_t held_bytes() { uint64_t a, b; size_t u, c; double m; ring.stats(a, b, u, c, m); return u; }
};

} // namespace rc
