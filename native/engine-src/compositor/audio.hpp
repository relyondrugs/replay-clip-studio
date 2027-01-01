#pragma once
#include "common.hpp"
#include "noise.hpp"

namespace rc {

inline constexpr GUID StemNames = {0x2b275e5f,0x680c,0x46af,{0x94,0xdf,0xa0,0x34,0xc1,0x6f,0x51,0x32}};
inline constexpr GUID StemCount = {0x8ce4c3a7,0x0111,0x4f98,{0xa2,0x61,0xbb,0x01,0x92,0xda,0x10,0x34}};
// Keeps a mix steady: enough sound held back to ride out uneven delivery,
// and never so much that it falls behind the picture.
inline constexpr size_t kCushion = 1920, kTooFar = 48000 * 2 * 12 / 100;
struct AudioPacket {
    unsigned track=0;
    int64_t qpc_100ns = 0;
    int64_t duration_100ns = 0;
    bool solo = false; // the only device then: its own track starts with the same sound
    std::vector<uint8_t> data;
};

// Native Core Audio endpoint enumeration (no external helper process needed!)
inline std::string list_audio_devices_json() {
    HRESULT hr_co = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    std::ostringstream os;
    os << '[';
    bool first = true;
    try {
        ComPtr<IMMDeviceEnumerator> en;
        hr_check(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL, IID_PPV_ARGS(&en)), "MMDeviceEnumerator");
        for (int pass = 0; pass < 2; ++pass) {
            EDataFlow flow = (pass == 0) ? eRender : eCapture;
            const char* flow_str = (pass == 0) ? "render" : "capture";
            ComPtr<IMMDeviceCollection> col;
            if (FAILED(en->EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE, &col)) || !col) continue;
            UINT count = 0;
            col->GetCount(&count);
            for (UINT i = 0; i < count; ++i) {
                ComPtr<IMMDevice> dev;
                if (FAILED(col->Item(i, &dev)) || !dev) continue;
                LPWSTR wid = nullptr;
                if (FAILED(dev->GetId(&wid)) || !wid) continue;
                std::string id = wide_to_utf8(wid);
                CoTaskMemFree(wid);
                std::string name = id;
                ComPtr<IPropertyStore> props;
                if (SUCCEEDED(dev->OpenPropertyStore(STGM_READ, &props)) && props) {
                    PROPVARIANT var{};
                    PropVariantInit(&var);
                    if (SUCCEEDED(props->GetValue(PKEY_Device_FriendlyName, &var)) && var.vt == VT_LPWSTR && var.pwszVal) {
                        name = wide_to_utf8(var.pwszVal);
                    }
                    PropVariantClear(&var);
                }
                if (!first) os << ',';
                first = false;
                os << "{\"flow\":\"" << flow_str << "\",\"endpoint\":" << json_escape(id)
                   << ",\"name\":" << json_escape(name) << '}';
            }
        }
    } catch (...) {}
    os << ']';
    if (SUCCEEDED(hr_co)) CoUninitialize();
    return os.str();
}

// Native Media Foundation camera enumeration (keeps camera LED completely OFF!)
inline std::string list_cameras_json() {
    HRESULT hr_co = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    std::ostringstream os;
    os << '[';
    bool first = true;
    try {
        ComPtr<IMFAttributes> attr;
        hr_check(MFCreateAttributes(&attr, 1), "cam attr");
        hr_check(attr->SetGUID(MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID), "vidcap");
        IMFActivate** devs = nullptr;
        UINT32 count = 0;
        if (SUCCEEDED(MFEnumDeviceSources(attr.Get(), &devs, &count)) && devs) {
            for (UINT32 i = 0; i < count; ++i) {
                wchar_t* fname = nullptr;
                UINT32 flen = 0;
                std::string name = "Camera " + std::to_string(i + 1);
                if (SUCCEEDED(devs[i]->GetAllocatedString(MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &fname, &flen)) && fname) {
                    name = wide_to_utf8(fname);
                    CoTaskMemFree(fname);
                }
                if (!first) os << ',';
                first = false;
                os << "{\"id\":" << i << ",\"title\":" << json_escape(name) << '}';
                devs[i]->Release();
            }
            CoTaskMemFree(devs);
        }
    } catch (...) {}
    os << ']';
    if (SUCCEEDED(hr_co)) CoUninitialize();
    return os.str();
}

// Device position is in source frames; WASAPI QPC is already in 100ns units.
// This watchdog detects loss of clock agreement; it is not a drift compensator.
// Sparse loopback during silence is normal and must not itself trigger a fault.
class AudioClockWatchdog {
    uint64_t first_dev=0, last_dev=0, first_qpc=0, last_qpc=0;
    int64_t bad_since=0;
    bool have_clock=false;
public:
    const char* observe(uint64_t dev, uint64_t qpc, uint32_t rate, DWORD flags,
                        bool loopback, int64_t arrival_qpc) {
        constexpr uint64_t kMinWindow = 10ULL * 10000000;
        constexpr long double kMaxDrift = 800000.0L; // 80ms cumulative clock mismatch
        if (!rate || (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) || qpc==0) {
            if (!bad_since) bad_since=arrival_qpc;
            else if (arrival_qpc-bad_since >= 10000000LL)
                return "Audio device timestamps are invalid for over one second.";
            return nullptr;
        }
        bad_since=0;
        if (!have_clock) {
            first_dev=last_dev=dev; first_qpc=last_qpc=qpc; have_clock=true;
            return nullptr; // initial discontinuity is normal after Start()
        }
        if (qpc<last_qpc || dev<last_dev)
            return "Audio device clock moved backwards.";
        // Windows loopback may stop producing packets while its render stream is silent.
        // Reset the baseline on a discontinuity after a substantial idle gap.
        if (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) {
            if (loopback && qpc-last_qpc > 2500000ULL) {
                first_dev=last_dev=dev; first_qpc=last_qpc=qpc;
                return nullptr;
            }
            return "Audio device reported a capture discontinuity.";
        }
        const auto elapsed = qpc-first_qpc;
        if (elapsed>=kMinWindow) {
            const long double device_elapsed =
                static_cast<long double>(dev-first_dev)*10000000.0L/rate;
            if (std::fabs(device_elapsed-static_cast<long double>(elapsed))>kMaxDrift)
                return "Audio device clock drift exceeded 80 ms; capture stopped to protect sync.";
        }
        last_dev=dev; last_qpc=qpc;
        return nullptr;
    }
};

// The process whose window is being captured; what "app:@game" listens to.
inline std::atomic<uint32_t>& game_process() { static std::atomic<uint32_t> pid{0}; return pid; }

