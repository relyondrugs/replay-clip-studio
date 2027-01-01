#pragma once
// A game controller in 3D. The models and who made them: ../pads/CREDITS.txt
namespace rc {

inline const char* const kPadHlsl = R"HLSL(
cbuffer Pad : register(b0) {
    row_major float3x4 bone[20];
    row_major float4x4 view;
    float4 color[12];
    float4 held[20];     // x: how far it is pressed, y: glow
    float4 pulse[8];     // where a press was, and its age
    float4 stick[2];     // center, then how far it is pushed; zw the way
    float4 lit;          // rgb, and opacity of everything
    float4 contrast;
    float4 paint;        // rgb, kind of pattern
    float4 fx;           // wave, glow, stick light, gloss
    float4 eye;
    float4 size;         // pixels, box behind
    float4 place[27];    // middle and half size of what a picture covers: every bone, then every slot
    float4 pic[7];       // zoom, x, y, turn
    float4 pic2[7];      // shape of the picture, 0 for none
    float4 finish[12];   // how rough (0 as the part is), how metallic, light of its own, size of its pattern
    float4 pattern[7];   // rgb, kind
    float4 press[12];    // the color it lights up in
    float4 one[20];      // a color for one piece only, and whether it has one
    float4 chosen[2];    // part, piece or -1, strength, how far everything else is dimmed
};
bool is_chosen(uint2 id, float4 c) { const uint s = id.x == 7 && c.x != 7 ? (id.y > 4 && id.y < 9 ? 4 : 2) : id.x == 11 ? 8 : id.x;
    if (s == 8 && c.z > 0 && (c.x == 2 || c.x == 6) && c.y < 0) return true; // the logo sits on that button
    return c.z > 0 && s == (uint)c.x && (c.y < 0 || id.y == (uint)c.y); }
Texture2D<float> shade : register(t0);
Texture2D pics[7] : register(t1);
SamplerState smooth_s : register(s0);
struct V { float4 pos : SV_Position; float3 n : NORMAL; float3 w : TEXCOORD0; float3 rest : TEXCOORD1;
    float2 uv : TEXCOORD2; float2 q : TEXCOORD4; nointerpolation float2 half_size : TEXCOORD5;
    nointerpolation uint2 id : TEXCOORD3; nointerpolation float3 c : COLOR0; };
V vs_pad(float4 p : POSITION, float4 n : NORMAL, float2 uv : TEXCOORD0, uint4 d : BLENDINDICES) {
    V o;
    const float3 rest = p.xyz * (32767.0 / 30000.0);
    const float3 w = mul(bone[d.y], float4(rest, 1));
    o.pos = mul(float4(w, 1), view);
    o.n = mul((float3x3)bone[d.y], n.xyz);
    o.w = w; o.rest = rest; o.uv = uv; o.id = d.xy; 
    const float3 whole = color[d.x].rgb;
    o.c = lerp(whole, one[d.y].rgb, one[d.y].a * (d.x > 1 && d.x < 6 ? 1.0 : 0.0));
    const float4 g = d.x == 2 || d.x == 3 || d.x == 5 ? place[d.y] : place[20 + min(d.x, 6)];
    o.q = (d.x == 5 ? float2(rest.x, rest.y - rest.z) : rest.xy) - g.xy; o.half_size = g.zw;
    return o;
}
float3 lin(float3 c) { return pow(abs(c), 2.2); }
float hash(float2 p) { return frac(sin(dot(p, float2(127.1, 311.7))) * 43758.5); }
float noise(float2 p) {
    float2 i = floor(p), f = frac(p); f = f * f * (3 - 2 * f);
    return lerp(lerp(hash(i), hash(i + float2(1, 0)), f.x), lerp(hash(i + float2(0, 1)), hash(i + 1), f.x), f.y);
}
float edge(float d) { float w = fwidth(d); return smoothstep(-w, w, d); }
float cover(float2 p, int k) {
    if (k == 1) { return edge(0.22 - abs(frac((p.x + p.y * 0.6) * 2.6) - 0.5)); }                    // stripes
    if (k == 2) { float n = noise(p * 4.5) * 0.65 + noise(p * 10 + 7) * 0.35; return edge(n - 0.52); } // camo
    if (k == 3) { float2 q = p * 17; float2 c = frac(q) - 0.5; bool odd = frac((floor(q.x) + floor(q.y)) * 0.5) > 0.25;
        return (odd ? 0.75 : 0.25) * (1 - abs(odd ? c.x : c.y) * 1.5); }                              // carbon
    if (k == 4) { return smoothstep(-0.45, 0.5, p.y * 0.9 + p.x * 0.35); }                          // fade
    if (k == 5) { float n = 0; for (int i = 0; i < 3; ++i) { float s = 4 + i * 5; float2 g = floor(p * s), f = frac(p * s) - 0.5;
        float r = hash(g + i * 17); n = max(n, edge(0.42 * r * r - length(f - (float2(hash(g + 3), hash(g + 9)) - 0.5) * 0.3) )); } return n; } // splash
    if (k == 6) { float2 q = p * 9; q.x += frac(floor(q.y) * 0.5); return edge(0.27 - length(frac(q) - 0.5)); } // dots
    if (k == 7) { float2 q = p * 7; float2 r = float2(1, 1.732), h = r * 0.5;
        float2 a = q - r * floor(q / r) - h, b = (q - h) - r * floor((q - h) / r) - h; float2 g = dot(a, a) < dot(b, b) ? a : b;
        g = abs(g); return edge(max(dot(g, float2(0.5, 0.866)), g.x) - 0.44); }                       // hexagons
    if (k == 8) { float n = noise(p * float2(3, 3) + noise(p * 2.5) * 2.2); return edge(0.035 - abs(n - 0.5)); } // marble
    return 0;
}
// A studio: a large soft light above, a tall one at each side, dark below.
float panel(float3 d, float3 way, float2 half_size, float soft) {
    way = normalize(way);
    const float3 right = normalize(cross(float3(0, 1, 0.001), way)), up = cross(way, right);
    const float t = dot(d, way);
    const float2 p = float2(dot(d, right), dot(d, up)) / max(t, 0.05);
    const float2 e = smoothstep(half_size + soft, half_size - soft, abs(p));
    return t > 0 ? e.x * e.y : 0;
}
float3 studio(float3 d, float rough) {
    const float s = 0.05 + rough * 0.95;
    float3 c = lerp(float3(0.035, 0.037, 0.043), float3(0.30, 0.31, 0.34), smoothstep(-0.7, 1.0, d.y));
    c += float3(3.0, 2.95, 2.85) * panel(d, float3(-0.15, 0.80, 0.55), float2(0.95, 0.24), s);
    c += float3(1.25, 1.35, 1.55) * panel(d, float3(-1.0, 0.18, 0.28), float2(0.20, 0.9), s);
    c += float3(1.05, 1.0, 0.95) * panel(d, float3(1.0, 0.25, 0.22), float2(0.16, 0.9), s);
    return c;
}
float4 picture(uint k, float2 uv, float2 dx, float2 dy) {
    [branch] switch (k) {
        case 0: return pics[0].SampleGrad(smooth_s, uv, dx, dy);
        case 1: return pics[1].SampleGrad(smooth_s, uv, dx, dy);
        case 2: return pics[2].SampleGrad(smooth_s, uv, dx, dy);
        case 3: return pics[3].SampleGrad(smooth_s, uv, dx, dy);
        case 4: return pics[4].SampleGrad(smooth_s, uv, dx, dy);
        case 5: return pics[5].SampleGrad(smooth_s, uv, dx, dy);
        default: return pics[6].SampleGrad(smooth_s, uv, dx, dy);
    }
}
float4 ps_pad(V i) : SV_Target {
    const uint slot = i.id.x, part = i.id.y;
    const bool mark = slot == 7 || slot == 8, flat_mark = mark || slot == 11;
    float3 base = i.c;
    [branch] if (slot < 7 && pattern[slot].w > 0) base = lerp(base, pattern[slot].rgb, cover((slot == 5 ? float2(i.rest.x, i.rest.y - i.rest.z) : i.rest.xy) / finish[slot].w, (int)pattern[slot].w));
    float shown = 0;
    if (slot < 7) {
        // The picture fills its part whatever its shape, like a phone's wallpaper.
        const float shape = max(pic2[slot].x, 0.01), tall = max(i.half_size.x / shape, i.half_size.y) * pic[slot].x;
        float2 q = i.q / max(tall, 0.001) - float2(pic[slot].y, -pic[slot].z);
        const float c = cos(pic[slot].w), s = sin(pic[slot].w);
        const float2 uv = float2(c * q.x - s * q.y, s * q.x + c * q.y) * float2(0.5 / shape, -0.5) + 0.5;
        const float2 dx = ddx(uv), dy = ddy(uv);
        const bool here = slot == 2 ? part > 0 && part < 5 : slot == 3 ? part > 0 : slot == 6 ? part != 17 : true;
        if (pic2[slot].x > 0 && here && all(uv > 0) && all(uv < 1)) {
            const float4 t = picture(slot, uv, dx, dy);
            base = base * (1 - t.a) + t.rgb; shown = t.a;
        }
    }
    base = lin(base);
    const float3 glow_c = lin(press[slot].rgb), wave_c = lin(lit.rgb);
    const float on = held[part].y;
    if (mark) base = lerp(base, lin(contrast.rgb), on);
    else if (slot != 10 && slot != 11 && part != 0) base = lerp(base, glow_c, on);

    const float3 v = normalize(eye.xyz - i.w);
    float3 n = normalize(i.n); if (dot(n, v) < 0) n = normalize(n - 2 * dot(n, v) * v);
    // 0 shell, 1 grips, 2 buttons, 3 sticks, 4 d-pad, 5 triggers, 6 middle ...
    static const float rough_of[12] = { 0.46, 0.56, 0.24, 0.66, 0.30, 0.38, 0.34, 0.3, 0.3, 0.3, 0.9, 0.3 };
    float rough = rough_of[slot];
    if (finish[slot].x > 0) rough = finish[slot].x;
    const float metal = finish[slot].y;
    const float3 nx = ddx(n), ny = ddy(n);
    rough = sqrt(saturate(rough * rough + min(0.5 * (dot(nx, nx) + dot(ny, ny)), 0.12)));
    const float ao = flat_mark ? 1 : shade.Sample(smooth_s, i.uv);
    const float deep = lerp(ao * ao, ao, 0.45);

    // Light that is spread...
    const float3 key = normalize(float3(-0.25, 0.80, 0.62)), side = normalize(float3(-1, 0.2, 0.5)), other = normalize(float3(1, 0.2, 0.45));
    float3 light = lerp(float3(0.10, 0.105, 0.12), float3(0.36, 0.37, 0.40), n.y * 0.5 + 0.5) + 0.16 * saturate(n.z);
    light += float3(0.78, 0.765, 0.74) * saturate(dot(n, key) * 0.85 + 0.15);
    light += float3(0.13, 0.145, 0.17) * saturate(dot(n, side)) + float3(0.11, 0.105, 0.10) * saturate(dot(n, other));
    float3 c = base * light * deep * (1 - metal * 0.9);
    // ... and light that is mirrored. Fitted for plastic.
    const float nv = saturate(dot(n, v));
    const float4 k = rough * float4(-1, -0.0275, -0.572, 0.022) + float4(1, 0.0425, 1.04, -0.04);
    const float a = min(k.x * k.x, exp2(-9.28 * nv)) * k.x + k.y;
    const float3 mirror = lerp(0.04, base * 0.9 + 0.1, metal) * (-1.04 * a + k.z) + (1.04 * a + k.w);
    const float open = saturate(pow(nv + ao, exp2(-16 * rough - 1)) - 1 + ao);
    c += studio(reflect(-v, n), rough * rough) * mirror * open * (1 + metal * 0.5) * (flat_mark ? 0.4 : 1);
    // The fine grain of matte plastic, only where it can be seen.
    if (slot < 2 && finish[slot].x == 0) { const float2 g = i.rest.xy * 330; c *= 1 + (noise(g) - 0.5) * 0.07 * saturate(1.3 - fwidth(g.x)); }

    // Light of its own.
    c = lerp(c, base * (0.75 + 0.35 * nv) + c * 0.2, finish[slot].z);
    if (slot == 6) c = lerp(c, base * 0.95 + c * 0.25, shown * 0.7); // the touchpad is a small screen
    if (mark) c = lerp(c, lin(contrast.rgb), on * 0.6);
    else if (part != 0 && slot != 10 && slot != 11) c = lerp(c, glow_c * (0.70 + 0.35 * nv) + c * 0.15, on * 0.75);
    if (slot == 9) c = lerp(c, lin(color[9].rgb) * 1.1, 0.8);
    if (slot == 11) c = lerp(c, lin(color[11].rgb), 0.6);
    if (slot < 7 || slot == 10) {
        float shine = 0;
        [loop] for (int k = 0; k < 8; ++k) if (pulse[k].w < 1) {
            const float a = pulse[k].w, d = distance(i.rest, pulse[k].xyz), at = a * 1.25;
            shine += fx.x * exp(-pow((d - at) * 14, 2)) * (1 - a) * (1 - a) * 0.7;
        }
        for (int s = 0; s < 2; ++s) {
            const float2 q = i.rest.xy - stick[s].xy; const float far = length(stick[s].zw), d = length(q);
            if (far > 0.05) shine += fx.z * far * 1.3 * exp(-pow((d - 0.19) * 13, 2)) * pow(saturate(dot(q / max(d, 1e-4), stick[s].zw / far)), 3);
        }
        c += wave_c * shine;
    }
    // In the editor: the chosen part stays as it is while the others step back.
    if (chosen[0].w > 0 && !is_chosen(i.id, chosen[0])) c = lerp(c, dot(c, float3(0.3, 0.6, 0.1)) * 0.4, chosen[0].w);
    // Bright places roll off instead of clipping.
    c = c < 0.7 ? c : 0.7 + 0.3 * (1 - exp(-(c - 0.7) / 0.3));
    c = pow(saturate(c), 1 / 2.2) + (hash(i.pos.xy) - 0.5) / 255;
    return float4(saturate(c) * lit.w, lit.w);
}
// The line around a chosen part: once to mark where it is, then a little larger beside that.
struct O { float4 pos : SV_Position; nointerpolation uint2 id : TEXCOORD0; };
O vs_mark(float4 p : POSITION, float4 n : NORMAL, float2 uv : TEXCOORD0, uint4 d : BLENDINDICES) { // the same points as vs_pad, in the same order
    O o; o.pos = mul(float4(mul(bone[d.y], float4(p.xyz * (32767.0 / 30000.0), 1)), 1), view); o.pos.z -= 0.0004 * o.pos.w; o.id = d.xy;
    if (!is_chosen(d.xy, chosen[(uint)eye.w])) o.pos = float4(0, 0, -1, 1);
    return o;
}
O vs_line(float4 p : POSITION, float4 n : NORMAL, float2 uv : TEXCOORD0, uint4 d : BLENDINDICES) {
    O o = vs_mark(p, n, uv, d);
    const float3 m = mul((float3x3)bone[d.y], n.xyz);
    const float l = length(m.xy);
    if (l > 0.02) o.pos.xy += m.xy / l * size.w * 2 / size.xy * o.pos.w;
    o.pos.z -= 0.006 * o.pos.w;
    return o;
}
void ps_mark(O i) {}
float4 ps_line(O i) : SV_Target { const float a = chosen[(uint)eye.w].z; return float4(a, a, a, a); }
float4 vs_box(uint i : SV_VertexID) : SV_Position { return float4((i & 1) * 4.0 - 1, (i >> 1) * -4.0 + 1, 0.999, 1); }
float4 ps_box(float4 p : SV_Position) : SV_Target {
    const float r = size.y * 0.06; const float2 q = abs(p.xy - size.xy * 0.5) - size.xy * 0.5 + r;
    const float a = saturate(0.5 - (length(max(q, 0)) + min(max(q.x, q.y), 0) - r)) * size.z * lit.w;
    return float4(0, 0, 0, a);
}
// A soft halo over and around what is pressed.
struct H { float4 pos : SV_Position; float2 q : TEXCOORD0; nointerpolation float a : TEXCOORD1; nointerpolation float3 c : COLOR0; };
H vs_halo(uint v : SV_VertexID, uint n : SV_InstanceID) {
    H o; const float2 q = float2(v & 1, v >> 1) * 2 - 1; const uint b = n + 1;
    o.a = held[b].y * fx.y; o.q = q; o.c = press[b > 8 && b < 13 ? 5 : b > 4 && b < 9 ? 4 : b == 13 || b == 14 ? 3 : 2].rgb;
    const float4 m = mul(float4(mul(bone[0], float4(held[b].z, held[b].w, 0.34, 1)), 1), view);
    o.pos = o.a > 0.01 ? float4(m.xy + q * float2(0.155, 0.155 * size.x / size.y) * m.w, 0.0 * m.w, m.w) : float4(0, 0, 0, 0);
    return o;
}
float4 ps_halo(H i) : SV_Target {
    const float d = length(i.q); const float a = pow(saturate(1 - d), 2.2) * i.a * 0.75 * lit.w;
    return float4(i.c * a, a * 0.35);
}
)HLSL";

