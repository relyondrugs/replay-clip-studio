#pragma once
#define NOMINMAX
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <timeapi.h>
#include <d3d11_4.h>
#include <dxgi1_6.h>
#include <d3dcompiler.h>
#include <d2d1.h>
#include <d2d1_1.h>
#include <dwrite.h>
#include <wincodec.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <mftransform.h>
#include <mfreadwrite.h>
#include <strmif.h>
#include <codecapi.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <audioclientactivationparams.h>
#include <tlhelp32.h>
#include <avrt.h>
#include <functiondiscoverykeys_devpkey.h>
#include <wrl/client.h>
#include <wrl/implements.h>
#include <wrl/ftm.h>

#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Graphics.DirectX.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iostream>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <sstream>
#include <stdexcept>
#include <string>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <variant>
#include <vector>

#pragma comment(lib, "d3d11.lib")
#pragma comment(lib, "dxgi.lib")
#pragma comment(lib, "d3dcompiler.lib")
#pragma comment(lib, "d2d1.lib")
#pragma comment(lib, "dwrite.lib")
#pragma comment(lib, "windowscodecs.lib")
#pragma comment(lib, "mfplat.lib")
#pragma comment(lib, "mfuuid.lib")
#pragma comment(lib, "mfreadwrite.lib")
#pragma comment(lib, "mf.lib")
#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")
#pragma comment(lib, "strmiids.lib")
#pragma comment(lib, "user32.lib")
#pragma comment(lib, "winmm.lib")
#pragma comment(lib, "windowsapp.lib")
#pragma comment(lib, "mmdevapi.lib")
#pragma comment(lib, "avrt.lib")

namespace rc {
using Microsoft::WRL::ComPtr;
namespace gc = winrt::Windows::Graphics::Capture;
namespace dx = winrt::Windows::Graphics::DirectX;

inline void hr_check(HRESULT hr, const char* what) {
    if (FAILED(hr)) {
        char buf[320];
        std::snprintf(buf, sizeof(buf), "%s failed (0x%08X)", what, static_cast<unsigned>(hr));
        throw std::runtime_error(buf);
    }
}

inline int64_t qpc_100ns() {
    static const int64_t freq = [] {
        LARGE_INTEGER f{};
        QueryPerformanceFrequency(&f);
        return f.QuadPart;
    }();
    LARGE_INTEGER n{};
    QueryPerformanceCounter(&n);
    return (n.QuadPart / freq) * 10000000LL + ((n.QuadPart % freq) * 10000000LL) / freq;
}

// Windows' own class for threads that must keep time beside a busy game.
struct TimedThread {
    HANDLE task = nullptr;
    explicit TimedThread(const wchar_t* name) { DWORD i = 0; task = AvSetMmThreadCharacteristicsW(name, &i); }
    ~TimedThread() { if (task) AvRevertMmThreadCharacteristics(task); }
    TimedThread(const TimedThread&) = delete;
};
// Windows 11 slows timers and work of programs without a visible window.
inline void stay_at_full_speed() {
    PROCESS_POWER_THROTTLING_STATE s{};
    s.Version = PROCESS_POWER_THROTTLING_CURRENT_VERSION;
    s.ControlMask = PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
    SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, &s, sizeof(s));
}

inline std::wstring utf8_to_wide(const std::string& s) {
    if (s.empty()) return {};
    int len = MultiByteToWideChar(CP_UTF8, 0, s.data(), static_cast<int>(s.size()), nullptr, 0);
    if (len <= 0) return {};
    std::wstring out(len, L'\0');
    MultiByteToWideChar(CP_UTF8, 0, s.data(), static_cast<int>(s.size()), out.data(), len);
    return out;
}

inline std::string wide_to_utf8(const std::wstring& s) {
    if (s.empty()) return {};
    int len = WideCharToMultiByte(CP_UTF8, 0, s.data(), static_cast<int>(s.size()), nullptr, 0, nullptr, nullptr);
    if (len <= 0) return {};
    std::string out(len, '\0');
    WideCharToMultiByte(CP_UTF8, 0, s.data(), static_cast<int>(s.size()), out.data(), len, nullptr, nullptr);
    return out;
}