// One program's sound, without the rest of the PC. "app:discord.exe" is whichever Discord is
// open, "app:@game" the game being captured. Nothing else is opened when it is not running.
inline constexpr const char* kApp = "app:";
inline bool is_app(const std::string& id) { return id.rfind(kApp, 0) == 0; }
inline uint32_t app_process(const std::string& id) {
    const std::string want = id.substr(4);
    if (want == "@game") return game_process().load();
    const std::wstring name = utf8_to_wide(want);
    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE) return 0;
    std::unordered_map<uint32_t, uint32_t> same; // process and its parent
    PROCESSENTRY32W e{}; e.dwSize = sizeof e;
    for (BOOL ok = Process32FirstW(snap, &e); ok; ok = Process32NextW(snap, &e))
        if (CompareStringOrdinal(e.szExeFile, -1, name.c_str(), -1, TRUE) == CSTR_EQUAL) same.emplace(e.th32ProcessID, e.th32ParentProcessID);
    CloseHandle(snap);
    // The one that started the others; its whole family is heard.
    uint32_t best = 0; size_t most = 0;
    for (const auto& [pid, parent] : same) {
        if (same.count(parent)) continue;
        size_t kids = 1;
        for (const auto& [p, q] : same) kids += q == pid;
        if (kids > most) { most = kids; best = pid; }
    }
    return best;
}
class AppSound : public Microsoft::WRL::RuntimeClass<Microsoft::WRL::RuntimeClassFlags<Microsoft::WRL::ClassicCom>,
                     Microsoft::WRL::FtmBase, IActivateAudioInterfaceCompletionHandler> {
    HANDLE done = CreateEventW(nullptr, TRUE, FALSE, nullptr);
public:
    ~AppSound() { CloseHandle(done); }
    STDMETHOD(ActivateCompleted)(IActivateAudioInterfaceAsyncOperation*) override { SetEvent(done); return S_OK; }
    static ComPtr<IAudioClient> open(uint32_t pid) {
        AUDIOCLIENT_ACTIVATION_PARAMS params{};
        params.ActivationType = AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK;
        params.ProcessLoopbackParams.TargetProcessId = pid;
        params.ProcessLoopbackParams.ProcessLoopbackMode = PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE;
        PROPVARIANT v{}; v.vt = VT_BLOB;
        v.blob.cbSize = sizeof params; v.blob.pBlobData = reinterpret_cast<BYTE*>(&params);
        auto handler = Microsoft::WRL::Make<AppSound>();
        ComPtr<IActivateAudioInterfaceAsyncOperation> op;
        hr_check(ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, __uuidof(IAudioClient), &v, handler.Get(), &op), "Listen to one program");
        if (WaitForSingleObject(handler->done, 5000) != WAIT_OBJECT_0) throw std::runtime_error("Windows did not open that program's sound.");
        HRESULT hr = E_FAIL; ComPtr<IUnknown> got; ComPtr<IAudioClient> client;
        hr_check(op->GetActivateResult(&hr, &got), "Program sound result");
        hr_check(hr, "Program sound");
        hr_check(got.As(&client), "Program sound client");
        return client;
    }
};

// Single WASAPI endpoint reader (render loopback OR capture mic), never falls back!
class WasapiEndpoint {
    AudioChannelPlan plan;
    std::atomic<float> gain_lin{1.0f};
    std::atomic<bool> muted{false};
    std::atomic<int> filter{0};
    std::atomic<bool> running{false};
    std::atomic<bool> lost{false};
    std::atomic<bool> feed_encoder{false};
    std::atomic<bool> client_started{false};
    std::atomic<uint64_t> feed_epoch{1};
    std::mutex err_mu;
    std::string err_str;

    // Metering: the loudest sample per side since the last time someone looked, so no
    // short peak is missed however often that is. The window does the falling.
    std::mutex meter_mu;
    float fresh[2] = {0.0f, 0.0f}, shown[2] = {0.0f, 0.0f}, block_rms = 0.0f, hold = 0.0f;
    bool got = false, clip_seen = false;
    int64_t last_packet = 0, hold_until = 0, clip_until = 0;

    std::thread worker;
    std::mutex pcm_mu;
    std::deque<float> pcm_ring; // interleaved stereo 48kHz float32
    bool filling = true; int held_back = 0; // guarded by pcm_mu
    size_t spare = SIZE_MAX; int looks = 0; // least sound left over lately; guarded by pcm_mu
    static constexpr size_t kMaxRingSamples = 48000 * 2 * 2;
    void set_failure(std::string reason) {
        { std::lock_guard<std::mutex> lk(err_mu); err_str=std::move(reason); }
        lost.store(true);
    }

    static float db_to_lin(float db) {
        if (db <= -59.5f) return 0.0f;
        return std::pow(10.0f, db / 20.0f);
    }
    static float lin_to_db(float lin) {
        if (lin <= 0.0001f) return -60.0f;
        return std::clamp(20.0f * std::log10(lin), -60.0f, 6.0f);
    }

    void update_meters_from_block(const float* samples, size_t count) {
        double sum = 0.0;
        float side[2] = {0.0f, 0.0f}; // interleaved stereo
        for (size_t i = 0; i < count; ++i) {
            const float a = std::fabs(samples[i]);
            if (a > side[i & 1]) side[i & 1] = a;
            sum += double(a) * double(a);
        }
        std::lock_guard<std::mutex> lk(meter_mu);
        for (int c = 0; c < 2; ++c) fresh[c] = std::max(fresh[c], side[c]);
        block_rms = count ? float(std::sqrt(sum / double(count))) : 0.0f;
        clip_seen |= std::max(side[0], side[1]) >= 0.994f;
        got = true;
        last_packet = qpc_100ns();
    }