/// How a controller looks; read from the words of its layer.
struct PadLook {
    static constexpr int SLOTS = 12;
    uint32_t color[SLOTS]{};
    uint32_t lit = 0xFF5A26;
    struct Finish { float rough = 0, metal = 0, neon = 0, size = 1; int pattern = 0; uint32_t paint = 0xFF5A26; } finish[SLOTS];
    uint32_t press[SLOTS]{}, one[20]{}; bool has_one[20]{};
    float chosen[2][4]{}, zoom = 1, at_x = 0, at_y = 0; // only for the editor
    bool gloss = false, wave = false, glow = false, trail = false, box = false;
    float tilt = 18, turn = 0;
    static constexpr int PICS = 7; // the parts that can have a picture of their own
    struct Pic { std::string path; float zoom = 1, x = 0, y = 0, turn = 0; } pic[PICS];

    static uint32_t hex(const std::string& s, uint32_t other) {
        if (s.size() != 7 || s[0] != '#') return other;
        char* end = nullptr; const unsigned long v = std::strtoul(s.c_str() + 1, &end, 16);
        return *end ? other : uint32_t(v);
    }
    static float number(const std::string& s, float lo, float hi, float other) {
        char* end = nullptr; const float v = std::strtof(s.c_str(), &end);
        return end == s.c_str() || !std::isfinite(v) ? other : std::clamp(v, lo, hi);
    }
    static std::string plain(const std::string& s) { // %20 and the like
        std::string o;
        for (size_t i = 0; i < s.size(); ++i) {
            if (s[i] == '%' && i + 2 < s.size()) { o += char(std::strtoul(s.substr(i + 1, 2).c_str(), nullptr, 16)); i += 2; }
            else o += s[i];
        }
        return o;
    }
    static PadLook read(const std::string& text, uint32_t lit, bool box, bool sony) {
        static const char* const names[SLOTS] = { "shell", "lower", "buttons", "sticks", "dpad", "triggers", "middle", "symbols", "logo", "light", "", "" };
        static const char* const kinds[] = { "", "stripes", "camo", "carbon", "fade", "splash", "dots", "hexagons", "marble" };
        const uint32_t xb[SLOTS] = { 0x26282D, 0x1B1C20, 0x3A3D45, 0x17181B, 0x3A3D45, 0x1F2125, 0x1F2125, 0xF4F2EE, 0xF4F2EE, 0xFF5A26, 0x08090A, 0xFF5A26 };
        const uint32_t ps[SLOTS] = { 0xE9EAEE, 0x17181B, 0xDFE1E7, 0x1B1C20, 0xDFE1E7, 0x1D1E22, 0x1F2125, 0x5A5F6B, 0xF4F2EE, 0xFF5A26, 0x08090A, 0xFF5A26 };
        PadLook p; p.lit = lit; p.box = box;
        std::copy_n(sony ? ps : xb, SLOTS, p.color);
        std::fill_n(p.press, SLOTS, lit);
        static const char* const pieces[20] = { "", "a", "b", "x", "y", "up", "down", "left", "right", "lb", "rb", "lt", "rt", "ls", "rs", "view", "menu", "", "", "" };
        auto split = [](const std::string& s) { std::vector<std::string> o; std::istringstream i(s); std::string t; while (std::getline(i, t, ',')) o.push_back(t); return o; };
        auto kind = [](const std::string& s) { for (int i = 1; i < int(std::size(kinds)); ++i) if (s == kinds[i]) return i; return 0; };
        std::string finishes[SLOTS];
        std::istringstream in(text); std::string w;
        while (in >> w) {
            const size_t eq = w.find('=');
            const std::string k = w.substr(0, eq), v = eq == std::string::npos ? "" : w.substr(eq + 1);
            if (eq == std::string::npos) {
                if (k == "gloss") p.gloss = true; else if (k == "wave") p.wave = true;
                else if (k == "glow") p.glow = true; else if (k == "trail") p.trail = true;
                continue;
            }
            for (int i = 0; i < 10; ++i) if (k == names[i]) p.color[i] = hex(v, p.color[i]);
            const size_t dash = k.find('-');
            int part = -1; // of words such as fin-shell
            if (dash != std::string::npos) for (int i = 0; i < 10; ++i) if (k.substr(dash + 1) == names[i]) part = i;
            if (k == "paint") p.finish[0].paint = hex(v, p.finish[0].paint);
            else if (k == "pattern") p.finish[0].pattern = kind(v);
            else if (k.rfind("one-", 0) == 0) { for (int i = 1; i < 17; ++i) if (k.substr(4) == pieces[i] && v.size() == 7) { p.one[i] = hex(v, p.one[i]); p.has_one[i] = true; } }
            else if (part >= 0 && k.rfind("fin-", 0) == 0) finishes[part] = v;
            else if (part >= 0 && k.rfind("neon-", 0) == 0) p.finish[part].neon = number(v, 0, 1, 0);
            else if (part >= 0 && k.rfind("lit-", 0) == 0) p.press[part] = hex(v, p.press[part]);
            else if (part >= 0 && k.rfind("pat-", 0) == 0) { const auto n = split(v); if (n.size() >= 2) {
                auto& f = p.finish[part]; f.pattern = kind(n[0]); f.paint = hex(n[1], f.paint); if (n.size() > 2) f.size = number(n[2], 0.25f, 4, 1); } }
            else if (k == "chosen" || k == "over") { const auto n = split(v); float* c = p.chosen[k == "over"]; for (size_t i = 0; i < n.size() && i < 4; ++i) c[i] = number(n[i], -1, 30, 0); }
            else if (k == "zoom") { const auto n = split(v); if (n.size() == 3) { p.zoom = number(n[0], 1, 8, 1); p.at_x = number(n[1], -1, 1, 0); p.at_y = number(n[2], -1, 1, 0); } }
            else if (k == "tilt") p.tilt = number(v, -20, 70, p.tilt);
            else if (k == "turn") p.turn = number(v, -60, 60, 0);
            else if (k.rfind("pic-", 0) == 0) { for (int i = 0; i < PICS; ++i) if (k.substr(4) == names[i]) p.pic[i].path = plain(v); }
            else if (k.rfind("fit-", 0) == 0) { for (int i = 0; i < PICS; ++i) if (k.substr(4) == names[i]) {
                float n[4] = { 1, 0, 0, 0 }; const char* q = v.c_str();
                for (float& f : n) { char* end = nullptr; f = std::strtof(q, &end); if (end == q) break; q = *end ? end + 1 : end; }
                auto ok = [](float f, float lo, float hi, float other) { return std::isfinite(f) ? std::clamp(f, lo, hi) : other; };
                p.pic[i].zoom = ok(n[0], 0.2f, 5, 1); p.pic[i].x = ok(n[1], -3, 3, 0); p.pic[i].y = ok(n[2], -3, 3, 0); p.pic[i].turn = ok(n[3], -180, 180, 0);
            } }
        }
        for (int i = 0; i < SLOTS; ++i) {
            auto& f = p.finish[i]; const std::string& s = finishes[i];
            if (s.empty() ? p.gloss && i != 3 && i != 10 : s == "glossy") f.rough = 0.10f;
            else if (s == "satin") f.rough = 0.30f;
            else if (s == "metal") { f.rough = 0.34f; f.metal = 1; }
            else if (s == "chrome") { f.rough = 0.08f; f.metal = 1; }
        }
        return p;
    }
};
/// What the controller does; sticks and triggers from 0 to 1.
struct PadPose { uint32_t keys = 0; float trig[2]{}, stick[4]{}; };