inline uint64_t process_creation_filetime(DWORD pid) {
    HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!h) return 0;
    FILETIME c{}, e{}, k{}, u{};
    uint64_t out = 0;
    if (GetProcessTimes(h, &c, &e, &k, &u)) {
        out = (uint64_t(c.dwHighDateTime) << 32) | uint64_t(c.dwLowDateTime);
    }
    CloseHandle(h);
    return out;
}

inline bool is_window_capture_allowed(HWND hwnd, DWORD expected_pid, uint64_t expected_birth) {
    if (!hwnd || !IsWindow(hwnd) || !IsWindowVisible(hwnd) || IsIconic(hwnd)) return false;
    DWORD pid = 0;
    if (!GetWindowThreadProcessId(hwnd, &pid) || pid != expected_pid) return false;
    if (expected_birth && process_creation_filetime(pid) != expected_birth) return false;
    DWORD affinity = WDA_NONE;
    if (GetWindowDisplayAffinity(hwnd, &affinity) && affinity != WDA_NONE) return false;
    return true;
}

inline bool is_monitor_valid(HMONITOR hm) {
    if (!hm) return false;
    MONITORINFO mi{};
    mi.cbSize = sizeof(mi);
    return GetMonitorInfoW(hm, &mi) != FALSE;
}

// ---------------- Minimal strict JSON value + parser/serializer ----------------
struct Json {
    enum class Type { Null, Bool, Number, String, Array, Object };
    Type type = Type::Null;
    bool b = false;
    double n = 0.0;
    std::string s;
    std::vector<Json> arr;
    std::map<std::string, Json> obj;

    bool is_null() const { return type == Type::Null; }
    bool is_bool() const { return type == Type::Bool; }
    bool is_num() const { return type == Type::Number; }
    bool is_str() const { return type == Type::String; }
    bool is_arr() const { return type == Type::Array; }
    bool is_obj() const { return type == Type::Object; }

    const Json* get(const std::string& k) const {
        if (type != Type::Object) return nullptr;
        auto it = obj.find(k);
        return it == obj.end() ? nullptr : &it->second;
    }
    std::string str(const std::string& k, const std::string& def = {}) const {
        auto v = get(k);
        return (v && v->is_str()) ? v->s : def;
    }
    double num(const std::string& k, double def = 0.0) const {
        auto v = get(k);
        return (v && v->is_num()) ? v->n : def;
    }
    int64_t i64(const std::string& k, int64_t def = 0) const {
        auto v = get(k);
        return (v && v->is_num()) ? static_cast<int64_t>(std::llround(v->n)) : def;
    }
    uint64_t u64(const std::string& k, uint64_t def = 0) const {
        auto v = get(k);
        if (!v) return def;
        if (v->is_num() && v->n >= 0) return static_cast<uint64_t>(v->n);
        if (v->is_str()) {
            try { return std::stoull(v->s); } catch (...) { return def; }
        }
        return def;
    }
    bool flag(const std::string& k, bool def = false) const {
        auto v = get(k);
        return (v && v->is_bool()) ? v->b : def;
    }
};

