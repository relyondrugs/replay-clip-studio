#pragma once
// What a person chose for a camera: size, frame rate, format and picture controls.
// It travels as words in the layer's text, for example
//   mode=1280x720,30000/1001,MJPG exposure=-5 focus=auto
// Without words the camera is used exactly as it comes.
#include "common.hpp"

namespace rc {

struct CameraMode {
    uint32_t w = 0, h = 0, num = 0, den = 1;
    std::string format;
    bool operator==(const CameraMode&) const = default;
    double fps() const { return den ? double(num) / den : 0; }
};
inline std::string camera_word(const std::string& text, const std::string& name) {
    std::istringstream in(text);
    for (std::string w; in >> w;)
        if (w.size() > name.size() && w[name.size()] == '=' && !w.compare(0, name.size(), name)) return w.substr(name.size() + 1);
    return {};
}
inline std::optional<CameraMode> camera_mode(const std::string& text) {
    const std::string s = camera_word(text, "mode");
    CameraMode m;
    char f[16]{};
    if (s.empty() || sscanf_s(s.c_str(), "%ux%u,%u/%u,%15s", &m.w, &m.h, &m.num, &m.den, f, unsigned(sizeof f)) != 5) return {};
    m.format = f;
    if (!m.w || !m.h || !m.num || !m.den || m.w > 8192 || m.h > 8192) return {};
    return m;
}
inline std::string format_name(const GUID& g) {
    if (g == MFVideoFormat_RGB24) return "RGB24";
    if (g == MFVideoFormat_RGB32) return "RGB32";
    if (g == MFVideoFormat_ARGB32) return "ARGB32";
    std::string s;
    for (int i = 0; i < 4; ++i) {
        const char c = char(g.Data1 >> (8 * i));
        if (std::isalnum(static_cast<unsigned char>(c))) s += c;
    }
    return s.size() >= 3 ? s : std::string();
}
inline std::optional<CameraMode> mode_of(IMFMediaType* t) {
    CameraMode m;
    GUID g{};
    if (FAILED(t->GetGUID(MF_MT_SUBTYPE, &g)) || FAILED(MFGetAttributeSize(t, MF_MT_FRAME_SIZE, &m.w, &m.h)) ||
        FAILED(MFGetAttributeRatio(t, MF_MT_FRAME_RATE, &m.num, &m.den)) || !m.num || !m.den) return {};
    m.format = format_name(g);
    if (m.format.empty()) return {};
    return m;
}
inline std::vector<std::pair<DWORD, CameraMode>> camera_modes(IMFSourceReader* r) {
    std::vector<std::pair<DWORD, CameraMode>> out;
    for (DWORD i = 0; i < 2000; ++i) {
        ComPtr<IMFMediaType> t;
        if (FAILED(r->GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, i, &t))) break;
        if (auto m = mode_of(t.Get())) out.emplace_back(i, *m);
    }
    return out;
}
// True when the camera now delivers exactly what was chosen.
inline bool use_camera_mode(IMFSourceReader* r, const CameraMode& want) {
    ComPtr<IMFSourceReaderEx> ex;
    if (FAILED(r->QueryInterface(IID_PPV_ARGS(&ex)))) return false;
    for (const auto& [i, m] : camera_modes(r)) {
        if (!(m == want)) continue;
        ComPtr<IMFMediaType> t;
        DWORD flags = 0;
        return SUCCEEDED(r->GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, i, &t)) &&
               SUCCEEDED(ex->SetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM, t.Get(), &flags));
    }
    return false;
}