/// A picture on a part. A GIF plays: only the picture shown now is kept, the next one is
/// read when it is due.
class PadPicture {
    ComPtr<IWICImagingFactory> wic; ComPtr<IWICBitmapDecoder> dec;
    ComPtr<ID3D11Texture2D> tex;
    std::vector<uint8_t> px, back; // the whole GIF picture as put together so far
    UINT w = 0, h = 0, count = 1, at = 0, wait = 0, after = 0; RECT last{};
    int64_t due = 0;

    static UINT word(IWICMetadataQueryReader* q, const wchar_t* name, UINT other) {
        PROPVARIANT v; PropVariantInit(&v); UINT n = other;
        if (q && SUCCEEDED(q->GetMetadataByName(name, &v))) n = v.vt == VT_UI2 ? v.uiVal : v.vt == VT_UI1 ? v.bVal : other;
        PropVariantClear(&v); return n;
    }
    ComPtr<IWICFormatConverter> plain(IWICBitmapSource* f) {
        ComPtr<IWICFormatConverter> c; hr_check(wic->CreateFormatConverter(&c), "WIC converter");
        hr_check(c->Initialize(f, GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, nullptr, 0, WICBitmapPaletteTypeCustom), "WIC init");
        return c;
    }
    void compose() {
        if (after == 2) for (LONG y = last.top; y < last.bottom; ++y) memset(px.data() + (size_t(y) * w + last.left) * 4, 0, size_t(last.right - last.left) * 4);
        else if (after == 3 && back.size() == px.size()) px = back;
        ComPtr<IWICBitmapFrameDecode> f; hr_check(dec->GetFrame(at, &f), "GIF frame");
        ComPtr<IWICMetadataQueryReader> q; (void)f->GetMetadataQueryReader(&q);
        UINT fw = 0, fh = 0; hr_check(f->GetSize(&fw, &fh), "GIF size");
        const UINT l = std::min(w, word(q.Get(), L"/imgdesc/Left", 0)), t = std::min(h, word(q.Get(), L"/imgdesc/Top", 0));
        const UINT cs = word(q.Get(), L"/grctlext/Delay", 10); wait = cs < 2 ? 10 : cs;
        after = word(q.Get(), L"/grctlext/Disposal", 0);
        if (after == 3) back = px;
        std::vector<uint8_t> one(size_t(fw) * fh * 4);
        hr_check(plain(f.Get())->CopyPixels(nullptr, fw * 4, UINT(one.size()), one.data()), "GIF pixels");
        const UINT r = std::min(w, l + fw), b = std::min(h, t + fh);
        for (UINT y = t; y < b; ++y) {
            const auto* from = reinterpret_cast<const uint32_t*>(one.data()) + size_t(y - t) * fw;
            auto* to = reinterpret_cast<uint32_t*>(px.data()) + size_t(y) * w + l;
            for (UINT x = l; x < r; ++x, ++from, ++to) if (*from >> 24) *to = *from;
        }
        last = { LONG(l), LONG(t), LONG(r), LONG(b) };
    }
    void upload(ID3D11Device* dev, ID3D11DeviceContext* ctx, const uint8_t* p, UINT pw, UINT ph) {
        if (!tex) {
            D3D11_TEXTURE2D_DESC d{}; d.Width = pw; d.Height = ph; d.ArraySize = 1; d.Format = DXGI_FORMAT_B8G8R8A8_UNORM; d.SampleDesc.Count = 1;
            d.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET; d.MiscFlags = D3D11_RESOURCE_MISC_GENERATE_MIPS;
            hr_check(dev->CreateTexture2D(&d, nullptr, &tex), "picture"); hr_check(dev->CreateShaderResourceView(tex.Get(), nullptr, &srv), "picture view");
        }
        ctx->UpdateSubresource(tex.Get(), 0, nullptr, p, pw * 4, 0); ctx->GenerateMips(srv.Get());
    }
public:
    std::string path; float shape = 0; ComPtr<ID3D11ShaderResourceView> srv;
    bool plays(int64_t now) const { return count > 1 && srv && now >= due; }
    /// Shows another file, or the next picture of a GIF when it is due.
    void show(ID3D11Device* dev, ID3D11DeviceContext* ctx, const std::string& file, bool still, int64_t now) {
        try {
            if (file != path) {
                *this = PadPicture(); path = file;
                if (path.empty()) return;
                hr_check(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&wic)), "WIC");
                hr_check(wic->CreateDecoderFromFilename(utf8_to_wide(path).c_str(), nullptr, GENERIC_READ, WICDecodeMetadataCacheOnDemand, &dec), "WIC decode");
                GUID kind{}; UINT n = 1; (void)dec->GetContainerFormat(&kind); (void)dec->GetFrameCount(&n);
                if (kind == GUID_ContainerFormatGif) {
                    ComPtr<IWICMetadataQueryReader> q; (void)dec->GetMetadataQueryReader(&q);
                    w = word(q.Get(), L"/logscrdesc/Width", 0); h = word(q.Get(), L"/logscrdesc/Height", 0);
                    if (w && h && w <= 1920 && h <= 1920) {
                        px.assign(size_t(w) * h * 4, 0); count = still ? 1 : std::max(1u, n);
                        compose(); upload(dev, ctx, px.data(), w, h); shape = float(w) / h; due = now + int64_t(wait) * 100000;
                        if (count == 1) { px = {}; back = {}; dec.Reset(); }
                        return;
                    }
                }
                ComPtr<IWICBitmapFrameDecode> f; hr_check(dec->GetFrame(0, &f), "WIC frame");
                UINT pw = 0, ph = 0; hr_check(f->GetSize(&pw, &ph), "WIC size");
                if (!pw || !ph) return;
                const float k = std::min(1.0f, 1024.0f / std::max(pw, ph));
                const UINT tw = std::max(1u, UINT(pw * k)), th = std::max(1u, UINT(ph * k));
                ComPtr<IWICBitmapScaler> s; hr_check(wic->CreateBitmapScaler(&s), "WIC scaler");
                hr_check(s->Initialize(plain(f.Get()).Get(), tw, th, WICBitmapInterpolationModeFant), "WIC scale");
                std::vector<uint8_t> all(size_t(tw) * th * 4); hr_check(s->CopyPixels(nullptr, tw * 4, UINT(all.size()), all.data()), "WIC copy");
                upload(dev, ctx, all.data(), tw, th); shape = float(tw) / th; dec.Reset();
            } else if (plays(now)) {
                // After a pause it goes on from here instead of hurrying through what it missed.
                for (int i = 0; i < 3 && now >= due; ++i) { at = (at + 1) % count; if (!at) { std::fill(px.begin(), px.end(), uint8_t(0)); after = 0; } compose(); due += int64_t(wait) * 100000; }
                if (due < now) due = now;
                upload(dev, ctx, px.data(), w, h);
            }
        } catch (const std::exception&) { const std::string p = path; *this = PadPicture(); path = p; } // a file that is gone just is not shown
    }
};