class JsonParser {
    const std::string& in;
    size_t i = 0;
    void ws() { while (i < in.size() && (in[i] == ' ' || in[i] == '\t' || in[i] == '\r' || in[i] == '\n')) ++i; }
    char peek() { ws(); return i < in.size() ? in[i] : '\0'; }
    char next() { ws(); if (i >= in.size()) throw std::runtime_error("unexpected eof"); return in[i++]; }
    void expect(char c) { char g = next(); if (g != c) throw std::runtime_error(std::string("expected ") + c); }
    static void append_utf8(std::string& out, uint32_t cp) {
        if (cp <= 0x7F) out.push_back(char(cp));
        else if (cp <= 0x7FF) { out.push_back(char(0xC0 | (cp >> 6))); out.push_back(char(0x80 | (cp & 0x3F))); }
        else if (cp <= 0xFFFF) {
            out.push_back(char(0xE0 | (cp >> 12)));
            out.push_back(char(0x80 | ((cp >> 6) & 0x3F)));
            out.push_back(char(0x80 | (cp & 0x3F)));
        } else {
            out.push_back(char(0xF0 | (cp >> 18)));
            out.push_back(char(0x80 | ((cp >> 12) & 0x3F)));
            out.push_back(char(0x80 | ((cp >> 6) & 0x3F)));
            out.push_back(char(0x80 | (cp & 0x3F)));
        }
    }
    uint32_t hex4() {
        if (i + 4 > in.size()) throw std::runtime_error("bad unicode escape");
        uint32_t v = 0;
        for (int k = 0; k < 4; ++k) {
            char c = in[i++];
            v <<= 4;
            if (c >= '0' && c <= '9') v |= c - '0';
            else if (c >= 'a' && c <= 'f') v |= 10 + (c - 'a');
            else if (c >= 'A' && c <= 'F') v |= 10 + (c - 'A');
            else throw std::runtime_error("bad hex");
        }
        return v;
    }
    std::string parse_str() {
        expect('"');
        std::string out;
        while (i < in.size()) {
            char c = in[i++];
            if (c == '"') return out;
            if (c == '\\') {
                if (i >= in.size()) throw std::runtime_error("bad escape");
                char e = in[i++];
                switch (e) {
                    case '"': out.push_back('"'); break;
                    case '\\': out.push_back('\\'); break;
                    case '/': out.push_back('/'); break;
                    case 'b': out.push_back('\b'); break;
                    case 'f': out.push_back('\f'); break;
                    case 'n': out.push_back('\n'); break;
                    case 'r': out.push_back('\r'); break;
                    case 't': out.push_back('\t'); break;
                    case 'u': {
                        uint32_t cp = hex4();
                        if (cp >= 0xD800 && cp <= 0xDBFF && i + 2 <= in.size() && in[i] == '\\' && in[i + 1] == 'u') {
                            i += 2;
                            uint32_t lo = hex4();
                            if (lo >= 0xDC00 && lo <= 0xDFFF) {
                                cp = 0x10000 + (((cp - 0xD800) << 10) | (lo - 0xDC00));
                            }
                        }
                        append_utf8(out, cp);
                        break;
                    }
                    default: throw std::runtime_error("invalid escape");
                }
            } else {
                out.push_back(c);
            }
        }
        throw std::runtime_error("unterminated string");
    }
    Json parse_val(int depth) {
        if (depth > 32) throw std::runtime_error("json too deep");
        char c = peek();
        if (c == '"') { Json j; j.type = Json::Type::String; j.s = parse_str(); return j; }
        if (c == '{') {
            Json j; j.type = Json::Type::Object; ++i;
            if (peek() == '}') { ++i; return j; }
            for (;;) {
                std::string k = parse_str();
                expect(':');
                j.obj[std::move(k)] = parse_val(depth + 1);
                char sep = next();
                if (sep == '}') return j;
                if (sep != ',') throw std::runtime_error("expected , or }");
            }
        }
        if (c == '[') {
            Json j; j.type = Json::Type::Array; ++i;
            if (peek() == ']') { ++i; return j; }
            for (;;) {
                j.arr.push_back(parse_val(depth + 1));
                char sep = next();
                if (sep == ']') return j;
                if (sep != ',') throw std::runtime_error("expected , or ]");
            }
        }
        if (in.compare(i, 4, "true") == 0) { i += 4; Json j; j.type = Json::Type::Bool; j.b = true; return j; }
        if (in.compare(i, 5, "false") == 0) { i += 5; Json j; j.type = Json::Type::Bool; j.b = false; return j; }
        if (in.compare(i, 4, "null") == 0) { i += 4; return Json{}; }
        char* end = nullptr;
        double val = std::strtod(in.c_str() + i, &end);
        if (end == in.c_str() + i) throw std::runtime_error("invalid json token");
        i = static_cast<size_t>(end - in.c_str());
        Json j; j.type = Json::Type::Number; j.n = val; return j;
    }
public:
    explicit JsonParser(const std::string& input) : in(input) {}
    Json parse() {
        if (in.size() >= 3 && (unsigned char)in[0] == 0xEF && (unsigned char)in[1] == 0xBB && (unsigned char)in[2] == 0xBF) {
            i = 3;
        }
        auto v = parse_val(0);
        ws();
        return v;
    }
};

