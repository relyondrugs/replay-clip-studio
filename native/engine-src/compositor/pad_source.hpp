#pragma once
#include "pad_model.hpp"
// Shows a game controller and lights up what is pressed. The program says what the
// controller does through PadShare; this only looks at it and draws when it changed.
namespace rc {

struct PadShare {
    std::atomic<uint64_t> keys;   // buttons in the low half, then both triggers, then flags
    std::atomic<uint64_t> sticks; // four signed values, up and right positive
    std::atomic<uint64_t> asked;  // goes up with every look, so nobody reads a controller in vain
};
inline std::atomic<PadShare*>& pad_share() { static std::atomic<PadShare*> p{nullptr}; return p; }

class PadSource : public SourceInstance {
    static constexpr uint64_t THERE = 1ull << 48, SONY = 1ull << 49;
    struct Seen {
        uint32_t keys = 0;
        int trig[2]{}, stick[4]{};
        bool sony = false;
        bool operator==(const Seen&) const = default;
        bool busy() const { return keys || trig[0] || trig[1] || stick[0] || stick[1] || stick[2] || stick[3]; }
    };
    struct Set {
        std::string text; uint32_t color = 0; bool box = false; uint32_t width = 0;
        bool operator==(const Set&) const = default;
    };

    uint32_t canvas_h;
    Set set;
    int kind_of = 0; // 0 as connected, 1 Xbox, 2 PlayStation
    bool hide = false;
    bool still = false; // for pictures of designs: nobody touches it
    Seen last;
    bool drawn = false;
    float shown = 1.0f;
    int64_t used_at = 0, frame_at = 0;
    PadLook look; PadModel model;
    LayerTex tex;

    Seen now() const {
        Seen s;
        uint64_t k = 0, t = 0;
        if (auto* p = still ? nullptr : pad_share().load(std::memory_order_acquire)) {
            p->asked.fetch_add(1, std::memory_order_relaxed);
            k = p->keys.load(std::memory_order_relaxed);
            t = p->sticks.load(std::memory_order_relaxed);
        }
        s.sony = kind_of == 2 || (kind_of == 0 && (k & SONY));
        if (!(k & THERE)) return s;
        s.keys = uint32_t(k);
        // Coarse steps: a resting hand does not draw the picture over and over.
        for (int i = 0; i < 2; ++i) s.trig[i] = (int((k >> (32 + 8 * i)) & 255) * 32 + 127) / 255;
        for (int i = 0; i < 2; ++i) {
            const float x = int16_t(t >> (32 * i)) / 32767.0f, y = int16_t(t >> (32 * i + 16)) / 32767.0f;
            if (x * x + y * y < 0.1f * 0.1f) continue;
            s.stick[i * 2] = int(std::lround(x * 32)); s.stick[i * 2 + 1] = int(std::lround(y * 32));
        }
        return s;
    }
    void adopt(const LayerPlan& l) {
        // As large as it is shown, so it is sharp and never bigger than needed.
        const float want = canvas_h * 16.0f / 9.0f * l.scale / 100.0f;
        Set n{ l.text, l.color_rgb, l.bg_box, std::clamp(uint32_t(std::ceil(want / 96.0f)) * 96u, 192u, 1440u) };
        if (n == set) return;
        set = std::move(n);
        auto has = [&](const char* word) { return (" " + set.text + " ").find(std::string(" ") + word + " ") != std::string::npos; };
        kind_of = has("xbox") ? 1 : has("playstation") ? 2 : 0;
        hide = has("hide");
        drawn = false;
        used_at = qpc_100ns();
        nat_w.store(set.width); nat_h.store(set.width * 2 / 3);
    }

public:
    PadSource(const LayerPlan& l, uint32_t ch, bool alone = false) : canvas_h(ch), still(alone) { id = l.id; kind = l.kind; adopt(l); }
    void update_plan(const LayerPlan& l) override { adopt(l); }
    // Drawing sets up the graphics card its own way, so it is done before the canvas is
    // begun and never in the middle of it.
    void prepare(GpuDevice& gpu) override {
        const int64_t t = qpc_100ns();
        const Seen s = now();
        if (s.busy()) used_at = t;
        const float to = hide && t - used_at > 50000000LL ? 0.0f : 1.0f;
        const float step = std::min(1.0f, float(t - frame_at) / 2500000.0f);
        const float a = to > shown ? std::min(to, shown + step) : std::max(to, shown - step);
        frame_at = t;
        PadPose p; p.keys = s.keys;
        for (int i = 0; i < 2; ++i) p.trig[i] = s.trig[i] / 32.0f;
        for (int i = 0; i < 4; ++i) p.stick[i] = s.stick[i] / 32.0f;
        if (drawn && s == last && a == shown && (a <= 0 || !model.moving(look, p, t))) return;
        try {
            if (!drawn || s.sony != last.sony) look = PadLook::read(set.text, set.color, set.box, s.sony);
            model.draw(gpu.dev.Get(), gpu.ctx.Get(), tex, set.width, set.width * 2 / 3, s.sony, look, p, a, still, t);
            last = s; drawn = true; shown = a;
            last_frame_qpc.store(uint64_t(t));
        } catch (const std::exception& e) { set_error(e.what()); lost.store(true); }
    }
    const LayerTex* poll_texture(GpuDevice&) override { return tex.srv ? &tex : nullptr; }
    void stop() override { tex = {}; }
    bool play() const { return now().sony; }
    int pick(float x, float y) const { return model.pick(look, x, y); }
};

} // namespace rc