/// Draws one controller into a texture of its own.
class PadModel {
    enum Bone { BODY, A, B, X, Y, UP, DOWN, LEFT, RIGHT, LB, RB, LT, RT, LS, RS, VIEW, MENU, HOME, TOUCH, CROSS, BONES };
    struct Point { int16_t p[4], n[4]; uint16_t uv[2]; uint8_t slot, bone, pad[2]; };
    struct Cb {
        float bone[BONES][12], view[16], color[PadLook::SLOTS][4], held[BONES][4], pulse[8][4], stick[2][4], lit[4], contrast[4],
            paint[4], fx[4], eye[4], size[4], place[BONES + PadLook::PICS][4], pic[PadLook::PICS][4], pic2[PadLook::PICS][4],
            finish[PadLook::SLOTS][4], pattern[PadLook::PICS][4], press[PadLook::SLOTS][4], one[BONES][4], chosen[2][4];
    };
    using M = std::array<float, 12>;
    struct V3 { float x, y, z; };

    bool sony = false;
    const Point* points = nullptr; const uint32_t* corners = nullptr; uint32_t n_points = 0, n_corners = 0;
    V3 center[BONES]{}, facing[BONES]{};
    ComPtr<ID3D11Device> dev;
    ComPtr<ID3D11Buffer> vb, ib, cb;
    ComPtr<ID3D11VertexShader> vs, vs_box, vs_halo, vs_mark, vs_line; ComPtr<ID3D11PixelShader> ps, ps_box, ps_halo, ps_line;
    ComPtr<ID3D11InputLayout> layout;
    ComPtr<ID3D11RasterizerState> rast; ComPtr<ID3D11DepthStencilState> depth_on, depth_off, marking, beside;
    ComPtr<ID3D11BlendState> over; ComPtr<ID3D11SamplerState> sampler;
    ComPtr<ID3D11Texture2D> many, depth; ComPtr<ID3D11RenderTargetView> rtv; ComPtr<ID3D11DepthStencilView> dsv;
    ComPtr<ID3D11ShaderResourceView> shade; uint32_t shade_size = 0;
    PadPicture pics[PadLook::PICS];
    float place[BONES + PadLook::PICS][4]{};
    uint32_t w = 0, h = 0, samples = 0;
    float fit = 1, off_x = 0, off_y = 0, fit_for[6] = { 999, 0, 0, 1, 0, 0 }; // so it fills the picture however it is turned
    float held[BONES]{}; // eased
    float pulse[8][4]; int next = 0; uint32_t before = 0; int64_t at = 0;