inline Json parse_json(const std::string& s) {
    return JsonParser(s).parse();
}

inline std::string json_escape(const std::string& s) {
    std::string out;
    out.reserve(s.size() + 2);
    out.push_back('"');
    for (unsigned char c : s) {
        switch (c) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\b': out += "\\b"; break;
            case '\f': out += "\\f"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (c < 0x20) {
                    char buf[8];
                    std::snprintf(buf, sizeof(buf), "\\u%04x", c);
                    out += buf;
                } else {
                    out.push_back(char(c));
                }
        }
    }
    out.push_back('"');
    return out;
}

inline uint32_t parse_hex_color(const std::string& hex, uint32_t fallback = 0xFFFFFF) {
    if (hex.empty()) return fallback;
    size_t start = hex[0] == '#' ? 1 : 0;
    if (hex.size() - start == 3) {
        unsigned r = 0, g = 0, b = 0;
        if (sscanf_s(hex.c_str() + start, "%1x%1x%1x", &r, &g, &b) == 3)
            return ((r * 17) << 16) | ((g * 17) << 8) | (b * 17);
        return fallback;
    }
    unsigned rgb = 0;
    if (sscanf_s(hex.c_str() + start, "%6x", &rgb) == 1) return rgb;
    return fallback;
}

// ---------------- Shared Scene & Audio Plan Types ----------------
struct LayerPlan {
    std::string id;
    std::string kind; // game, window, display, camera, image, text, pad, media, browser
    bool visible = true;
    bool locked = false;
    uint64_t hwnd = 0;
    uint32_t pid = 0;
    uint64_t process_birth_filetime = 0; // host-authenticated session lease
    uint64_t hmonitor = 0;
    std::string monitor_device;
    RECT monitor_rect{};
    std::string camera_name;
    std::string camera_symbolic_link;
    int camera_index = 0;
    std::string file_path;
    std::string text;
    float font_size = 34.0f;
    uint32_t color_rgb = 0xFFFFFF;
    bool bg_box = true;
    bool loop = true;
    bool muted = true;
    bool playing = true;
    int browser_w = 800;
    int browser_h = 600;
    float opacity = 1.0f;
    float pos_x = 0.0f;   // -100..100 (% offset from canvas center)
    float pos_y = 0.0f;
    float scale = 100.0f; // % width of canvas
    float crop_l = 0.0f;  // 0..90 %
    float crop_r = 0.0f;
    float crop_t = 0.0f;
    float crop_b = 0.0f;
    bool capture_cursor = true;
    bool show_border = false;
    std::string fit_mode = "contain"; // contain, cover, fill
    float scale_y = 0.0f;   // % height of canvas; 0 = same as scale
    float rotation = 0.0f;  // clockwise degrees around the box centre
    bool flip_h = false, flip_v = false;
    bool sharp = false;     // nearest-pixel scaling
    int blend = 0;          // normal, add, screen, multiply, lighten, darken
    float brightness = 0.0f, contrast = 0.0f, saturation = 0.0f; // -100..100
    std::string browser_url;
    std::string name; // what the person calls it
};

struct ScenePlan {
    std::string scene_id;
    uint64_t version = 0;
    std::string transition = "cut"; // cut | fade
    uint32_t fade_ms = 250;
    std::vector<LayerPlan> layers; // bottom-to-top draw order
};