    // A device that stops (unplugged, format changed, driver restarted) is silent on
    // its own track until the very same device works again. Nothing else is opened.
    void run_loop() {
        while (running.load()) {
            const auto began = std::chrono::steady_clock::now();
            run_once();
            for (int i = 0; i < 25 && running.load(); ++i) {
                if (i == 0 && std::chrono::steady_clock::now() - began > std::chrono::seconds(30)) i = 20;
                std::this_thread::sleep_for(std::chrono::milliseconds(40));
            }
        }
    }
#ifdef RCS_STEM_TEST
    // Made-up sound: 100 ms beeps every half second. "test-late" also stalls now and
    // then and starts with a backlog, as a busy device does. No device is opened.
    void run_once() {
        TimedThread timed(L"Audio");
        client_started.store(true); lost.store(false);
        const int64_t t0 = qpc_100ns(); int64_t n = 0;
        const bool late = plan.endpoint_id == "test-late";
        while (running.load()) {
            const int64_t behind = (qpc_100ns() - t0) / 100000 - n;
            if (behind <= 0) { std::this_thread::sleep_for(std::chrono::milliseconds(2)); continue; }
            if (late && n % 300 == 299) std::this_thread::sleep_for(std::chrono::milliseconds(70));
            std::vector<float> tmp(960);
            const float loud = (n % 50) < 10 ? 0.5f : 0.0f;
            for (int i = 0; i < 480; ++i)
                tmp[i * 2] = tmp[i * 2 + 1] = loud * gain_lin.load() * float(sin((n * 480 + i) * 6.28318530718 * 440 / 48000));
            ++n;
            update_meters_from_block(tmp.data(), tmp.size());
            std::lock_guard<std::mutex> lk(pcm_mu);
            if (feed_encoder.load()) {
                if (late && !primed) { primed = true; pcm_ring.insert(pcm_ring.end(), 8640, 0.0f); }
                pcm_ring.insert(pcm_ring.end(), tmp.begin(), tmp.end());
            }
        }
        client_started.store(false);
    }
    bool primed = false;
public:
    size_t waiting() { std::lock_guard<std::mutex> lk(pcm_mu); return pcm_ring.size() / 96; }
private:
#else
    void run_once() {
        TimedThread timed(L"Audio");
        HRESULT hr_co = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
        HANDLE ev = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        struct Program { HANDLE h = nullptr; ~Program() { if (h) CloseHandle(h); } } program;
        try {
            ComPtr<IAudioClient> client;
            WAVEFORMATEX* wfx = nullptr;
            const bool app = is_app(plan.endpoint_id);
            const bool game = app && plan.endpoint_id == "app:@game";
            const uint32_t pid = app ? app_process(plan.endpoint_id) : 0;
            if (app) {
                if (!pid) throw std::runtime_error("Not open");
                program.h = OpenProcess(SYNCHRONIZE, FALSE, pid);
                if (program.h && WaitForSingleObject(program.h, 0) == WAIT_OBJECT_0) throw std::runtime_error("Not open");
                client = AppSound::open(pid);
                wfx = static_cast<WAVEFORMATEX*>(CoTaskMemAlloc(sizeof(WAVEFORMATEX)));
                if (!wfx) throw std::bad_alloc();
                *wfx = WAVEFORMATEX{ WAVE_FORMAT_IEEE_FLOAT, 2, 48000, 48000 * 8, 8, 32, 0 };
            } else {
                ComPtr<IMMDeviceEnumerator> en;
                hr_check(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL, IID_PPV_ARGS(&en)), "MMDeviceEnumerator");
                ComPtr<IMMDevice> dev;
                hr_check(en->GetDevice(utf8_to_wide(plan.endpoint_id).c_str(), &dev), "GetDevice");
                hr_check(dev->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr, reinterpret_cast<void**>(client.GetAddressOf())), "Activate IAudioClient");
                hr_check(client->GetMixFormat(&wfx), "GetMixFormat");
            }
            struct WfxFree { WAVEFORMATEX* p; ~WfxFree() { if (p) CoTaskMemFree(p); } } wfree{wfx};

            bool is_float = (wfx->wFormatTag == WAVE_FORMAT_IEEE_FLOAT);
            bool is_pcm16 = (wfx->wFormatTag == WAVE_FORMAT_PCM && wfx->wBitsPerSample == 16);
            bool is_pcm24 = (wfx->wFormatTag == WAVE_FORMAT_PCM && wfx->wBitsPerSample == 24);
            bool is_pcm32 = (wfx->wFormatTag == WAVE_FORMAT_PCM && wfx->wBitsPerSample == 32);
            if (wfx->wFormatTag == WAVE_FORMAT_EXTENSIBLE) {
                auto* ext = reinterpret_cast<WAVEFORMATEXTENSIBLE*>(wfx);
                if (ext->SubFormat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT) is_float = true;
                else if (ext->SubFormat == KSDATAFORMAT_SUBTYPE_PCM) {
                    is_pcm16 = (wfx->wBitsPerSample == 16);
                    is_pcm24 = (wfx->wBitsPerSample == 24);
                    is_pcm32 = (wfx->wBitsPerSample == 32);
                }
            }
            if (!is_float && !is_pcm16 && !is_pcm24 && !is_pcm32) {
                throw std::runtime_error("Unsupported WASAPI mix format.");
            }