    static constexpr uint32_t KEY[BONES] = { 0, 0x1000, 0x2000, 0x4000, 0x8000, 1, 2, 4, 8, 0x100, 0x200, 0, 0, 0x40, 0x80, 0x20, 0x10, 0x400, 0, 0 };

    static M move(V3 t) { return { 1, 0, 0, t.x, 0, 1, 0, t.y, 0, 0, 1, t.z }; }
    static M turn(V3 k, float a) { // around a direction through the middle
        const float c = std::cos(a), s = std::sin(a), t = 1 - c;
        return { t * k.x * k.x + c, t * k.x * k.y - s * k.z, t * k.x * k.z + s * k.y, 0,
            t * k.x * k.y + s * k.z, t * k.y * k.y + c, t * k.y * k.z - s * k.x, 0,
            t * k.x * k.z - s * k.y, t * k.y * k.z + s * k.x, t * k.z * k.z + c, 0 };
    }
    static M mul(const M& a, const M& b) {
        M o{};
        for (int r = 0; r < 3; ++r) for (int c = 0; c < 4; ++c)
            o[r * 4 + c] = a[r * 4] * b[c] + a[r * 4 + 1] * b[4 + c] + a[r * 4 + 2] * b[8 + c] + (c == 3 ? a[r * 4 + 3] : 0);
        return o;
    }
    static M around(V3 p, const M& m) { return mul(move(p), mul(m, move({ -p.x, -p.y, -p.z }))); }
    static V3 put(const M& m, V3 p) {
        return { m[0] * p.x + m[1] * p.y + m[2] * p.z + m[3], m[4] * p.x + m[5] * p.y + m[6] * p.z + m[7], m[8] * p.x + m[9] * p.y + m[10] * p.z + m[11] };
    }
    static constexpr float EYE = 7.0f, WIDE = 1.16f; // distance, and half the width that fits
    static M body(const PadLook& l) {
        const float d = 3.14159265f / 180;
        return mul(turn({ 1, 0, 0 }, l.tilt * d), turn({ 0, 1, 0 }, l.turn * d));
    }
    void frame(const PadLook& l) {
        if (fit_for[0] == l.tilt && fit_for[1] == l.turn && fit_for[2] == float(w) && fit_for[3] == l.zoom && fit_for[4] == l.at_x && fit_for[5] == l.at_y) return;
        fit_for[3] = l.zoom; fit_for[4] = l.at_x; fit_for[5] = l.at_y;
        fit_for[0] = l.tilt; fit_for[1] = l.turn; fit_for[2] = float(w);
        const M m = body(l); const float aspect = float(w) / h, sx = EYE / WIDE;
        float x0 = 9, x1 = -9, y0 = 9, y1 = -9;
        for (uint32_t i = 0; i < n_points; i += 7) {
            const V3 q = put(m, { points[i].p[0] / 30000.0f, points[i].p[1] / 30000.0f, points[i].p[2] / 30000.0f });
            const float x = q.x * sx / (EYE - q.z), y = q.y * sx * aspect / (EYE - q.z);
            x0 = std::min(x0, x); x1 = std::max(x1, x); y0 = std::min(y0, y); y1 = std::max(y1, y);
        }
        fit = 1.9f / std::max({ x1 - x0, (y1 - y0) * 1.02f, 1.2f });
        off_x = -(x0 + x1) / 2 * fit; off_y = -(y0 + y1) / 2 * fit;
        fit *= l.zoom; off_x = (off_x - l.at_x) * l.zoom; off_y = (off_y - l.at_y) * l.zoom;
    }
    void bones(const PadLook& l, const PadPose& s, M* out) const {
        const M b = body(l);
        auto in = [&](int i, float reach) { const V3 f = facing[i]; const float k = -reach * held[i]; return move({ f.x * k, f.y * k, f.z * k }); };
        for (int i = 0; i < BONES; ++i) out[i] = b;
        for (int i : { A, B, X, Y, VIEW, MENU, HOME, TOUCH }) out[i] = mul(b, in(i, i <= Y ? 0.028f : 0.014f));
        if (sony) { for (int i : { UP, DOWN, LEFT, RIGHT }) out[i] = mul(b, in(i, 0.026f)); }
        else {
            const M rock = mul(turn({ 1, 0, 0 }, (held[DOWN] - held[UP]) * 0.13f), turn({ 0, 1, 0 }, (held[RIGHT] - held[LEFT]) * 0.13f));
            const M r = mul(b, around(center[CROSS], rock));
            for (int i : { UP, DOWN, LEFT, RIGHT, CROSS }) out[i] = r;
        }
        for (int i : { LB, RB }) out[i] = mul(b, around(center[i], turn({ 1, 0, 0 }, -0.07f * held[i])));
        for (int i : { LT, RT }) out[i] = mul(b, around(center[i], turn({ 1, 0, 0 }, -0.42f * s.trig[i - LT])));
        for (int i : { LS, RS }) {
            const float x = s.stick[(i - LS) * 2], y = s.stick[(i - LS) * 2 + 1], reach = std::min(1.0f, std::sqrt(x * x + y * y));
            M m = in(i, 0.03f);
            if (reach > 0.001f) m = mul(around(center[i], turn({ -y / std::sqrt(x * x + y * y), x / std::sqrt(x * x + y * y), 0 }, reach * (sony ? 0.36f : 0.17f))), m);
            out[i] = mul(b, m);
        }
    }
    static void rgba(float* to, uint32_t c, float a) { to[0] = ((c >> 16) & 255) / 255.0f; to[1] = ((c >> 8) & 255) / 255.0f; to[2] = (c & 255) / 255.0f; to[3] = a; }