struct AudioChannelPlan {
    std::string label;
    std::string id;
    std::string endpoint_id;
    std::string flow; // render | capture
    float gain_db = 0.0f;
    int filter = 0; // noise filter: 0 off, 1 light, 2 strong
    bool muted = false;
    bool enabled = true;
};

struct AudioLevel {
    std::string id;
    std::string endpoint_id;
    float rms_dbfs = -60.0f;
    float peak_dbfs = -60.0f;
    float peak_hold_dbfs = -60.0f;
    float side_dbfs[2] = {-60.0f, -60.0f}; // left, right
    bool clipping = false;
    bool lost = false;
    std::string error;
};

struct SourceStatus {
    std::string id;
    std::string kind;
    std::string state; // idle | live | lost | waiting | error
    uint32_t width = 0;
    uint32_t height = 0;
    std::string error;
};

struct EncodeProfile {
    uint32_t width = 1920;
    uint32_t height = 1080;
    uint32_t fps = 60;
    uint32_t bitrate_mbps = 16;
    uint32_t replay_ms = 30000;
    bool on_drive = false; // the replay waits in a temporary file instead of memory
    bool native_size = false;
    bool parts = false; // also keep the camera, texts and so on apart, so they can be moved later
};

inline ScenePlan parse_scene_plan(const Json& j, uint64_t version) {
    ScenePlan p;
    p.version = version;
    p.scene_id = j.str("sceneId");
    p.transition = j.str("transition", "cut");
    if (p.transition != "fade") p.transition = "cut";
    p.fade_ms = static_cast<uint32_t>(std::clamp<int64_t>(j.i64("fadeMs", 250), 50, 1000));
    if (auto arr = j.get("layers"); arr && arr->is_arr()) {
        for (auto& item : arr->arr) {
            if (p.layers.size() >= 16) break;
            if (!item.is_obj()) continue;
            LayerPlan l;
            l.id = item.str("id");
            l.kind = item.str("kind");
            if (l.id.empty() || l.kind.empty()) continue;
            l.visible = item.flag("visible", true);
            l.locked = item.flag("locked", false);
            l.hwnd = item.u64("hwnd", 0);
            l.pid = static_cast<uint32_t>(item.u64("pid", 0));
            // FILETIME exceeds JavaScript's lossless integer range: host supplies decimal text.
            if (auto value = item.get("processBirthFiletime"); value && value->is_str())
                l.process_birth_filetime = item.u64("processBirthFiletime", 0);
            l.hmonitor = item.u64("hmonitor", 0);
            l.monitor_device = item.str("monitorDevice");
            l.monitor_rect.left = LONG(std::clamp<int64_t>(item.i64("monitorLeft"), LONG_MIN, LONG_MAX));
            l.monitor_rect.top = LONG(std::clamp<int64_t>(item.i64("monitorTop"), LONG_MIN, LONG_MAX));
            l.monitor_rect.right = LONG(std::clamp<int64_t>(item.i64("monitorRight"), LONG_MIN, LONG_MAX));
            l.monitor_rect.bottom = LONG(std::clamp<int64_t>(item.i64("monitorBottom"), LONG_MIN, LONG_MAX));
            l.camera_name = item.str("cameraName");
            l.camera_symbolic_link = item.str("cameraSymbolicLink");
            l.camera_index = static_cast<int>(item.i64("cameraIndex", 0));
            l.file_path = item.str("filePath");
            l.text = item.str("text");
            l.font_size = static_cast<float>(std::clamp(item.num("fontSize", 34.0), 8.0, 200.0));
            l.color_rgb = parse_hex_color(item.str("color", "#ffffff"), 0xFFFFFF);
            l.bg_box = item.flag("bg", true);
            l.loop = item.flag("loop", true);
            l.muted = item.flag("muted", true);
            l.playing = item.flag("playing", true);
            l.browser_w = static_cast<int>(std::clamp<int64_t>(item.i64("browserW", 800), 64, 3840));
            l.browser_h = static_cast<int>(std::clamp<int64_t>(item.i64("browserH", 600), 64, 2160));
            l.opacity = static_cast<float>(std::clamp(item.num("opacity", 100.0) / 100.0, 0.0, 1.0));
            l.pos_x = static_cast<float>(std::clamp(item.num("posX", 0.0), -150.0, 150.0));
            l.pos_y = static_cast<float>(std::clamp(item.num("posY", 0.0), -150.0, 150.0));
            l.scale = static_cast<float>(std::clamp(item.num("scale", 100.0), 1.0, 400.0));
            l.crop_l = static_cast<float>(std::clamp(item.num("cropL", 0.0), 0.0, 90.0));
            l.crop_r = static_cast<float>(std::clamp(item.num("cropR", 0.0), 0.0, 90.0));
            l.crop_t = static_cast<float>(std::clamp(item.num("cropT", 0.0), 0.0, 90.0));
            l.crop_b = static_cast<float>(std::clamp(item.num("cropB", 0.0), 0.0, 90.0));
            if (l.crop_l + l.crop_r > 95.0f) { float s = 95.0f / (l.crop_l + l.crop_r); l.crop_l *= s; l.crop_r *= s; }
            if (l.crop_t + l.crop_b > 95.0f) { float s = 95.0f / (l.crop_t + l.crop_b); l.crop_t *= s; l.crop_b *= s; }
            l.fit_mode = item.str("fitMode", "contain");
            if (l.fit_mode != "cover" && l.fit_mode != "fill") l.fit_mode = "contain";
            l.capture_cursor = item.flag("captureCursor", true);
            l.show_border = item.flag("showBorder", false);
            l.browser_url = item.str("url");
            l.name = item.str("name");
            l.scale_y = static_cast<float>(std::clamp(item.num("scaleY", 0.0), 0.0, 400.0));
            l.rotation = static_cast<float>(std::clamp(item.num("rotation", 0.0), -360.0, 360.0));
            l.flip_h = item.flag("flipH", false);
            l.flip_v = item.flag("flipV", false);
            l.sharp = item.flag("sharp", false);
            l.blend = static_cast<int>(std::clamp<int64_t>(item.i64("blend", 0), 0, 5));
            l.brightness = static_cast<float>(std::clamp(item.num("brightness", 0.0), -100.0, 100.0));
            l.contrast = static_cast<float>(std::clamp(item.num("contrast", 0.0), -100.0, 100.0));
            l.saturation = static_cast<float>(std::clamp(item.num("saturation", 0.0), -100.0, 100.0));
            p.layers.push_back(std::move(l));
        }
    }
    return p;
}