            DWORD flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            if (plan.flow == "render") flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            // Room for a busy moment, such as a game loading. Sound still arrives every
            // 10 ms, so this adds no delay.
            REFERENCE_TIME buf_dur = 2000000;
            hr_check(client->Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buf_dur, 0, wfx, nullptr), "IAudioClient::Initialize");
            hr_check(client->SetEventHandle(ev), "SetEventHandle");

            ComPtr<IAudioCaptureClient> cap;
            hr_check(client->GetService(IID_PPV_ARGS(&cap)), "IAudioCaptureClient");
            hr_check(client->Start(), "IAudioClient::Start");
            client_started.store(true);
            { std::lock_guard<std::mutex> lk(err_mu); err_str.clear(); }
            lost.store(false);

            const uint32_t src_rate = wfx->nSamplesPerSec;
            const uint32_t src_ch = std::max<uint32_t>(1, wfx->nChannels);
            double resample_acc = 0.0;
            float prev_l = 0.0f, prev_r = 0.0f;
            std::vector<float> tmp;
            AudioClockWatchdog clock_watch;
            uint64_t clock_epoch=0;
            std::unique_ptr<NoiseFilter> quieter;
            int program_look = 0;

            while (running.load()) {
                DWORD wait_res = WaitForSingleObject(ev, 20);
                if (!running.load()) break;
                if (app && ++program_look >= 25) {
                    program_look = 0;
                    if (program.h && WaitForSingleObject(program.h, 0) == WAIT_OBJECT_0) throw std::runtime_error("Not open");
                    if (game && game_process().load() != pid) break; // another game was chosen
                }
                const int filter_now = filter.load();
                if (!filter_now) quieter.reset();
                else if (!quieter || quieter->strength() != filter_now) quieter = std::make_unique<NoiseFilter>(filter_now);
                UINT32 pkt_frames = 0;
                HRESULT hr = cap->GetNextPacketSize(&pkt_frames);
                if (hr == AUDCLNT_E_DEVICE_INVALIDATED) throw std::runtime_error("Audio device disconnected.");
                hr_check(hr, "IAudioCaptureClient::GetNextPacketSize");
                if (pkt_frames == 0) {
                    (void)wait_res;
                    continue;
                }

                while (pkt_frames > 0 && running.load()) {
                    BYTE* data = nullptr;
                    UINT32 frames = 0;
                    DWORD buf_flags = 0;
                    UINT64 dev_pos = 0, qpc_pos = 0;
                    const auto packet_epoch=feed_epoch.load();
                    hr = cap->GetBuffer(&data, &frames, &buf_flags, &dev_pos, &qpc_pos);
                    if (hr == AUDCLNT_E_DEVICE_INVALIDATED) throw std::runtime_error("Audio device disconnected.");
                    hr_check(hr, "IAudioCaptureClient::GetBuffer");
                    if (!frames) break;

                    bool silent = (buf_flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0;
                    tmp.clear();
                    tmp.reserve(size_t(frames) * 2 + 16);

                    const float volume = muted.load() ? 0.0f : gain_lin.load();
                    const float g = quieter ? 1.0f : volume; // the filter has to hear the room as it is
                    for (UINT32 f = 0; f < frames; ++f) {
                        float l = 0.0f, r = 0.0f;
                        if (!silent && data) {
                            if (is_float) {
                                const float* fp = reinterpret_cast<const float*>(data) + size_t(f) * src_ch;
                                l = fp[0];
                                r = (src_ch >= 2) ? fp[1] : fp[0];
                                if (src_ch > 2) {
                                    float c = fp[2] * 0.707f;
                                    l = (l + c) * 0.75f;
                                    r = (r + c) * 0.75f;
                                }
                            } else if (is_pcm16) {
                                const int16_t* ip = reinterpret_cast<const int16_t*>(data) + size_t(f) * src_ch;
                                l = ip[0] / 32768.0f;
                                r = ((src_ch >= 2) ? ip[1] : ip[0]) / 32768.0f;
                            } else if (is_pcm24) {
                                const uint8_t* bp = data + size_t(f) * src_ch * 3;
                                auto read24 = [](const uint8_t* p) {
                                    int32_t v = (int32_t(p[0]) | (int32_t(p[1]) << 8) | (int32_t(p[2]) << 16));
                                    if (v & 0x800000) v |= ~0xFFFFFF;
                                    return v / 8388608.0f;
                                };
                                l = read24(bp);
                                r = (src_ch >= 2) ? read24(bp + 3) : l;
                            } else if (is_pcm32) {
                                const int32_t* ip = reinterpret_cast<const int32_t*>(data) + size_t(f) * src_ch;
                                l = float(double(ip[0]) / 2147483648.0);
                                r = float(double((src_ch >= 2) ? ip[1] : ip[0]) / 2147483648.0);
                            }
                        }
                        l *= g;
                        r *= g;
                        if (src_rate == 48000) {
                            tmp.push_back(l);
                            tmp.push_back(r);
                        } else {
                            const double step = double(src_rate) / 48000.0;
                            while (resample_acc < 1.0) {
                                float t = float(resample_acc);
                                tmp.push_back(prev_l + (l - prev_l) * t);
                                tmp.push_back(prev_r + (r - prev_r) * t);
                                resample_acc += step;
                            }
                            resample_acc -= 1.0;
                        }
                        prev_l = l;
                        prev_r = r;
                    }
                    hr_check(cap->ReleaseBuffer(frames), "IAudioCaptureClient::ReleaseBuffer");

                    if (quieter && !tmp.empty()) {
                        quieter->run(tmp.data(), tmp.size() / 2);
                        for (float& x : tmp) x *= volume;
                    }
                    if (!tmp.empty()) {
                        update_meters_from_block(tmp.data(), tmp.size());
                        if (feed_encoder.load()) {
                            std::lock_guard<std::mutex> lk(pcm_mu);
                            // A mute/arm transition may have happened during packet conversion.
                            // Drop the old-generation packet rather than reinserting private audio.
                            if (feed_encoder.load() && packet_epoch==feed_epoch.load()) {
                                if (clock_epoch!=packet_epoch) {
                                    clock_watch=AudioClockWatchdog{};
                                    clock_epoch=packet_epoch;
                                }
                                // A gap or jump only restarts the clock check; the mixer keeps time.
                                if (clock_watch.observe(dev_pos,qpc_pos,src_rate,buf_flags,
                                        plan.flow=="render",qpc_100ns()))
                                    clock_watch=AudioClockWatchdog{};
                                if (tmp.size()>kMaxRingSamples) tmp.resize(kMaxRingSamples);
                                const size_t room=kMaxRingSamples-pcm_ring.size();
                                if (tmp.size()>room)
                                    pcm_ring.erase(pcm_ring.begin(),pcm_ring.begin()+(tmp.size()-room));
                                if (muted.load()) std::fill(tmp.begin(),tmp.end(),0.f);
                                pcm_ring.insert(pcm_ring.end(),tmp.begin(),tmp.end());
                            }
                        }
                    }
                    pkt_frames = 0;
                    hr_check(cap->GetNextPacketSize(&pkt_frames), "IAudioCaptureClient::GetNextPacketSize");
                }
            }
            client->Stop();
        } catch (const std::exception& e) {
            set_failure(e.what());
        } catch (...) {
            set_failure("Unknown WASAPI capture failure.");
        }
        client_started.store(false);
        if (ev) CloseHandle(ev);
        if (SUCCEEDED(hr_co)) CoUninitialize();
    }
#endif