    static std::pair<const uint8_t*, uint32_t> stored(const wchar_t* name) {
        HMODULE me = nullptr;
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, reinterpret_cast<LPCWSTR>(&kPadHlsl), &me);
        HRSRC r = FindResourceW(me, name, MAKEINTRESOURCEW(10));
        HGLOBAL g = r ? LoadResource(me, r) : nullptr;
        const auto* p = g ? static_cast<const uint8_t*>(LockResource(g)) : nullptr;
        if (!p) throw std::runtime_error("The controller model is missing");
        return { p, SizeofResource(me, r) };
    }
    void load(bool play) {
        const uint8_t* p = stored(play ? L"play.pad" : L"xbox.pad").first;
        uint32_t head[4]; memcpy(head, p, 16); p += 16;
        n_points = head[1]; n_corners = head[2];
        for (int i = 0; i < BONES; ++i, p += 24) { memcpy(&center[i], p, 12); memcpy(&facing[i], p + 12, 12); }
        points = reinterpret_cast<const Point*>(p);
        corners = reinterpret_cast<const uint32_t*>(p + size_t(n_points) * sizeof(Point));
        sony = play; shade_size = 0; fit_for[0] = 999;
        // What a picture on a part covers, seen from the front.
        float lo[BONES + PadLook::PICS][2], hi[BONES + PadLook::PICS][2];
        for (auto& v : lo) v[0] = v[1] = 9; for (auto& v : hi) v[0] = v[1] = -9;
        for (uint32_t i = 0; i < n_points; ++i) {
            const Point& q = points[i]; if (q.slot >= PadLook::PICS || (q.slot == 6 && q.bone == HOME)) continue;
            const float x = q.p[0] / 30000.0f, y = (q.slot == 5 ? q.p[1] - q.p[2] : q.p[1]) / 30000.0f;
            for (int k : { q.slot == 2 || q.slot == 3 || q.slot == 5 ? int(q.bone) : BONES + int(q.slot) }) {
                lo[k][0] = std::min(lo[k][0], x); hi[k][0] = std::max(hi[k][0], x); lo[k][1] = std::min(lo[k][1], y); hi[k][1] = std::max(hi[k][1], y);
            }
        }
        for (int k = 0; k < BONES + PadLook::PICS; ++k) for (int a = 0; a < 2; ++a) {
            place[k][a] = (lo[k][a] + hi[k][a]) / 2; place[k][2 + a] = std::max(0.01f, (hi[k][a] - lo[k][a]) / 2);
        }
    }
    void shading(ID3D11DeviceContext* ctx) {
        const uint32_t want = w > 768 ? 2048 : 1024;
        if (shade && shade_size == want) return;
        const auto [p, n] = stored(sony ? L"play.jpg" : L"xbox.jpg");
        ComPtr<IWICImagingFactory> wic; ComPtr<IWICStream> in; ComPtr<IWICBitmapDecoder> dec; ComPtr<IWICBitmapFrameDecode> f; ComPtr<IWICBitmapScaler> s; ComPtr<IWICFormatConverter> c;
        hr_check(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&wic)), "WIC");
        hr_check(wic->CreateStream(&in), "WIC stream"); hr_check(in->InitializeFromMemory(const_cast<BYTE*>(p), n), "WIC memory");
        hr_check(wic->CreateDecoderFromStream(in.Get(), nullptr, WICDecodeMetadataCacheOnDemand, &dec), "pad shade"); hr_check(dec->GetFrame(0, &f), "pad shade");
        hr_check(wic->CreateBitmapScaler(&s), "WIC scaler"); hr_check(s->Initialize(f.Get(), want, want, WICBitmapInterpolationModeFant), "WIC scale");
        hr_check(wic->CreateFormatConverter(&c), "WIC converter"); hr_check(c->Initialize(s.Get(), GUID_WICPixelFormat8bppGray, WICBitmapDitherTypeNone, nullptr, 0, WICBitmapPaletteTypeCustom), "WIC init");
        std::vector<uint8_t> px(size_t(want) * want); hr_check(c->CopyPixels(nullptr, want, UINT(px.size()), px.data()), "WIC copy");
        D3D11_TEXTURE2D_DESC d{}; d.Width = d.Height = want; d.ArraySize = 1; d.Format = DXGI_FORMAT_R8_UNORM; d.SampleDesc.Count = 1;
        d.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET; d.MiscFlags = D3D11_RESOURCE_MISC_GENERATE_MIPS;
        ComPtr<ID3D11Texture2D> t; hr_check(dev->CreateTexture2D(&d, nullptr, &t), "pad shade");
        hr_check(dev->CreateShaderResourceView(t.Get(), nullptr, shade.ReleaseAndGetAddressOf()), "pad shade");
        ctx->UpdateSubresource(t.Get(), 0, nullptr, px.data(), want, 0); ctx->GenerateMips(shade.Get()); shade_size = want;
    }
    static ComPtr<ID3DBlob> compile(const char* entry, const char* target) {
        // Kept: a changed look makes a new controller, and that must not take a moment each time.
        static std::mutex mu; static std::map<std::string, ComPtr<ID3DBlob>> made;
        std::lock_guard<std::mutex> lk(mu);
        ComPtr<ID3DBlob>& b = made[entry]; ComPtr<ID3DBlob> err;
        if (!b && FAILED(D3DCompile(kPadHlsl, std::strlen(kPadHlsl), nullptr, nullptr, nullptr, entry, target, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &b, &err)))
            throw std::runtime_error(err ? std::string(static_cast<char*>(err->GetBufferPointer()), err->GetBufferSize()) : "pad shader");
        return b;
    }
    void make(ID3D11Device* d) {
        dev = d;
        auto blob = compile("vs_pad", "vs_5_0");
        hr_check(d->CreateVertexShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &vs), "vs_pad");
        const D3D11_INPUT_ELEMENT_DESC in[] = {
            { "POSITION", 0, DXGI_FORMAT_R16G16B16A16_SNORM, 0, 0, D3D11_INPUT_PER_VERTEX_DATA, 0 },
            { "NORMAL", 0, DXGI_FORMAT_R16G16B16A16_SNORM, 0, 8, D3D11_INPUT_PER_VERTEX_DATA, 0 },
            { "TEXCOORD", 0, DXGI_FORMAT_R16G16_UNORM, 0, 16, D3D11_INPUT_PER_VERTEX_DATA, 0 },
            { "BLENDINDICES", 0, DXGI_FORMAT_R8G8B8A8_UINT, 0, 20, D3D11_INPUT_PER_VERTEX_DATA, 0 } };
        hr_check(d->CreateInputLayout(in, 4, blob->GetBufferPointer(), blob->GetBufferSize(), &layout), "pad layout");
        blob = compile("vs_box", "vs_5_0"); hr_check(d->CreateVertexShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &vs_box), "vs_box");
        blob = compile("vs_halo", "vs_5_0"); hr_check(d->CreateVertexShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &vs_halo), "vs_halo");
        blob = compile("vs_mark", "vs_5_0"); hr_check(d->CreateVertexShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &vs_mark), "vs_mark");
        blob = compile("vs_line", "vs_5_0"); hr_check(d->CreateVertexShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &vs_line), "vs_line");
        blob = compile("ps_line", "ps_5_0"); hr_check(d->CreatePixelShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &ps_line), "ps_line");
        blob = compile("ps_pad", "ps_5_0"); hr_check(d->CreatePixelShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &ps), "ps_pad");
        blob = compile("ps_box", "ps_5_0"); hr_check(d->CreatePixelShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &ps_box), "ps_box");
        blob = compile("ps_halo", "ps_5_0"); hr_check(d->CreatePixelShader(blob->GetBufferPointer(), blob->GetBufferSize(), nullptr, &ps_halo), "ps_halo");
        D3D11_BUFFER_DESC bd{}; bd.ByteWidth = (sizeof(Cb) + 15) & ~15u; bd.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
        hr_check(d->CreateBuffer(&bd, nullptr, &cb), "pad cb");
        D3D11_RASTERIZER_DESC rd{}; rd.FillMode = D3D11_FILL_SOLID; rd.CullMode = D3D11_CULL_NONE; rd.DepthClipEnable = TRUE; rd.MultisampleEnable = TRUE;
        hr_check(d->CreateRasterizerState(&rd, &rast), "pad raster");
        D3D11_DEPTH_STENCIL_DESC dd{}; dd.DepthEnable = TRUE; dd.DepthWriteMask = D3D11_DEPTH_WRITE_MASK_ALL; dd.DepthFunc = D3D11_COMPARISON_LESS;
        hr_check(d->CreateDepthStencilState(&dd, &depth_on), "pad depth");
        dd.DepthWriteMask = D3D11_DEPTH_WRITE_MASK_ZERO; dd.DepthFunc = D3D11_COMPARISON_LESS_EQUAL; dd.StencilEnable = TRUE; dd.StencilReadMask = dd.StencilWriteMask = 255;
        dd.FrontFace = { D3D11_STENCIL_OP_KEEP, D3D11_STENCIL_OP_KEEP, D3D11_STENCIL_OP_REPLACE, D3D11_COMPARISON_ALWAYS }; dd.BackFace = dd.FrontFace;
        hr_check(d->CreateDepthStencilState(&dd, &marking), "pad mark");
        dd.FrontFace = { D3D11_STENCIL_OP_KEEP, D3D11_STENCIL_OP_KEEP, D3D11_STENCIL_OP_REPLACE, D3D11_COMPARISON_NOT_EQUAL }; dd.BackFace = dd.FrontFace;
        hr_check(d->CreateDepthStencilState(&dd, &beside), "pad line");
        dd.StencilEnable = FALSE; dd.DepthEnable = FALSE; hr_check(d->CreateDepthStencilState(&dd, &depth_off), "pad depth off");
        D3D11_BLEND_DESC b{}; auto& t = b.RenderTarget[0]; t.BlendEnable = TRUE; t.SrcBlend = t.SrcBlendAlpha = D3D11_BLEND_ONE;
        t.DestBlend = t.DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA; t.BlendOp = t.BlendOpAlpha = D3D11_BLEND_OP_ADD; t.RenderTargetWriteMask = 15;
        hr_check(d->CreateBlendState(&b, &over), "pad blend");
        D3D11_SAMPLER_DESC sd{}; sd.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR; sd.AddressU = sd.AddressV = sd.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP; sd.MaxLOD = D3D11_FLOAT32_MAX;
        hr_check(d->CreateSamplerState(&sd, &sampler), "pad sampler");
    }
    void buffers() {
        D3D11_BUFFER_DESC bd{}; bd.Usage = D3D11_USAGE_IMMUTABLE; D3D11_SUBRESOURCE_DATA sd{};
        bd.ByteWidth = n_points * sizeof(Point); bd.BindFlags = D3D11_BIND_VERTEX_BUFFER; sd.pSysMem = points;
        hr_check(dev->CreateBuffer(&bd, &sd, vb.ReleaseAndGetAddressOf()), "pad points");
        bd.ByteWidth = n_corners * 4; bd.BindFlags = D3D11_BIND_INDEX_BUFFER; sd.pSysMem = corners;
        hr_check(dev->CreateBuffer(&bd, &sd, ib.ReleaseAndGetAddressOf()), "pad corners");
    }
    void target(LayerTex& out, uint32_t nw, uint32_t nh) {
        if (nw == w && nh == h && out.tex) return;
        w = nw; h = nh; out = {};
        for (samples = w > 960 ? 4 : 8; samples > 1; samples /= 2) { UINT q = 0, z = 0; // smooth edges; large pictures need it less
            if (SUCCEEDED(dev->CheckMultisampleQualityLevels(DXGI_FORMAT_B8G8R8A8_UNORM, samples, &q)) && q
                && SUCCEEDED(dev->CheckMultisampleQualityLevels(DXGI_FORMAT_D24_UNORM_S8_UINT, samples, &z)) && z) break; }
        D3D11_TEXTURE2D_DESC td{}; td.Width = w; td.Height = h; td.MipLevels = td.ArraySize = 1; td.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        td.SampleDesc.Count = samples; td.BindFlags = D3D11_BIND_RENDER_TARGET;
        hr_check(dev->CreateTexture2D(&td, nullptr, many.ReleaseAndGetAddressOf()), "pad target");
        hr_check(dev->CreateRenderTargetView(many.Get(), nullptr, rtv.ReleaseAndGetAddressOf()), "pad rtv");
        td.Format = DXGI_FORMAT_D24_UNORM_S8_UINT; td.BindFlags = D3D11_BIND_DEPTH_STENCIL;
        hr_check(dev->CreateTexture2D(&td, nullptr, depth.ReleaseAndGetAddressOf()), "pad depth");
        hr_check(dev->CreateDepthStencilView(depth.Get(), nullptr, dsv.ReleaseAndGetAddressOf()), "pad dsv");
        td.Format = DXGI_FORMAT_B8G8R8A8_UNORM; td.SampleDesc.Count = 1; td.BindFlags = D3D11_BIND_SHADER_RESOURCE;
        hr_check(dev->CreateTexture2D(&td, nullptr, &out.tex), "pad picture");
        hr_check(dev->CreateShaderResourceView(out.tex.Get(), nullptr, &out.srv), "pad srv");
        out.width = w; out.height = h; out.premultiplied = true;
    }