struct CameraKnob { const char* name; bool lens; long id; };
inline constexpr CameraKnob kCameraKnobs[] = {
    {"brightness", false, VideoProcAmp_Brightness}, {"contrast", false, VideoProcAmp_Contrast},
    {"saturation", false, VideoProcAmp_Saturation}, {"sharpness", false, VideoProcAmp_Sharpness},
    {"hue", false, VideoProcAmp_Hue}, {"gamma", false, VideoProcAmp_Gamma},
    {"white", false, VideoProcAmp_WhiteBalance}, {"backlight", false, VideoProcAmp_BacklightCompensation},
    {"gain", false, VideoProcAmp_Gain}, {"flicker", false, 13 /* power line frequency */},
    {"exposure", true, CameraControl_Exposure}, {"focus", true, CameraControl_Focus},
    {"iris", true, CameraControl_Iris}, {"zoom", true, CameraControl_Zoom},
    {"pan", true, CameraControl_Pan}, {"tilt", true, CameraControl_Tilt}, {"roll", true, CameraControl_Roll},
};
struct CameraKnobs {
    ComPtr<IAMVideoProcAmp> amp;
    ComPtr<IAMCameraControl> lens;
    explicit CameraKnobs(IUnknown* camera) {
        if (!camera) return;
        camera->QueryInterface(IID_PPV_ARGS(&amp));
        camera->QueryInterface(IID_PPV_ARGS(&lens));
    }
    struct Range { long lo = 0, hi = 0, step = 1, home = 0, flags = 0; };
    std::optional<Range> range(const CameraKnob& k) const {
        Range r;
        const HRESULT hr = k.lens ? (lens ? lens->GetRange(k.id, &r.lo, &r.hi, &r.step, &r.home, &r.flags) : E_NOINTERFACE)
                                  : (amp ? amp->GetRange(k.id, &r.lo, &r.hi, &r.step, &r.home, &r.flags) : E_NOINTERFACE);
        if (FAILED(hr) || r.lo >= r.hi) return {};
        r.step = std::max(1l, r.step);
        return r;
    }
    bool get(const CameraKnob& k, long& v, long& flags) const {
        return SUCCEEDED(k.lens ? lens->Get(k.id, &v, &flags) : amp->Get(k.id, &v, &flags));
    }
    void set(const CameraKnob& k, long v, long flags) const {
        if (k.lens) lens->Set(k.id, v, flags); else amp->Set(k.id, v, flags);
    }
    // Changes only what the person changed. A control whose word went away gets the
    // camera's own value back.
    void apply(const std::string& text, const std::string& before) const {
        for (const auto& k : kCameraKnobs) {
            const std::string now = camera_word(text, k.name), was = camera_word(before, k.name);
            if (now == was) continue;
            const auto r = range(k);
            if (!r) continue;
            const bool can_auto = r->flags & 1; // the same bits for both interfaces
            long v = r->home;
            if (now == "auto" || now.empty()) {
                if (can_auto) { set(k, v, 1); continue; }
            } else {
                char* end = nullptr;
                v = std::strtol(now.c_str(), &end, 10);
                if (!end || *end) continue;
                v = std::clamp(v, r->lo, r->hi);
                v = r->lo + (v - r->lo) / r->step * r->step;
            }
            set(k, v, 2);
        }
    }
};

inline ComPtr<IMFMediaSource> open_camera(const std::wstring& link) {
    ComPtr<IMFAttributes> a;
    hr_check(MFCreateAttributes(&a, 2), "camera attributes");
    hr_check(a->SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID), "camera kind");
    hr_check(a->SetString(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, link.c_str()), "camera id");
    ComPtr<IMFMediaSource> s;
    hr_check(MFCreateDeviceSource(a.Get(), &s), "This camera cannot be opened. Another program may be using it");
    return s;
}
inline std::string camera_info_json(IMFMediaSource* source) {
    std::ostringstream os;
    ComPtr<IMFSourceReader> reader;
    hr_check(MFCreateSourceReaderFromMediaSource(source, nullptr, &reader), "camera reader");
    os << "{\"modes\":[";
    std::vector<CameraMode> seen;
    for (const auto& [i, m] : camera_modes(reader.Get())) {
        if (std::find(seen.begin(), seen.end(), m) != seen.end()) continue;
        if (!seen.empty()) os << ',';
        os << '[' << m.w << ',' << m.h << ',' << m.num << ',' << m.den << ",\"" << m.format << "\"]";
        seen.push_back(m);
    }
    os << "],\"knobs\":[";
    CameraKnobs knobs(source);
    bool first = true;
    for (const auto& k : kCameraKnobs) {
        const auto r = knobs.range(k);
        long v = 0, flags = 0;
        if (!r || !knobs.get(k, v, flags)) continue;
        if (!first) os << ',';
        first = false;
        os << "{\"name\":\"" << k.name << "\",\"lo\":" << r->lo << ",\"hi\":" << r->hi << ",\"step\":" << r->step
           << ",\"home\":" << r->home << ",\"now\":" << v << ",\"canAuto\":" << (r->flags & 1 ? "true" : "false")
           << ",\"auto\":" << (flags & 1 ? "true" : "false") << '}';
    }
    os << "]}";
    return os.str();
}

} // namespace rc