public:
    explicit WasapiEndpoint(const AudioChannelPlan& p, bool encode_on) : plan(p) {
        gain_lin.store(db_to_lin(p.gain_db));
        muted.store(p.muted);
        filter.store(p.filter);
        feed_encoder.store(encode_on);
        running.store(true);
        worker = std::thread([this] { run_loop(); });
    }
    ~WasapiEndpoint() { stop(); }

    void update(const AudioChannelPlan& p, bool encode_on) {
        plan.id = p.id;
        std::lock_guard<std::mutex> lk(pcm_mu);
        gain_lin.store(db_to_lin(p.gain_db));
        filter.store(p.filter);
        if (muted.load()!=p.muted || feed_encoder.load()!=encode_on) {
            pcm_ring.clear();
            feed_epoch.fetch_add(1);
        }
        muted.store(p.muted);
        feed_encoder.store(encode_on);
    }

    void set_encode_active(bool on) {
        std::lock_guard<std::mutex> lk(pcm_mu);
        if (feed_encoder.load()!=on) {
            pcm_ring.clear();
            feed_epoch.fetch_add(1);
        }
        feed_encoder.store(on);
    }

    bool ready() const { return client_started.load() && !failed(); }
    bool failed() const { return lost.load(); }
    std::string failure() {
        if (!failed()) return {};
        std::lock_guard<std::mutex> lk(err_mu);
        return err_str;
    }

    // on_time is false while the mixer catches up after a stall.
    void add_into(float* mix, size_t n_frames, bool on_time = true) {
        std::lock_guard<std::mutex> lk(pcm_mu);
        size_t need = n_frames * 2;
        if (on_time && pcm_ring.size() > kTooFar)
            pcm_ring.erase(pcm_ring.begin(), pcm_ring.begin() + (pcm_ring.size() - kCushion * 2));
        if (filling) {
            if (pcm_ring.empty()) { held_back = 0; return; }
            if (pcm_ring.size() < kCushion && ++held_back < 5) return;
            filling = false;
        }
        // Sound that is always left over is only delay. Take it out with a short blend.
        spare = std::min(spare, pcm_ring.size() > need ? pcm_ring.size() - need : 0);
        if (++looks >= 100) {
            const size_t late = spare, blend = 480;
            spare = SIZE_MAX; looks = 0;
            if (late > kCushion * 2 && late != SIZE_MAX) {
                const size_t extra = (late - kCushion) & ~size_t(1);
                if (pcm_ring.size() >= extra + blend) {
                    for (size_t i = 0; i < blend; ++i) {
                        const float t = float(i / 2) / float(blend / 2);
                        pcm_ring[i + extra] = pcm_ring[i] * (1 - t) + pcm_ring[i + extra] * t;
                    }
                    pcm_ring.erase(pcm_ring.begin(), pcm_ring.begin() + extra);
                }
            }
        }
        if (pcm_ring.size() < need) { filling = true; held_back = 0; spare = SIZE_MAX; looks = 0; }
        size_t avail = std::min(need, pcm_ring.size());
        if (!muted.load()) for (size_t i = 0; i < avail; ++i) mix[i] += pcm_ring[i];
        for (size_t i = 0; i < avail; ++i) pcm_ring.pop_front();
    }

    AudioLevel level() {
        AudioLevel l;
        l.id = plan.id;
        l.endpoint_id = plan.endpoint_id;
        {
            std::lock_guard<std::mutex> lk(meter_mu);
            const int64_t now = qpc_100ns();
            if (got) {
                for (int c = 0; c < 2; ++c) { shown[c] = fresh[c]; fresh[c] = 0.0f; }
                got = false;
            } else if (now - last_packet > 600000) { // nothing for 60 ms: it is quiet
                shown[0] = shown[1] = block_rms = 0.0f;
            }
            if (muted.load()) shown[0] = shown[1] = block_rms = 0.0f;
            const float peak = std::max(shown[0], shown[1]);
            if (peak >= hold || now >= hold_until) { hold = peak; hold_until = now + 15000000; }
            if (clip_seen) { clip_until = now + 9000000; clip_seen = false; }
            l.rms_dbfs = lin_to_db(block_rms);
            l.peak_dbfs = lin_to_db(peak);
            l.peak_hold_dbfs = lin_to_db(hold);
            for (int c = 0; c < 2; ++c) l.side_dbfs[c] = lin_to_db(shown[c]);
            l.clipping = now < clip_until && !muted.load();
        }
        l.lost = lost.load();
        std::lock_guard<std::mutex> lk(err_mu);
        l.error = err_str;
        return l;
    }

    void stop() {
        running.store(false);
        if (worker.joinable()) worker.join();
    }
};

// Track identity/order is frozen for the duration of an explicit replay/recording session.
inline bool same_audio_topology(const std::vector<AudioChannelPlan>& a,
                                const std::vector<AudioChannelPlan>& b) {
    auto ai=a.begin(), bi=b.begin();
    for(;;) {
        while(ai!=a.end() && !ai->enabled) ++ai;
        while(bi!=b.end() && !bi->enabled) ++bi;
        if(ai==a.end() || bi==b.end()) return ai==a.end() && bi==b.end();
        if(ai->endpoint_id!=bi->endpoint_id || ai->id!=bi->id ||
           ai->flow!=bi->flow || ai->label!=bi->label) return false;
        ++ai; ++bi;
    }
}

// The same tracks in the same order, perhaps with new ones after them.
inline bool only_adds_audio(const std::vector<AudioChannelPlan>& a, std::vector<AudioChannelPlan> b) {
    const auto on=[](const AudioChannelPlan& c){return c.enabled;};
    size_t left=size_t(std::count_if(a.begin(),a.end(),on));
    auto end=b.begin();
    for(;left && end!=b.end();++end) if(on(*end)) --left;
    b.erase(end,b.end());
    return !left && same_audio_topology(a,b);
}

// Audio endpoints are opened by explicit start_encoding (Arm/Record), or by watch() for the
// meters of devices the person added. Never by settings/scene restore.
class AudioEngine {
    std::mutex mu;
    std::unordered_map<std::string, std::unique_ptr<WasapiEndpoint>> endpoints;
    // Open only for the meters, while the window shows them and nothing records.
    std::unordered_map<std::string, std::unique_ptr<WasapiEndpoint>> watching;
    std::vector<AudioChannelPlan> active_routes;
    bool session_active=false; // guarded by mu; remains active through failure/stop teardown
    std::atomic<bool> mixer_ready{false};
    std::atomic<bool> encode_running{false};
    std::atomic<bool> encode_failed{false};
    mutable std::mutex failure_mu;
    std::string failure_message;

    void set_failure(std::string reason) {
        { std::lock_guard<std::mutex> lk(failure_mu); failure_message=std::move(reason); }
        encode_failed.store(true);
        encode_running.store(false);
    }
    std::thread mix_thread;
    std::function<void(AudioPacket&&)> on_packet;

    ComPtr<IMFMediaType> aac_out_type;
    std::vector<uint8_t> aac_silence; // guarded by type_mu, like the type
    std::atomic<uint32_t> type_no{0};
    std::mutex type_mu;

    static ComPtr<IMFTransform> make_aac() {
        MFT_REGISTER_TYPE_INFO out_info{ MFMediaType_Audio, MFAudioFormat_AAC };
        IMFActivate** acts = nullptr;
        UINT32 count = 0;
        hr_check(MFTEnumEx(MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            nullptr, &out_info, &acts, &count), "MFTEnumEx AAC");
        struct Activations {
            IMFActivate** p; UINT32 count;
            ~Activations() { if (p) { for (UINT32 i=0;i<count;++i) p[i]->Release(); CoTaskMemFree(p); } }
        } owned_acts{acts,count};
        if (!count) throw std::runtime_error("AAC audio encoder unavailable.");
        ComPtr<IMFTransform> enc;
        hr_check(acts[0]->ActivateObject(IID_PPV_ARGS(&enc)), "Activate AAC");

        ComPtr<IMFMediaType> in_type;
        hr_check(MFCreateMediaType(&in_type), "in_type");
        hr_check(in_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Audio), "major");
        hr_check(in_type->SetGUID(MF_MT_SUBTYPE, MFAudioFormat_PCM), "pcm");
        hr_check(in_type->SetUINT32(MF_MT_AUDIO_NUM_CHANNELS, 2), "ch");
        hr_check(in_type->SetUINT32(MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000), "rate");
        hr_check(in_type->SetUINT32(MF_MT_AUDIO_BITS_PER_SAMPLE, 16), "bits");
        hr_check(in_type->SetUINT32(MF_MT_AUDIO_BLOCK_ALIGNMENT, 4), "align");
        hr_check(in_type->SetUINT32(MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 48000 * 4), "bps");
        hr_check(enc->SetInputType(0, in_type.Get(), 0), "AAC SetInputType");