public:
    PadModel() { for (auto& p : pulse) p[3] = 1; }
    bool play() const { return sony; }
    /// True when another picture is needed although nobody touched anything.
    bool moving(const PadLook& l, const PadPose& s, int64_t now) const {
        for (auto& p : pics) if (p.plays(now)) return true;
        if (l.wave) for (auto& p : pulse) if (p[3] < 1) return true;
        for (int i = 1; i < BONES; ++i) { const float to = KEY[i] && (s.keys & KEY[i]) ? 1.0f : 0.0f; if (KEY[i] && std::abs(held[i] - to) > 0.001f) return true; }
        return false;
    }
    void draw(ID3D11Device* d, ID3D11DeviceContext* ctx, LayerTex& out, uint32_t nw, uint32_t nh, bool play, const PadLook& l, const PadPose& s, float opacity, bool still, int64_t now) {
        if (dev.Get() != d) { *this = PadModel(); make(d); load(play); buffers(); }
        else if (play != sony) { load(play); buffers(); }
        target(out, nw, nh);
        shading(ctx);
        for (int i = 0; i < PadLook::PICS; ++i) pics[i].show(d, ctx, l.pic[i].path, still, now);

        const float dt = at ? std::clamp(float(now - at) / 1e7f, 0.0f, 0.1f) : 0.0f; at = now;
        for (int i = 1; i < BONES; ++i) if (KEY[i]) {
            const float to = s.keys & KEY[i] ? 1.0f : 0.0f;
            held[i] = to > held[i] ? std::min(to, held[i] + dt / 0.035f) : std::max(to, held[i] - dt / 0.11f);
            if (to > 0 && !(before & KEY[i])) { const V3 c = center[i]; float* p = pulse[next++ % 8]; p[0] = c.x; p[1] = c.y; p[2] = c.z; p[3] = 0; }
        }
        before = s.keys;
        for (auto& p : pulse) p[3] = std::min(1.0f, p[3] + dt / 0.9f);

        Cb c{};
        M m[BONES]; bones(l, s, m);
        memcpy(c.bone, m, sizeof(m));
        frame(l);
        const float x = EYE / WIDE * fit, y = x * w / h, zn = EYE - 2, zf = EYE + 2, k = zf / (zf - zn);
        // Looking along -z from EYE; rows times columns.
        const float v[16] = { x, 0, 0, 0, 0, y, 0, 0, -off_x, -off_y, -k, -1, off_x * EYE, off_y * EYE, EYE * k - zn * k, EYE };
        memcpy(c.view, v, sizeof(v));
        for (int i = 0; i < PadLook::SLOTS; ++i) rgba(c.color[i], l.color[i], 1);
        for (int i = 1; i < BONES; ++i) {
            const bool trigger = i == LT || i == RT;
            c.held[i][0] = held[i]; c.held[i][1] = trigger ? s.trig[i - LT] : held[i];
            c.held[i][2] = center[i].x; c.held[i][3] = center[i].y;
        }
        memcpy(c.pulse, pulse, sizeof(pulse));
        for (int i = 0; i < 2; ++i) { c.stick[i][0] = center[LS + i].x; c.stick[i][1] = center[LS + i].y; c.stick[i][2] = s.stick[i * 2]; c.stick[i][3] = s.stick[i * 2 + 1]; }
        rgba(c.lit, l.lit, opacity);
        rgba(c.contrast, 0.299f * c.lit[0] + 0.587f * c.lit[1] + 0.114f * c.lit[2] > 0.55f ? 0x101216 : 0xFFFFFF, 1);
        for (int i = 0; i < PadLook::SLOTS; ++i) {
            const auto& f = l.finish[i]; c.finish[i][0] = f.rough; c.finish[i][1] = f.metal; c.finish[i][2] = f.neon; c.finish[i][3] = f.size;
            if (i < PadLook::PICS) rgba(c.pattern[i], f.paint, float(f.pattern));
            rgba(c.press[i], l.press[i], 1);
        }
        for (int i = 0; i < BONES; ++i) rgba(c.one[i], l.one[i], l.has_one[i] ? 1.0f : 0.0f);
        memcpy(c.chosen, l.chosen, sizeof(c.chosen));
        c.fx[0] = l.wave; c.fx[1] = l.glow; c.fx[2] = l.trail;
        c.eye[2] = EYE;
        memcpy(c.place, place, sizeof(place));
        for (int i = 0; i < PadLook::PICS; ++i) {
            const auto& p = l.pic[i]; c.pic2[i][0] = pics[i].srv ? pics[i].shape : 0;
            c.pic[i][0] = p.zoom; c.pic[i][1] = p.x; c.pic[i][2] = p.y; c.pic[i][3] = p.turn * 3.14159265f / 180;
        }
        c.size[0] = float(w); c.size[1] = float(h); c.size[2] = l.box ? 0.62f : 0; c.size[3] = std::max(1.5f, w / 420.0f);
        ctx->UpdateSubresource(cb.Get(), 0, nullptr, &c, 0, 0);

        const float none[4]{}; ctx->ClearRenderTargetView(rtv.Get(), none); ctx->ClearDepthStencilView(dsv.Get(), D3D11_CLEAR_DEPTH | D3D11_CLEAR_STENCIL, 1, 0);
        ctx->OMSetRenderTargets(1, rtv.GetAddressOf(), dsv.Get());
        const D3D11_VIEWPORT vp{ 0, 0, float(w), float(h), 0, 1 }; ctx->RSSetViewports(1, &vp); ctx->RSSetState(rast.Get());
        ctx->VSSetConstantBuffers(0, 1, cb.GetAddressOf()); ctx->PSSetConstantBuffers(0, 1, cb.GetAddressOf());
        ctx->PSSetSamplers(0, 1, sampler.GetAddressOf()); 
        ID3D11ShaderResourceView* seen[1 + PadLook::PICS] = { shade.Get() };
        for (int i = 0; i < PadLook::PICS; ++i) seen[1 + i] = pics[i].srv.Get();
        ctx->PSSetShaderResources(0, UINT(std::size(seen)), seen);
        ctx->OMSetBlendState(over.Get(), none, 0xFFFFFFFF);
        ctx->IASetInputLayout(nullptr); ctx->OMSetDepthStencilState(depth_off.Get(), 0);
        if (l.box) {
            ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx->VSSetShader(vs_box.Get(), nullptr, 0); ctx->PSSetShader(ps_box.Get(), nullptr, 0); ctx->Draw(3, 0);
        }
        const UINT stride = sizeof(Point), zero = 0;
        ctx->IASetInputLayout(layout.Get()); ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx->IASetVertexBuffers(0, 1, vb.GetAddressOf(), &stride, &zero); ctx->IASetIndexBuffer(ib.Get(), DXGI_FORMAT_R32_UINT, 0);
        ctx->OMSetDepthStencilState(depth_on.Get(), 0);
        ctx->VSSetShader(vs.Get(), nullptr, 0); ctx->PSSetShader(ps.Get(), nullptr, 0); ctx->DrawIndexed(n_corners, 0, 0);
        for (int i = 0; i < 2; ++i) if (l.chosen[i][2] > 0) {
            c.eye[3] = float(i); ctx->UpdateSubresource(cb.Get(), 0, nullptr, &c, 0, 0);
            ctx->OMSetDepthStencilState(marking.Get(), UINT(i + 1)); ctx->VSSetShader(vs_mark.Get(), nullptr, 0); ctx->PSSetShader(nullptr, nullptr, 0); ctx->DrawIndexed(n_corners, 0, 0);
            ctx->OMSetDepthStencilState(beside.Get(), UINT(i + 1)); ctx->VSSetShader(vs_line.Get(), nullptr, 0); ctx->PSSetShader(ps_line.Get(), nullptr, 0); ctx->DrawIndexed(n_corners, 0, 0);
        }
        if (l.glow) {
            ctx->IASetInputLayout(nullptr); ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP); ctx->OMSetDepthStencilState(depth_off.Get(), 0);
            ctx->VSSetShader(vs_halo.Get(), nullptr, 0); ctx->PSSetShader(ps_halo.Get(), nullptr, 0); ctx->DrawInstanced(4, HOME, 0, 0);
        }
        if (samples > 1) ctx->ResolveSubresource(out.tex.Get(), 0, many.Get(), 0, DXGI_FORMAT_B8G8R8A8_UNORM);
        else ctx->CopyResource(out.tex.Get(), many.Get());
        // Leave nothing behind for whoever draws next.
        ID3D11RenderTargetView* no_rt = nullptr; ID3D11ShaderResourceView* no_sr[1 + PadLook::PICS]{}; ID3D11Buffer* no_vb = nullptr;
        ctx->OMSetRenderTargets(1, &no_rt, nullptr); ctx->OMSetDepthStencilState(nullptr, 0); ctx->PSSetShaderResources(0, UINT(std::size(no_sr)), no_sr);
        ctx->IASetVertexBuffers(0, 1, &no_vb, &zero, &zero); ctx->IASetIndexBuffer(nullptr, DXGI_FORMAT_R32_UINT, 0); ctx->IASetInputLayout(nullptr);
    }
    /// The part and, 256 times, the piece at a place of the picture, both from 0 to 1; -1 beside the controller.
    int pick(const PadLook& l, float px, float py) const {
        if (!points) return -1;
        const M m = body(l); const float aspect = float(w) / h, sx = EYE / WIDE;
        const float tx = (px * 2 - 1 - off_x) / fit, ty = (1 - py * 2 - off_y) / fit;
        std::vector<V3> p(n_points);
        for (uint32_t i = 0; i < n_points; ++i) {
            const V3 q = put(m, { points[i].p[0] / 30000.0f, points[i].p[1] / 30000.0f, points[i].p[2] / 30000.0f });
            p[i] = { q.x * sx / (EYE - q.z), q.y * sx * aspect / (EYE - q.z), q.z };
        }
        float best = -1e9f; int slot = -1, piece = 0;
        for (uint32_t i = 0; i + 2 < n_corners; i += 3) {
            const V3 &a = p[corners[i]], &b = p[corners[i + 1]], &c = p[corners[i + 2]];
            const float area = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
            if (std::abs(area) < 1e-9f) continue;
            const float u = ((b.x - tx) * (c.y - ty) - (c.x - tx) * (b.y - ty)) / area, v = ((c.x - tx) * (a.y - ty) - (a.x - tx) * (c.y - ty)) / area;
            if (u < 0 || v < 0 || u + v > 1) continue;
            const float z = u * a.z + v * b.z + (1 - u - v) * c.z;
            if (z > best) { best = z; slot = points[corners[i]].slot; piece = points[corners[i]].bone; }
        }
        if (slot < 0) return -1;
        if (slot == 7) slot = piece >= UP && piece <= RIGHT ? 4 : 2; // a mark belongs to its button
        return (slot == 11 ? 8 : slot == 10 ? 1 : slot) + piece * 256;
    }
};

} // namespace rc