inline std::vector<AudioChannelPlan> parse_audio_plan(const Json& j) {
    std::vector<AudioChannelPlan> out;
    if (auto arr = j.get("channels"); arr && arr->is_arr()) {
        std::unordered_set<std::string> seen;
        for (auto& item : arr->arr) {
            if (out.size() >= 8) break;
            if (!item.is_obj()) continue;
            AudioChannelPlan c;
            c.id = item.str("id");
            c.endpoint_id = item.str("endpoint");
            c.label = item.str("label", "Audio");
            c.flow = item.str("flow", "render");
            if (c.flow != "capture") c.flow = "render";
            c.gain_db = static_cast<float>(std::clamp(item.num("gainDb", 0.0), -60.0, 12.0));
            c.muted = item.flag("muted", false);
            c.filter = int(std::clamp<int64_t>(item.i64("filter", 0), 0, 2));
            c.enabled = item.flag("enabled", true);
            if (c.endpoint_id.empty() || !seen.insert(c.endpoint_id).second) continue;
            out.push_back(std::move(c));
        }
    }
    return out;
}

inline uint32_t even_dim(uint32_t v, uint32_t lo = 64, uint32_t hi = 3840) {
    v = std::clamp(v, lo, hi);
    return v & ~1u;
}

} // namespace rc