        ComPtr<IMFMediaType> out_type;
        hr_check(MFCreateMediaType(&out_type), "out_type");
        hr_check(out_type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Audio), "major");
        hr_check(out_type->SetGUID(MF_MT_SUBTYPE, MFAudioFormat_AAC), "aac");
        hr_check(out_type->SetUINT32(MF_MT_AUDIO_NUM_CHANNELS, 2), "ch");
        hr_check(out_type->SetUINT32(MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000), "rate");
        hr_check(out_type->SetUINT32(MF_MT_AUDIO_BITS_PER_SAMPLE, 16), "bits");
        hr_check(out_type->SetUINT32(MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24000), "192kbps");
        hr_check(out_type->SetUINT32(MF_MT_AAC_PAYLOAD_TYPE, 0), "raw aac");
        hr_check(out_type->SetUINT32(MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29), "aac-lc");
        hr_check(enc->SetOutputType(0, out_type.Get(), 0), "AAC SetOutputType");

        hr_check(enc->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0), "AAC begin");
        hr_check(enc->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0), "AAC start");
        return enc;
    }
    // One packet of encoded silence, for the part of a clip from before a device was added.
    void keep_silence() {
        { std::lock_guard<std::mutex> lk(type_mu); if(!aac_silence.empty()) return; }
        auto enc=make_aac();
        std::vector<uint8_t> last;
        for(int i=0;i<8;++i) {
            const DWORD bytes=1024*4;
            ComPtr<IMFMediaBuffer> in; ComPtr<IMFSample> sample;
            hr_check(MFCreateMemoryBuffer(bytes,&in),"silence buffer");
            BYTE* p=nullptr; hr_check(in->Lock(&p,nullptr,nullptr),"silence lock");
            std::memset(p,0,bytes); in->Unlock(); in->SetCurrentLength(bytes);
            hr_check(MFCreateSample(&sample),"silence sample");
            sample->AddBuffer(in.Get()); sample->SetSampleTime(i*213333LL); sample->SetSampleDuration(213333);
            hr_check(enc->ProcessInput(0,sample.Get(),0),"silence input");
            for(;;) {
                MFT_OUTPUT_STREAM_INFO osi{}; hr_check(enc->GetOutputStreamInfo(0,&osi),"silence info");
                ComPtr<IMFSample> out; ComPtr<IMFMediaBuffer> ob; MFT_OUTPUT_DATA_BUFFER odb{};
                if(!(osi.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES)) {
                    hr_check(MFCreateSample(&out),"silence output");
                    hr_check(MFCreateMemoryBuffer(std::max<DWORD>(osi.cbSize,4096),&ob),"silence output buffer");
                    out->AddBuffer(ob.Get()); odb.pSample=out.Get();
                }
                DWORD status=0; const HRESULT hr=enc->ProcessOutput(0,1,&odb,&status);
                if(odb.pEvents) odb.pEvents->Release();
                if(odb.pSample && odb.pSample!=out.Get()) out.Attach(odb.pSample);
                if(hr==MF_E_TRANSFORM_NEED_MORE_INPUT) break;
                hr_check(hr,"encode silence");
                ComPtr<IMFMediaBuffer> cb; hr_check(out->ConvertToContiguousBuffer(&cb),"silence bytes");
                BYTE* q=nullptr; DWORD n=0;
                if(SUCCEEDED(cb->Lock(&q,nullptr,&n))) { if(n) last.assign(q,q+n); cb->Unlock(); }
            }
        }
        if(last.empty()) throw std::runtime_error("The sound encoder returned nothing for silence.");
        std::lock_guard<std::mutex> lk(type_mu);
        aac_silence=std::move(last);
    }
    // A new object each time: clips being written keep the one they started with.
    void publish_type(IMFTransform* enc, unsigned tracks, const std::vector<AudioChannelPlan>& routes) {
        ComPtr<IMFMediaType> now;
        hr_check(enc->GetOutputCurrentType(0,&now),"GetOutputCurrentType AAC");
        std::string labels="[";
        for(auto& r:routes){if(labels.size()>1)labels+=","; labels+=json_escape(r.label);}
        labels+="]";
        ComPtr<IMFMediaType> own;
        hr_check(MFCreateMediaType(&own),"AAC type");
        hr_check(now->CopyAllItems(own.Get()),"copy AAC type");
        hr_check(own->SetUINT32(StemCount,tracks),"AAC stem count");
        hr_check(own->SetBlob(StemNames,reinterpret_cast<const BYTE*>(labels.data()),UINT32(labels.size())),"AAC stem names");
        std::lock_guard<std::mutex> lk(type_mu);
        aac_out_type=own;
        ++type_no;
    }

    void run_mixer(std::vector<AudioChannelPlan> routes, bool late) {
        TimedThread timed(L"Audio");
        HRESULT hr_co = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
        try {
            // Nothing waits for the devices here: each one joins its own track as soon as
            // Windows has opened it, and a slow or silent one never holds up replay.
            unsigned tracks=routes.size()>1 ? unsigned(routes.size()+1) : 1;
            std::vector<ComPtr<IMFTransform>> encoders(tracks);
            for(auto& encoder:encoders) encoder=make_aac();
            if(late) keep_silence();
            publish_type(encoders.front().Get(),tracks,routes);
            constexpr size_t kChunkFrames = 480; // 10 ms at 48 kHz
            constexpr int64_t kChunk100ns = 100000;
            std::vector<std::vector<float>> blocks(tracks,std::vector<float>(kChunkFrames*2));
            std::vector<int16_t> mix_i16(kChunkFrames * 2);
            // Discard any setup audio; start all PCM producers and mixer together.
            // This remains FIFO, not a measured cross-device alignment guarantee.
            int64_t start_qpc = qpc_100ns();
            int64_t frame_cursor = 0;
            {
                std::lock_guard<std::mutex> lk(mu);
                if(encode_running.load()) {
                    for(auto& [k,ep]:endpoints) ep->set_encode_active(true);
                    start_qpc=qpc_100ns();
                    mixer_ready.store(true);
                }
            }

            int64_t solo_end = tracks==1 ? INT64_MAX : 0;
            while (encode_running.load()) {
                int64_t target_qpc = start_qpc + frame_cursor * kChunk100ns;
                // Devices added meanwhile get their own track from here on. Track 0 goes on unbroken.
                std::vector<AudioChannelPlan> added;
                {
                    std::lock_guard<std::mutex> lk(mu);
                    for(size_t i=routes.size();i<active_routes.size();++i) added.push_back(active_routes[i]);
                }
                if(!added.empty()) {
                    if(tracks==1) solo_end=target_qpc;
                    keep_silence();
                    routes.insert(routes.end(),added.begin(),added.end());
                    tracks=unsigned(routes.size()+1);
                    while(encoders.size()<tracks) encoders.push_back(make_aac());
                    blocks.resize(tracks,std::vector<float>(kChunkFrames*2));
                    publish_type(encoders.front().Get(),tracks,routes);
                    std::lock_guard<std::mutex> lk(mu);
                    for(auto& [k,ep]:endpoints) ep->set_encode_active(true);
                }
                int64_t now = qpc_100ns();
                if (target_qpc > now) {
                    int64_t sleep_ms = (target_qpc - now) / 10000;
                    std::this_thread::sleep_for(std::chrono::milliseconds(std::clamp<int64_t>(sleep_ms,1,8)));
                    continue;
                }
                for(auto& block:blocks)std::fill(block.begin(),block.end(),0.f);
                {
                    std::lock_guard<std::mutex> lk(mu);
                    for(size_t j=0;j<routes.size();++j){
                        auto& block=blocks[tracks==1?0:j+1];
#ifdef RCS_STEM_TEST
                        for(size_t i=0;i<kChunkFrames;i++)
                            block[i*2]=block[i*2+1]=0.18f*float(sin((frame_cursor*kChunkFrames+i)*6.28318530718*(j+1)*440/48000));
#else
                        auto it=endpoints.find(routes[j].endpoint_id);
                        if(it==endpoints.end())
                            throw std::runtime_error("Selected audio input disappeared during capture.");
                        it->second->add_into(block.data(),kChunkFrames,now-target_qpc<200000);
#endif
                        if(tracks>1)for(size_t i=0;i<block.size();++i)blocks[0][i]+=block[i];
                    }
                }
                ++frame_cursor;
                for(unsigned track=0;track<tracks;++track){
                auto& enc=encoders[track];
                auto& mix_f=blocks[track];
                for (size_t i = 0; i < mix_f.size(); ++i) {
                    float s = std::tanh(mix_f[i]);
                    mix_i16[i] = static_cast<int16_t>(std::clamp(std::lrintf(s * 32767.0f), -32768L, 32767L));
                }

                DWORD nbytes = DWORD(mix_i16.size() * sizeof(int16_t));
                ComPtr<IMFMediaBuffer> buf;
                hr_check(MFCreateMemoryBuffer(nbytes, &buf), "pcm buf");
                BYTE* dst = nullptr;
                hr_check(buf->Lock(&dst, nullptr, nullptr), "lock");
                std::memcpy(dst, mix_i16.data(), nbytes);
                hr_check(buf->Unlock(), "unlock PCM");
                hr_check(buf->SetCurrentLength(nbytes), "PCM length");

                ComPtr<IMFSample> sample;
                hr_check(MFCreateSample(&sample), "sample");
                hr_check(sample->AddBuffer(buf.Get()), "PCM sample buffer");
                hr_check(sample->SetSampleTime(target_qpc - start_qpc), "PCM sample time");
                hr_check(sample->SetSampleDuration(kChunk100ns), "PCM sample duration");
                hr_check(enc->ProcessInput(0, sample.Get(), 0),"Encode AAC input");

                for (;;) {
                    MFT_OUTPUT_STREAM_INFO osi{};
                    hr_check(enc->GetOutputStreamInfo(0, &osi), "AAC output stream info");
                    MFT_OUTPUT_DATA_BUFFER odb{};
                    ComPtr<IMFSample> out_s;
                    ComPtr<IMFMediaBuffer> out_b;
                    if (!(osi.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES)) {
                        hr_check(MFCreateSample(&out_s), "AAC output sample");
                        hr_check(MFCreateMemoryBuffer(std::max<DWORD>(osi.cbSize, 4096), &out_b), "AAC output buffer");
                        hr_check(out_s->AddBuffer(out_b.Get()), "AAC output sample buffer");
                        odb.pSample = out_s.Get();
                    }
                    DWORD status = 0;
                    HRESULT hr_out = enc->ProcessOutput(0, 1, &odb, &status);
                    if (odb.pEvents) odb.pEvents->Release();
                    ComPtr<IMFSample> got;
                    // When the transform allocates the output sample, take its existing reference.
                    if (odb.pSample && odb.pSample!=out_s.Get()) got.Attach(odb.pSample);
                    else got=out_s;
                    if (hr_out == MF_E_TRANSFORM_NEED_MORE_INPUT) break;
                    hr_check(hr_out, "Encode AAC output");
                    if (!got) throw std::runtime_error("AAC encoder returned an empty output sample.");
                    LONGLONG pts = 0, dur = 0;
                    hr_check(got->GetSampleTime(&pts), "AAC output timestamp");
                    got->GetSampleDuration(&dur);
                    ComPtr<IMFMediaBuffer> cbuf;
                    hr_check(got->ConvertToContiguousBuffer(&cbuf), "AAC output contiguous buffer");
                    if (!cbuf) throw std::runtime_error("AAC encoder returned no output buffer.");
                    BYTE* p = nullptr; DWORD len = 0;
                    hr_check(cbuf->Lock(&p, nullptr, &len), "AAC output lock");
                    // Ensure allocation failures cannot leave the MFT buffer locked.
                    struct Unlock { IMFMediaBuffer* b; ~Unlock(){ if(b)b->Unlock(); } } unlock{cbuf.Get()};
                    if (!p || !len) throw std::runtime_error("AAC encoder returned no audio bytes.");
                    AudioPacket pkt;
                    pkt.track=track;
                    pkt.qpc_100ns = start_qpc + pts;
                    pkt.solo = pkt.qpc_100ns < solo_end;
                    pkt.duration_100ns = dur > 0 ? dur : (1024LL * 10000000LL / 48000LL);
                    pkt.data.assign(p, p + len);
                    HRESULT hr_unlock=cbuf->Unlock();
                    unlock.b=nullptr;
                    hr_check(hr_unlock, "AAC output unlock");
                    if (on_packet) on_packet(std::move(pkt));
                }
            }
            }
            for(auto& enc:encoders)enc->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        } catch (const std::exception& e) {
            if (encode_running.load()) set_failure(std::string("Audio encode failed: ")+e.what());
        } catch (...) {
            if (encode_running.load()) set_failure("Unknown AAC encoding failure.");
        }
        // Close actual audio clients even on failed initialization/encoding.
        // Keep ownership outside mu while joining endpoints to avoid blocking status updates.
        mixer_ready.store(false);
        {
            decltype(endpoints) closing;
            { std::lock_guard<std::mutex> lk(mu); closing.swap(endpoints); }
            closing.clear();
        }
        if (SUCCEEDED(hr_co)) CoUninitialize();
    }

public:
    // Meters without recording. An empty list closes the devices again. Nothing that is
    // heard here is kept or passed on; only its loudness is read.
    void watch(const std::vector<AudioChannelPlan>& channels) {
        decltype(watching) closing;
        {
            std::lock_guard<std::mutex> lk(mu);
            closing.swap(watching);
            if (session_active) return; // its own devices have meters
            for (const auto& c : channels) {
                if (!c.enabled || c.endpoint_id.empty()) continue;
                auto it = closing.find(c.endpoint_id);
                if (it != closing.end()) {
                    it->second->update(c, false);
                    watching.emplace(c.endpoint_id, std::move(it->second));
                    closing.erase(it);
                } else if (!watching.count(c.endpoint_id)) {
                    watching.emplace(c.endpoint_id, std::make_unique<WasapiEndpoint>(c, false));
                }
            }
        }
    }

    // Idle selection persistence has no device side effects. Existing active tracks
    // accept gain/mute changes; new devices join through add_channels.
    bool sync_channels(const std::vector<AudioChannelPlan>& channels) {
        std::lock_guard<std::mutex> lk(mu);
        if(!session_active) return true;
        if(!only_adds_audio(active_routes,channels)) return false;
        const bool feed=mixer_ready.load() && encode_running.load() && !failed();
        for(const auto& c:channels) {
            if(!c.enabled) continue;
            auto it=endpoints.find(c.endpoint_id);
            if(it!=endpoints.end()) it->second->update(c,feed);
        }
        return true;
    }

    // Opens what the person added while replay or a recording runs. The mixer then
    // starts a track for it; everything already in the buffer stays.
    void add_channels(const std::vector<AudioChannelPlan>& channels) {
        std::lock_guard<std::mutex> lk(mu);
        if(!session_active || !only_adds_audio(active_routes,channels)) return;
        size_t known=active_routes.size();
        for(const auto& c:channels) {
            if(!c.enabled) continue;
            if(known) { --known; continue; }
            if(active_routes.size()>=8) break;
#ifndef RCS_STEM_TEST
            endpoints.emplace(c.endpoint_id,std::make_unique<WasapiEndpoint>(c,false));
#endif
            active_routes.push_back(c);
        }
    }

    // late: replay or a recording already runs without any sound.
    void start_encoding(const std::vector<AudioChannelPlan>& channels, std::function<void(AudioPacket&&)> cb, bool late=false) {
        stop_encoding();
        reset_failure();
        std::vector<AudioChannelPlan> routes;
        for(const auto& c:channels) if(c.enabled) routes.push_back(c);
        if(routes.empty()) return;
#ifndef RCS_STEM_TEST
        std::unordered_set<std::string> seen;
        for(const auto& r:routes) {
            if(r.endpoint_id.empty() || !seen.insert(r.endpoint_id).second ||
                (r.flow!="render" && r.flow!="capture"))
                throw std::runtime_error("Invalid or duplicated selected audio input.");
        }
#endif
        try {
            decltype(watching) unused;
            {
                std::lock_guard<std::mutex> lk(mu);
                active_routes=routes;
                session_active=true;
                mixer_ready.store(false);
                encode_running.store(true);
#ifndef RCS_STEM_TEST
                // Opening a microphone/loopback is authorized by this explicit
                // arm/record alone. No endpoint is open in the idle program.
                for(const auto& r:routes) {
                    auto it=watching.find(r.endpoint_id);
                    if(it!=watching.end()) { // already open for its meter; keeps running
                        it->second->update(r,false);
                        endpoints.emplace(r.endpoint_id,std::move(it->second));
                        watching.erase(it);
                    } else endpoints.emplace(r.endpoint_id,std::make_unique<WasapiEndpoint>(r,false));
                }
#endif
                unused.swap(watching);
            }
            unused.clear();
            on_packet=std::move(cb);
            mix_thread=std::thread([this,late,routes=std::move(routes)] { run_mixer(routes,late); });
        } catch (...) {
            stop_encoding();
            throw;
        }
    }

    void stop_encoding() {
        encode_running.store(false);
        mixer_ready.store(false);
        if(mix_thread.joinable()) mix_thread.join();
        {
            decltype(endpoints) closing;
            {
                std::lock_guard<std::mutex> lk(mu);
                closing.swap(endpoints);
                active_routes.clear();
                session_active=false;
            }
            closing.clear();
        }
        mixer_ready.store(false);
        std::lock_guard<std::mutex> tlk(type_mu);
        aac_out_type.Reset();
    }

    bool update_channels(const std::vector<AudioChannelPlan>& channels) {
        return sync_channels(channels);
    }

    bool ready() const { return mixer_ready.load() && encode_running.load() && !failed(); }
    bool has_audio() const { return ready(); }
    bool failed() const { return encode_failed.load(); }
    std::string failure() const {
        if (!failed()) return {};
        std::lock_guard<std::mutex> lk(failure_mu);
        return failure_message;
    }
    // Only call after stopping the old mixer; never clear failures during automatic teardown.
    void reset_failure() {
        std::lock_guard<std::mutex> lk(failure_mu);
        failure_message.clear();
        encode_failed.store(false);
    }

    ComPtr<IMFMediaType> output_type() {
        std::lock_guard<std::mutex> lk(type_mu);
        return aac_out_type;
    }

    uint32_t type_version() const { return type_no.load(); }
    std::vector<uint8_t> silence() {
        std::lock_guard<std::mutex> lk(type_mu);
        return aac_silence;
    }

    std::vector<AudioLevel> levels() {
        std::vector<AudioLevel> out;
        std::lock_guard<std::mutex> lk(mu);
        for (auto& [k, ep] : endpoints) out.push_back(ep->level());
        for (auto& [k, ep] : watching) out.push_back(ep->level());
        return out;
    }

    void stop() { stop_encoding(); watch({}); }
};

} // namespace rc
