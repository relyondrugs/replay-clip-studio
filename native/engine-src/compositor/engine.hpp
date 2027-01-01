#pragma once
#include "encoder_mux.hpp"
#include "sources.hpp"
#include "parts.hpp"
#include "camera_out.hpp"

#include "active_wait.hpp"
namespace rc {

using EventCallback = void(__cdecl*)(const char* json_utf8, void* user_data);
using PreviewReadyCallback = void(__cdecl*)(uint32_t width, uint32_t height, uint64_t seq, int64_t qpc_100ns, void* user_data);

class CompositorEngine {
    std::mutex cb_mu;
    EventCallback on_event = nullptr;
    PreviewReadyCallback on_preview = nullptr;
    void* user_data = nullptr;

    // Zero-copy shared preview buffer owned by WebView2 (set via set_preview_buffer!)
    std::mutex pv_mu;
    uint8_t* pv_ptr = nullptr;
    uint32_t pv_cap = 0;
    std::atomic<bool> pv_busy{false}; // cleared by UI via ack_preview() -> zero frame queueing / zero lag!
    std::atomic<uint64_t> pv_seq{0};
    std::atomic<double> pv_fps_est{0.0};
    int64_t pv_win_qpc = 0;
    uint64_t pv_win_frames = 0;

    void emit(const std::string& json_line) {
        std::lock_guard<std::mutex> lk(cb_mu);
        if (on_event) on_event(json_line.c_str(), user_data);
    }

    GpuDevice gpu;
    ProgramRenderer renderer;
    SourceRegistry sources;
    CameraOut camera_out; // render thread only
    AudioEngine audio;
    ReplayRing ring;
    DirectRecorder recorder;

    std::mutex state_mu;
    ScenePlan curr_scene;
    ScenePlan prev_scene;
    bool fading = false;
    int64_t fade_start_qpc = 0;
    int64_t fade_dur_qpc = 2500000;
    uint64_t scene_version = 0;
    uint64_t requested_preview_generation = 0; // protected by state_mu
    std::vector<AudioChannelPlan> audio_channels;

    std::atomic<bool> quit{false};
    std::atomic<bool> armed{false};          // replay buffer active
    std::atomic<bool> arm_pending{false};    // replay asked for while a recording runs
    bool pending_on_drive = false;           // guarded by state_mu
    uint32_t pending_replay_ms = 30000;      // guarded by state_mu
    std::atomic<uint32_t> pending_ms{0};     // the same, for the render thread
    std::atomic<bool> recording_flag{false}; // continuous MP4 recording active
    std::atomic<bool> preview_enabled{false};
    std::atomic<bool> camera_want{false}, camera_on{false}, camera_seen{false}; // the virtual camera: asked for, running, being looked at
    std::atomic<uint32_t> pv_max_w{1280}, pv_max_h{720}, pv_fps{60};

    std::atomic<bool> want_encoder{false};
    std::atomic<bool> capture_session_busy{false};
    std::atomic<bool> encoder_ready{false};
    std::atomic<bool> engine_faulted{false};
    std::atomic<bool> record_stop_pending{false};
    EncodeProfile requested_profile{};
    EncodeProfile active_profile{};
    std::string out_dir;
    std::string active_encoder_name;
    std::string active_encoder_id;
    std::string requested_encoder_id = "auto";
    std::atomic<bool> want_encoder_options{true};
    struct Shot { std::string path, layer; int64_t since = 0; };
    std::deque<Shot> shots; // protected by state_mu

    std::unique_ptr<VideoEncoder> encoder;
    std::mutex parts_mu;                 // held while `parts` changes or is used off the render thread
    std::shared_ptr<PartsMaker> parts;   // only when the person wants to move sources later
    std::shared_ptr<PartsMaker> parts_now() { std::lock_guard<std::mutex> lk(parts_mu); return parts; }
    void set_parts(std::shared_ptr<PartsMaker> p) { std::lock_guard<std::mutex> lk(parts_mu); parts.swap(p); }
    // Trouble with the extra video never costs the clip.
    template<class F> void with_parts(F&& f) {
        auto p = parts_now();
        if (!p) return;
        try { f(*p); } catch (const std::exception& e) {
            set_parts(nullptr);
            emit("{\"event\":\"error\",\"message\":" + json_escape(std::string("Sources are not kept apart right now: ") + e.what()) + "}");
        }
    }
    SaveResult end_recording() {
        auto r = recorder.stop();
        with_parts([&](PartsMaker& p) { p.stop_recording(r); });
        return r;
    }
    void abort_recording() {
        recorder.abort();
        with_parts([&](PartsMaker& p) { p.stop_recording({}); });
    }
    std::atomic<double> actual_fps{0.0};
    std::atomic<uint64_t> total_encoded{0};
    std::atomic<uint64_t> total_dropped{0};
    std::atomic<int64_t> last_preview_age_ms{0};

    std::thread render_thread;
    std::thread save_thread; // owned until shutdown; no callback may outlive this engine
    std::atomic<bool> saving{false};
    std::atomic<bool> encode_audio_requested{false};
    std::atomic<bool> audio_added{false}; // devices to open while capture runs
#ifdef RCS_STEM_TEST
    std::atomic<bool> audio_chosen{false};
#endif

    void write_preview_zero_copy(uint32_t w, uint32_t h, const std::vector<uint8_t>& rgba, int64_t frame_qpc) {
        const size_t bytes = size_t(w) * size_t(h) * 4;
        if (!bytes) return;
        // Skip frame if UI hasn't consumed the previous frame -> guarantees zero lag!
        if (pv_busy.exchange(true)) return;
        bool wrote = false;
        {
            std::lock_guard<std::mutex> lk(pv_mu);
            if (pv_ptr && bytes <= pv_cap) {
                std::memcpy(pv_ptr, rgba.data(), bytes);
                wrote = true;
            }
        }
        if (!wrote) {
            pv_busy.store(false);
            return;
        }
        uint64_t seq = ++pv_seq;
        int64_t now = qpc_100ns();
        if (!pv_win_qpc) pv_win_qpc = now;
        ++pv_win_frames;
        if (now - pv_win_qpc >= 5000000LL) {
            pv_fps_est.store(double(pv_win_frames) / (double(now - pv_win_qpc) / 10000000.0));
            pv_win_qpc = now;
            pv_win_frames = 0;
        }
        last_preview_age_ms.store(std::max<int64_t>(0, (now - frame_qpc) / 10000));
        std::lock_guard<std::mutex> clk(cb_mu);
        if (on_preview) on_preview(w, h, seq, frame_qpc, user_data);
        else pv_busy.store(false);
    }

    void run_render_loop() {
        TimedThread timed(L"Capture");
        HRESULT hr_co = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
        ReplayFrameWait frame_wait;
        int64_t last_tick_qpc = qpc_100ns();
        int64_t last_pv_qpc = 0;
        int64_t fps_win_qpc = last_tick_qpc;
        uint64_t fps_win_enc = 0;
        std::vector<uint8_t> pv_bytes;
        bool pv_held = false; int64_t pv_off_since = 0; // preview pictures still allocated
        uint64_t last_preview_generation = UINT64_MAX;
        bool record_started_notified = false;
        int64_t record_pending_since = 0;
        bool video_started = false; int64_t first_wait_from = 0;
        uint64_t last_watchdog_count = 0;
        int64_t last_video_output = last_tick_qpc;
        std::string broken;
        bool last_replay_ready = false;
        bool audio_late = false; // sound began after capture did
        uint32_t audio_type_seen = 0;
        auto on_audio_packet = [this](AudioPacket&& pkt) {
            if (recording_flag.load()) recorder.push_audio(pkt);
            if (armed.load()) ring.push_audio(std::move(pkt));
        };
        std::string cached_encoder_options;
        int64_t encoder_options_at = 0;
        auto publish_replay_readiness = [&]() {
            const bool ready = armed.load() && encoder_ready.load() && ring.ready() &&
                !(encode_audio_requested.load() && audio.failed());
            if (ready == last_replay_ready) return;
            last_replay_ready = ready;
            emit(std::string("{\"event\":\"replay_ready\",\"ready\":") + (ready ? "true}" : "false}"));
        };

        auto reset_preview_generation = [&](uint64_t generation) {
            if (last_preview_generation == generation) return;
            renderer.reset_preview_readback();
            last_preview_generation = generation;
            emit("{\"event\":\"preview_reset\",\"generation\":" + std::to_string(generation) +
                ",\"minSeq\":" + std::to_string(pv_seq.load() + 1) + "}");
        };
        auto on_video_packet = [&](VideoPacket&& pkt) {
            if (recording_flag.load()) {
                recorder.push_video_deferred(pkt, encoder->output_type(), audio.has_audio() ? audio.output_type().Get() : nullptr,
                    [&] { return record_with_replay.load() && armed.load() ? ring.snapshot(0, false, true) : RingSnapshot{}; });
                if (recorder.is_recording() && !record_started_notified) {
                    record_started_notified = true;
                    emit(R"({"event":"recording_started"})");
                }
            }
            if (armed.load()) ring.push_video(std::move(pkt));
        };
        const auto drain = [&] {
            encoder->drain_events(on_video_packet);
            with_parts([&](PartsMaker& p) { p.drain(armed.load(), recorder, [&] { return record_with_replay.load() && armed.load(); }); });
        };

        try {
        while (!quit.load()) {
            finish_later_save(!want_encoder.load());
            publish_replay_readiness();
            const int64_t now = qpc_100ns();
            if (want_encoder_options.exchange(false)) {
                try {
                    // The list is asked for twice while starting; making it takes a while.
                    if (cached_encoder_options.size() < 3 || (!want_encoder.load() && now - encoder_options_at > 50000000LL)) {
                        cached_encoder_options = VideoEncoder::options_json(gpu);
                        encoder_options_at = qpc_100ns();
                    }
                    emit("{\"event\":\"encoder_options\",\"gpu\":" + json_escape(gpu_name()) + ",\"gpuVendor\":" + json_escape(gpu_vendor()) +
                         ",\"options\":" + cached_encoder_options + "}");
                } catch (const std::exception& e) {
                    emit("{\"event\":\"encoder_options\",\"gpu\":" + json_escape(gpu_name()) + ",\"gpuVendor\":" + json_escape(gpu_vendor()) +
                         ",\"options\":[],\"error\":" + json_escape(e.what()) + "}");
                }
            }
            if (record_stop_pending.load()) {
                // The render owner finalizes; the host/UI never blocks on sink I/O.
                if (recorder.is_pending_or_recording()) emit_save_event("recorded", end_recording());
                else emit(R"({"event":"record_stopped"})");
                record_started_notified = false;
                record_pending_since = 0;
                record_stop_pending.store(false);
            }
            bool need_enc = false, admitted = false;
            { std::lock_guard<std::mutex> lk(state_mu); need_enc = want_encoder.load(); admitted = capture_session_busy.load(); }
            if (!encoder) { video_started = false; first_wait_from = 0; }
            const bool enc_alive = (encoder != nullptr);

            if (need_enc && !enc_alive) {
                try {
                    EncodeProfile prof;
                    std::vector<AudioChannelPlan> chs;
                    std::string selected_encoder;
                    {
                        std::lock_guard<std::mutex> lk(state_mu);
                        prof = requested_profile;
                        selected_encoder = requested_encoder_id;
                        chs = audio_channels;
                        audio_added.store(false);
                    }
                    audio_late = false;
                    uint32_t out_w = prof.width, out_h = prof.height;
                    if (prof.native_size) {
                        std::vector<const LayerPlan*> vis;
                        ScenePlan sc_copy;
                        { std::lock_guard<std::mutex> lk(state_mu); sc_copy = curr_scene; }
                        for (const auto& l : sc_copy.layers) if (l.visible) vis.push_back(&l);
                        sources.set_profile(prof.fps, renderer.H);
                        sources.sync(vis, gpu, true, true);
                        for (const auto& l : sc_copy.layers) {
                            if (l.visible && (l.kind == "game" || l.kind == "window" || l.kind == "display" || l.kind == "camera")) {
                                if (auto* s = sources.get(l.id)) {
                                    auto dl = std::chrono::steady_clock::now() + std::chrono::milliseconds(1500);
                                    while (s->nat_w.load() == 0 && !s->lost.load() && std::chrono::steady_clock::now() < dl) {
                                        s->poll_texture(gpu);
                                        std::this_thread::sleep_for(std::chrono::milliseconds(15));
                                    }
                                    if (s->nat_w.load() >= 64 && s->nat_h.load() >= 64) {
                                        out_w = even_dim(s->nat_w.load());
                                        out_h = even_dim(s->nat_h.load());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    out_w = even_dim(out_w);
                    out_h = even_dim(out_h);
                    prof.width = out_w;
                    prof.height = out_h;
                    renderer.resize(out_w, out_h, prof.fps);
                    sources.set_profile(prof.fps, out_h);

#ifdef RCS_STEM_TEST
                    if(!audio_chosen){chs.resize(2);chs[0].label="Game";chs[1].label="Chat";}
#endif
                    bool any_audio = std::any_of(chs.begin(), chs.end(), [](const auto& c) { return c.enabled; });
                    ring.configure(prof.replay_ms, prof.bitrate_mbps, any_audio, prof.on_drive);
                    encode_audio_requested.store(any_audio);

                    if (any_audio) {
                        audio.start_encoding(chs, on_audio_packet);
                    } else {
                        audio.stop_encoding();
                        audio.reset_failure();
                    }

                    if (!want_encoder.load()) throw std::runtime_error("Capture startup cancelled.");
                    encoder = std::make_unique<VideoEncoder>(gpu, renderer, out_w, out_h, prof.fps, prof.bitrate_mbps, selected_encoder);
                    // Both start side by side; sound is usually ready first.
                    if (any_audio) {
                        auto dl = std::chrono::steady_clock::now() + std::chrono::milliseconds(3000);
                        while (want_encoder.load() && !audio.failed() && (!audio.ready() || !audio.output_type()) && std::chrono::steady_clock::now() < dl) {
                            std::this_thread::sleep_for(std::chrono::milliseconds(2));
                        }
                        if (audio.failed()) throw std::runtime_error(audio.failure());
                        if (!audio.ready() || !audio.output_type()) throw std::runtime_error("Could not initialize all selected audio devices. Check devices and retry.");
                        ring.set_audio_type(audio.output_type().Get());
                    }
                    if (!want_encoder.load()) throw std::runtime_error("Capture startup cancelled.");
                    ring.set_video_type(encoder->output_type());
                    if (prof.parts) {
                        try { set_parts(std::make_shared<PartsMaker>(gpu, out_w, out_h, prof, encoder->id())); }
                        catch (const std::exception& e) {
                            emit("{\"event\":\"error\",\"message\":" + json_escape(std::string("Sources are not kept apart: ") + e.what()) + "}");
                        }
                    }
                    {
                        std::lock_guard<std::mutex> lk(state_mu);
                        active_profile = prof;
                        active_encoder_name = encoder->name();
                        active_encoder_id = encoder->id();
                    }
                    total_encoded.store(0);
                    total_dropped.store(0);
                    fps_win_qpc = qpc_100ns();
                    fps_win_enc = 0;
                    last_watchdog_count = 0;
                    last_video_output = qpc_100ns();
                    if (want_encoder.load()) {
                        encoder_ready.store(true);
                        emit(std::string("{\"event\":\"") + (armed.load() ? "armed" : "encoder_ready") +
                             "\",\"width\":" + std::to_string(out_w) +
                             ",\"height\":" + std::to_string(out_h) +
                             ",\"fps\":" + std::to_string(prof.fps) +
                             ",\"bitrateMbps\":" + std::to_string(prof.bitrate_mbps) +
                             ",\"encoderName\":" + json_escape(encoder->name()) +
                             ",\"encoderId\":" + json_escape(encoder->id()) +
                             ",\"encoderHardware\":true,\"gpuVendor\":" + json_escape(gpu_vendor()) +
                             ",\"hasAudio\":" + (any_audio ? "true" : "false") + "}");
                    }
                } catch (const std::exception& e) {
                    const bool cancelled = !want_encoder.load();
                    want_encoder.store(false);
                    encoder_ready.store(false);
                    armed.store(false); arm_pending.store(false);
                    recording_flag.store(false);
                    audio.stop_encoding();
                    encode_audio_requested.store(false);
                    abort_recording();
                    finish_later_save(true);
                    ring.clear();
                    set_parts(nullptr);
                    encoder.reset();
                    record_pending_since = 0; record_started_notified = false;
                    { std::lock_guard<std::mutex> lk(state_mu);
                        active_encoder_name.clear(); active_encoder_id.clear();
                        if (!cancelled) emit("{\"event\":\"error\",\"message\":" + json_escape(e.what()) + "}");
                        emit(R"({"event":"idle"})");
                        capture_session_busy.store(false);
                    }
                    continue;
                }
            } else if (!need_enc && (enc_alive || admitted)) {
                if (recorder.is_pending_or_recording()) {
                    auto r = end_recording();
                    emit_save_event("recorded", r);
                }
                encoder.reset();
                encoder_ready.store(false);
                audio.stop_encoding();
                encode_audio_requested.store(false);
                finish_later_save(true);
                ring.clear();
                set_parts(nullptr);
                actual_fps.store(0.0);
                record_pending_since = 0; record_started_notified = false;
                { std::lock_guard<std::mutex> lk(state_mu);
                    active_encoder_name.clear(); active_encoder_id.clear();
                    emit(R"({"event":"idle"})");
                    capture_session_busy.store(false);
                }
            }

            // Sound added while replay or a recording runs. The picture never waits for it.
            if (encoder && encoder_ready.load() && want_encoder.load() && audio_added.exchange(false)) {
                std::vector<AudioChannelPlan> chs;
                { std::lock_guard<std::mutex> lk(state_mu); chs = audio_channels; }
                try {
                    if (encode_audio_requested.load()) audio.add_channels(chs);
                    else if (std::any_of(chs.begin(), chs.end(), [](const auto& c) { return c.enabled; })) {
                        audio.start_encoding(chs, on_audio_packet, true);
                        audio_late = true;
                        encode_audio_requested.store(true);
                    }
                } catch (const std::exception& e) {
                    emit("{\"event\":\"error\",\"message\":" + json_escape(std::string("That sound could not be added: ") + e.what()) + "}");
                }
            }
            if (encoder && encode_audio_requested.load() && audio.type_version() != audio_type_seen) {
                audio_type_seen = audio.type_version();
                if (auto type = audio.output_type()) ring.set_audio_type(type.Get(), audio.silence());
            }
            if (encoder && audio_late && encode_audio_requested.load() && audio.failed()) {
                // Capture was fine without sound; it goes on without it.
                emit("{\"event\":\"error\",\"message\":" + json_escape("Sound stopped: " + audio.failure()) + "}");
                audio.stop_encoding();
                audio.reset_failure();
                encode_audio_requested.store(false);
                audio_late = false;
            }

            // A failed AAC mixer must not leave the capture falsely marked healthy.
            if (encoder && encode_audio_requested.load() && audio.failed()) {
                armed.store(false); arm_pending.store(false);
                want_encoder.store(false);
                recording_flag.store(false);
                if (recorder.is_pending_or_recording()) emit_save_event("recorded", end_recording());
                finish_later_save(true);
                ring.clear();
                emit("{\"event\":\"error\",\"message\":" + json_escape("Audio capture failed: " + audio.failure()) + "}");
                continue; // normal encoder shutdown on the following iteration
            }

            // Replay joins the encoder a recording already uses. The buffer starts empty.
            if (encoder && encoder_ready.load() && arm_pending.load()) {
                std::lock_guard<std::mutex> lk(state_mu);
                if (arm_pending.load() && want_encoder.load()) {
                    ring.restart(pending_replay_ms, active_profile.bitrate_mbps, encode_audio_requested.load(), pending_on_drive);
                    with_parts([&](PartsMaker& p) { p.restart(active_profile, pending_replay_ms, pending_on_drive); });
                    last_replay_ready = false;
                    armed.store(true);
                    arm_pending.store(false);
                    emit(R"({"event":"armed","joined":true})");
                }
            }

            // Start real recording only on the render owner; never reissue a pending writer.
            if (encoder && encoder_ready.load() && recording_flag.load()) {
                if (auto failure = recorder.failure(); !failure.empty() && record_pending_since != 0) {
                    abort_recording();
                    recording_flag.store(false);
                    record_pending_since = 0;
                    record_started_notified = false;
                    release_encoder_after_recording();
                    emit("{\"event\":\"recording_error\",\"message\":" + json_escape(failure) + "}");
                } else if (!recorder.is_pending_or_recording() && record_pending_since == 0) {
                    std::string dir;
                    { std::lock_guard<std::mutex> lk(state_mu); dir = out_dir; }
                    recorder.request_start(dir);
                    with_parts([&](PartsMaker& p) { p.start_recording(dir); });
                    record_pending_since = now;
                } else if (!recorder.is_recording() && record_pending_since != 0 && now - record_pending_since > 50000000LL) {
                    abort_recording();
                    recording_flag.store(false);
                    record_pending_since = 0;
                    record_started_notified = false;
                    release_encoder_after_recording();
                    emit(R"({"event":"recording_error","message":"Recording did not receive an independently decodable keyframe."})");
                }
            }

            if (encoder && encoder_ready.load()) {
                auto n = encoder->encoded();
                if (n != last_watchdog_count) { last_watchdog_count = n; last_video_output = now; }
                else if (now - last_video_output > 50000000LL)
                    throw std::runtime_error("Hardware encoder stopped producing video for five seconds.");
            }

            if (camera_want.load() != camera_out.on()) {
                if (!camera_want.load()) camera_out.stop();
                else try { camera_out.start(); } catch (const std::exception& e) {
                    camera_want.store(false);
                    emit("{\"event\":\"error\",\"message\":" + json_escape(e.what()) + "}");
                }
                camera_on.store(camera_out.on());
            }
            const bool cam_out = camera_out.watched(now);
            camera_seen.store(cam_out);
            const bool pv_on = preview_enabled.load();
            if (pv_on) { pv_off_since = 0; pv_held = true; }
            else if (pv_held && !pv_off_since) pv_off_since = now;
            else if (pv_held && now - pv_off_since > 20000000LL) {
                // The window closed or was covered for two seconds.
                std::lock_guard<std::mutex> gmlk(gpu_draw_mu);
                renderer.release_preview();
                std::vector<uint8_t>().swap(pv_bytes);
                pv_held = false;
            }
            const bool need_render = (encoder != nullptr) || pv_on || cam_out;
            if (!need_render) {
                // Minimized or off Capture tab while idle -> sleep quietly (~0% CPU!)
                uint64_t generation;
                { std::lock_guard<std::mutex> lk(state_mu); generation = requested_preview_generation; }
                reset_preview_generation(generation);
                fail_shots("Turn the preview on to take a screenshot.");
                sources.sync({}, gpu, false, false);
                pv_win_qpc=0; pv_win_frames=0;
                pv_fps_est.store(0.0);
                std::this_thread::sleep_for(std::chrono::milliseconds(40));
                continue;
            }

            const uint32_t target_fps = encoder ? active_profile.fps
                : std::max<uint32_t>(cam_out ? 30 : 10, pv_on ? pv_fps.load() : 10);
            const int64_t period = 10000000LL / int64_t(target_fps);
            if (now - last_tick_qpc < period) {
                if (encoder) drain();
                frame_wait.wait(last_tick_qpc + period - qpc_100ns());
                continue;
            }
            if (now - last_tick_qpc > period * 3) last_tick_qpc = now;
            else last_tick_qpc += period;

            ScenePlan sc_curr, sc_prev;
            bool is_fading = false;
            float fade_alpha = 1.0f;
            uint64_t generation;
            {
                std::lock_guard<std::mutex> lk(state_mu);
                generation = requested_preview_generation;
                sc_curr = curr_scene;
                if (fading) {
                    double elapsed = double(now - fade_start_qpc);
                    if (elapsed >= double(fade_dur_qpc)) {
                        fading = false;
                        fade_alpha = 1.0f;
                    } else {
                        is_fading = true;
                        sc_prev = prev_scene;
                        fade_alpha = float(std::clamp(elapsed / double(fade_dur_qpc), 0.0, 1.0));
                    }
                }
            }

            reset_preview_generation(generation);
            std::vector<const LayerPlan*> vis_ptrs;
            std::unordered_set<std::string> seen_ids;
            for (const auto& l : sc_curr.layers) {
                if (l.visible && seen_ids.insert(l.id).second) vis_ptrs.push_back(&l);
            }
            if (is_fading) {
                for (const auto& l : sc_prev.layers) {
                    if (l.visible && seen_ids.insert(l.id).second) vis_ptrs.push_back(&l);
                }
            }

            // Windows, screens and the chosen camera run while previewed, replaying or recording
            const bool allow_wgc = (encoder != nullptr) || pv_on || cam_out;
            const bool allow_cam = allow_wgc;
            sources.sync(vis_ptrs, gpu, allow_wgc, allow_cam);

            // Render single unified GPU program canvas (Preview == Recording!)
            bool picture_missing = false;
            std::unordered_map<std::string, const LayerTex*> drawn; // what the clip got; a source may have moved on since
            auto resolver = [&](const LayerPlan& l) -> const LayerTex* {
                auto* s = sources.get(l.id);
                auto* tex = s ? s->poll_texture(gpu) : nullptr;
                if (!tex && l.visible && (l.kind == "window" || l.kind == "game" || l.kind == "display" || l.kind == "camera"))
                    picture_missing = true;
                drawn[l.id] = tex;
                return tex;
            };
            {
                std::lock_guard<std::mutex> gmlk(gpu_draw_mu);
                for (const auto* l : vis_ptrs) if (auto* s = sources.get(l->id)) s->prepare(gpu);
                renderer.render_program(
                    sc_curr.layers,
                    is_fading ? &sc_prev.layers : nullptr,
                    fade_alpha,
                    resolver);
                take_shots(sc_curr, now);
                if (cam_out) {
                    // Trouble here must never end a recording.
                    try { camera_out.send(gpu, renderer.srv_canvas.Get(), renderer.sampler.Get(), renderer.W, renderer.H, now); }
                    catch (const std::exception& e) {
                        camera_want.store(false);
                        emit("{\"event\":\"error\",\"message\":" + json_escape(std::string("The virtual camera stopped: ") + e.what()) + "}");
                    }
                }

                if (encoder) {
                    // A new capture has no picture for a moment. Do not open the clip with black,
                    // but never hold it longer than a second.
                    if (!video_started && picture_missing) {
                        if (!first_wait_from) first_wait_from = now;
                        if (now - first_wait_from < 10000000LL) continue;
                    }
                    video_started = true;
                    drain();
                    encoder->submit_canvas(renderer, last_tick_qpc, period); // the ideal time, so motion is even
                    with_parts([&](PartsMaker& p) {
                        const int64_t rec_from = recorder.began(), replay_from = last_tick_qpc - int64_t(std::max(active_profile.replay_ms, pending_ms.load())) * 10000 - 50000000;
                        p.picture(sc_curr.layers, is_fading, [&](const LayerPlan& l) { auto it = drawn.find(l.id); return it == drawn.end() ? nullptr : it->second; },
                            *encoder, last_tick_qpc, period, rec_from ? std::min(rec_from, replay_from) : replay_from);
                    });
                    drain();
                    ring.set_video_type(encoder->output_type());
                    uint64_t enc_now = encoder->encoded();
                    total_encoded.store(enc_now);
                    total_dropped.store(encoder->dropped());
                    if (now - fps_win_qpc >= 5000000LL) {
                        uint64_t delta_f = enc_now - fps_win_enc;
                        actual_fps.store(double(delta_f) / (double(now - fps_win_qpc) / 10000000.0));
                        fps_win_qpc = now;
                        fps_win_enc = enc_now;
                    }
                }
            }

            if (!pv_on) {
                pv_win_qpc=0; pv_win_frames=0;
                pv_fps_est.store(0.0);
            }
            if (pv_on && direct_gpu_pv.load()) {
                ++direct_pv_frames;
                int64_t tnow = qpc_100ns();
                if (!pv_win_qpc) pv_win_qpc = tnow;
                ++pv_win_frames;
                if (tnow - pv_win_qpc >= 5000000LL) {
                    pv_fps_est.store(double(pv_win_frames) / (double(tnow - pv_win_qpc) / 10000000.0));
                    pv_win_qpc = tnow;
                    pv_win_frames = 0;
                }
                last_preview_age_ms.store(0);
            } else if (pv_on) {
                const uint32_t want_pv = std::clamp<uint32_t>(pv_fps.load(), 1, 60);
                const int64_t pv_period = 10000000LL / int64_t(want_pv);
                const bool send_pv = (want_pv >= target_fps) || (now - last_pv_qpc >= pv_period - period / 2);
                if (send_pv) {
                    if (last_pv_qpc == 0 || now - last_pv_qpc > pv_period * 3) last_pv_qpc = now;
                    else last_pv_qpc += pv_period;
                    uint32_t pw = 0, ph = 0;
                    if (!pv_busy.load() && renderer.readback_preview_rgba(pv_max_w.load(), pv_max_h.load(), pv_bytes, pw, ph, true)) {
                        write_preview_zero_copy(pw, ph, pv_bytes, now);
                    }
                }
            }
        }

        } catch (const std::exception& e) {
            broken = std::string("The recorder stopped: ") + e.what();
        } catch (...) {
            broken = "The recorder stopped unexpectedly.";
        }
        armed.store(false); arm_pending.store(false);
        encoder_ready.store(false);
        recording_flag.store(false);
        want_encoder.store(false);
        record_stop_pending.store(false);
        capture_session_busy.store(false);
        publish_replay_readiness();
        try { if (recorder.is_pending_or_recording()) {
            emit_save_event("recorded", end_recording()); // what was recorded so far is kept
        } } catch (...) {}
        try { encoder.reset(); } catch (...) {}
        try { audio.stop(); } catch (...) {}
        try { sources.stop_all(); } catch (...) {}
        finish_later_save(true);
        ring.clear();
        set_parts(nullptr);
        if (!broken.empty()) {
            engine_faulted.store(true);
            emit("{\"event\":\"fatal\",\"message\":" + json_escape(broken) + "}");
        }
        if (SUCCEEDED(hr_co)) CoUninitialize();
    }

    void fail_shots(const char* why) {
        std::deque<Shot> all;
        { std::lock_guard<std::mutex> lk(state_mu); all.swap(shots); }
        for (const auto& s : all) shot_done(s, why);
    }
    void shot_done(const Shot& s, const std::string& error) {
        emit("{\"event\":\"screenshot\",\"path\":" + json_escape(s.path) + ",\"error\":" + json_escape(error) + "}");
    }
    void take_shots(const ScenePlan& scene, int64_t now) {
        std::deque<Shot> all;
        { std::lock_guard<std::mutex> lk(state_mu); all.swap(shots); }
        for (auto& s : all) {
            try {
                if (s.layer.empty()) { renderer.save_png(renderer.canvas.Get(), true, false, s.path); }
                else {
                    auto* src = sources.get(s.layer);
                    const LayerTex* t = src ? src->poll_texture(gpu) : nullptr;
                    if (!t || !t->tex) {
                        if (!s.since) s.since = now;
                        if (src && now - s.since < 20000000LL) { std::lock_guard<std::mutex> lk(state_mu); shots.push_back(s); continue; }
                        throw std::runtime_error("That source has no picture right now.");
                    }
                    renderer.save_png(t->tex.Get(), t->force_opaque, t->flip_y, s.path);
                }
                shot_done(s, "");
            } catch (const std::exception& e) { shot_done(s, e.what()); }
        }
        (void)scene;
    }

    struct SaveAsk { std::string dir; uint32_t last_ms = 0; bool fresh = false; int64_t due = 0; };
    std::mutex ask_mu;
    std::optional<SaveAsk> later_save; // guarded by ask_mu
    std::atomic<bool> record_with_replay{false};
    // A clip that still waited for what comes next is written now, before the buffer goes.
    void finish_later_save(bool now) {
        std::optional<SaveAsk> ask;
        {
            std::lock_guard<std::mutex> lk(ask_mu);
            if (!later_save || (!now && qpc_100ns() < later_save->due)) return;
            ask.swap(later_save);
        }
        start_save(*ask);
    }
    // Only for the holder of the saving flag.
    void start_save(const SaveAsk& ask) {
        try {
            if (save_thread.joinable()) save_thread.join(); // previous worker has completed
            RingSnapshot snap = ring.snapshot(ask.last_ms, ask.fresh); // shares the packets, copies none
            auto maker = parts_now();
            RingSnapshot apart;
            if (maker && !snap.video.empty()) apart = maker->snapshot(snap.start_qpc, snap.end_qpc);
            save_thread = std::thread([this, snap = std::move(snap), dir = ask.dir, maker = std::move(maker), apart = std::move(apart)]() mutable {
                HRESULT hr_co = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
                SaveResult r;
                try {
                    r = save_snapshot_mp4(snap, dir);
                } catch (const std::exception& e) {
                    r.error = e.what();
                } catch (...) {
                    r.error = "Unexpected replay save failure.";
                }
                snap = {};
                if (maker && r.ok) {
                    try { maker->save(apart, r); }
                    catch (const std::exception& e) {
                        emit("{\"event\":\"error\",\"message\":" + json_escape(std::string("The sources of this clip can not be moved: ") + e.what()) + "}");
                    }
                }
                apart = {}; maker.reset();
                if (SUCCEEDED(hr_co)) CoUninitialize();
                emit_save_event("saved", r);
                saving.store(false);
            });
        } catch (const std::exception& e) {
            saving.store(false);
            SaveResult r; r.error = e.what();
            emit_save_event("saved", r);
        }
    }

    void emit_save_event(const char* evt, const SaveResult& r) {
        if (r.ok) {
            emit(std::string("{\"event\":\"") + evt +
                 "\",\"path\":" + json_escape(r.path) +
                 ",\"name\":" + json_escape(r.name) +
                 ",\"durationMs\":" + std::to_string(r.duration_ms) +
                 ",\"saveMs\":" + std::to_string(r.save_ms) +
                 ",\"frames\":" + std::to_string(r.frames) +
                 ",\"hasAudio\":" + (r.has_audio ? "true" : "false") + "}");
        } else {
            emit("{\"event\":\"error\",\"message\":" + json_escape(r.error) + "}");
        }
    }

public:
    CompositorEngine(EventCallback ev_cb, PreviewReadyCallback pv_cb, void* ud)
        : on_event(ev_cb), on_preview(pv_cb), user_data(ud), gpu(), renderer(gpu, 1920, 1080, 60)
    {
        stay_at_full_speed();
        timeBeginPeriod(1);
        render_thread = std::thread([this] { run_render_loop(); });
        emit("{\"event\":\"ready\",\"exactCameraIdentity\":true,\"gpu\":" + json_escape(wide_to_utf8(gpu.desc.Description)) + ",\"adapters\":" + adapters_json() + "}");
    }

    ~CompositorEngine() {
        quit.store(true);
        if (render_thread.joinable()) render_thread.join();
        if (save_thread.joinable()) save_thread.join();
        {
            std::lock_guard<std::mutex> lk(cb_mu);
            on_event = nullptr;
            on_preview = nullptr;
        }
        timeEndPeriod(1);
    }

    std::string adapters_json() const {
        std::string s = "[";
        for (const auto& [id, name] : gpu.all)
            s += std::string(s.size() > 1 ? "," : "") + "{\"id\":" + json_escape(id) + ",\"name\":" + json_escape(name) + "}";
        return s + "]";
    }

    void set_preview_buffer(uint8_t* ptr, uint32_t cap) {
        std::lock_guard<std::mutex> lk(pv_mu);
        pv_ptr = ptr;
        pv_cap = cap;
        pv_busy.store(false);
    }

    void ack_preview() {
        pv_busy.store(false);
    }

    // Zero-copy GPU access for the pure native Win32/D3D11/D2D1 host (0 bytes CPU readback!)
    GpuDevice& gpu_device() { return gpu; }
    ID3D11Texture2D* program_canvas() { return renderer.canvas.Get(); }
    std::mutex& gpu_mutex() { return gpu_draw_mu; }
    std::pair<uint32_t, uint32_t> canvas_size() const { return { renderer.W, renderer.H }; }
    // A recording ended: keep the encoder only while replay uses or awaits it.
    void release_encoder_after_recording() {
        std::lock_guard<std::mutex> lk(state_mu);
        if (!armed.load() && !arm_pending.load()) want_encoder.store(false);
    }
    bool is_armed() const { return armed.load() && encoder_ready.load(); }
    bool is_recording() const { return recorder.is_recording(); }
    uint64_t recording_ms() const { return recorder.duration_ms(); }
    std::string gpu_name() const { return wide_to_utf8(gpu.desc.Description); }
    std::string gpu_vendor() const {
        switch (gpu.desc.VendorId) {
            case 0x10DE: return "NVIDIA";
            case 0x1002: case 0x1022: return "AMD";
            case 0x8086: return "Intel";
            default: return "Other";
        }
    }
    double encoded_fps() const { return actual_fps.load(); }
    double preview_fps() const { return pv_fps_est.load(); }
    void get_ring_stats(uint64_t& held, uint64_t& target, size_t& bytes, size_t& cap, double& mbps) {
        ring.stats(held, target, bytes, cap, mbps);
    }
    std::vector<AudioLevel> audio_levels() { return audio.levels(); }
    std::vector<SourceStatus> source_statuses() { return sources.statuses(); }
    void set_preview_active(bool on) { preview_enabled.store(on); }
    void set_direct_gpu_preview(bool on) { direct_gpu_pv.store(on); }
    std::atomic<uint64_t> direct_pv_frames{0};
    std::mutex gpu_draw_mu;
    std::atomic<bool> direct_gpu_pv{false};

    std::atomic<bool> watch_audio{false};
    // Called with every status request, so the meters come back after a recording.
    void refresh_watch() {
        std::vector<AudioChannelPlan> chs;
        if (watch_audio.load()) {
            std::lock_guard<std::mutex> lk(state_mu);
            if (capture_session_busy.load()) return;
            chs = audio_channels;
        }
        audio.watch(chs);
    }

    void handle_command(const std::string& line) {
        if (line.empty()) return;
        Json j;
        try {
            j = parse_json(line);
        } catch (const std::exception& e) {
            emit("{\"event\":\"error\",\"message\":" + json_escape(std::string("bad command json: ") + e.what()) + "}");
            return;
        }
        std::string cmd = j.str("cmd");
        if (cmd == "abandon") { // the owner no longer waits; end as soon as whatever hangs returns
            armed.store(false); arm_pending.store(false);
            want_encoder.store(false);
            camera_want.store(false);
            preview_enabled.store(false);
            quit.store(true);
            return;
        }
        if (engine_faulted.load() && cmd != "status" && cmd != "stop") {
            emit(R"({"event":"fatal","message":"The recorder has stopped."})");
            return;
        }
        if (cmd == "encoder_options") {
            want_encoder_options.store(true); // enumerate on the native render owner
        } else if (cmd == "scene") {
            auto* plan_j = j.get("plan");
            if (!plan_j || !plan_j->is_obj()) return;
            ScenePlan next = parse_scene_plan(*plan_j, ++scene_version);
            // "The game's own sound" follows the window that is shown.
            for (const auto& l : next.layers)
                if (l.visible && l.pid && (l.kind == "game" || l.kind == "window")) { game_process().store(l.pid); break; }
            std::lock_guard<std::mutex> lk(state_mu);
            if (plan_j->get("previewGeneration"))
                requested_preview_generation = uint64_t(std::max<int64_t>(0, plan_j->i64("previewGeneration", 0)));
            bool switching = !curr_scene.scene_id.empty() && !next.scene_id.empty() && curr_scene.scene_id != next.scene_id;
            if (switching && next.transition == "fade" && next.fade_ms >= 50) {
                prev_scene = std::move(curr_scene);
                curr_scene = std::move(next);
                fading = true;
                fade_start_qpc = qpc_100ns();
                fade_dur_qpc = int64_t(curr_scene.fade_ms) * 10000LL;
            } else {
                fading = false;
                curr_scene = std::move(next);
            }
            emit("{\"event\":\"scene_ok\",\"version\":" + std::to_string(scene_version) + "}");
        } else if (cmd == "audio") {
            auto chs = parse_audio_plan(j);
            {
                std::lock_guard<std::mutex> lk(state_mu);
                if ((capture_session_busy.load() && !only_adds_audio(audio_channels, chs)) || !audio.sync_channels(chs)) {
                    emit(R"({"event":"error","message":"Stop capture before changing audio devices."})");
                    return;
                }
                if (capture_session_busy.load() && !same_audio_topology(audio_channels, chs)) audio_added.store(true);
                audio_channels = chs;
#ifdef RCS_STEM_TEST
                audio_chosen.store(true);
#endif
            }
            emit("{\"event\":\"audio_ok\",\"count\":" + std::to_string(chs.size()) + "}");
        } else if (cmd == "watch") {
            watch_audio.store(j.flag("on", false));
            refresh_watch();
        } else if (cmd == "camera_out") {
            camera_want.store(j.flag("on", false));
        } else if (cmd == "preview") {
            bool en = j.flag("enabled", true);
            preview_enabled.store(en);
            if (j.get("maxW")) pv_max_w.store(even_dim(uint32_t(j.i64("maxW", 1280)), 320, 1920));
            if (j.get("maxH")) pv_max_h.store(even_dim(uint32_t(j.i64("maxH", 720)), 180, 1080));
            if (j.get("fps")) pv_fps.store(uint32_t(std::clamp<int64_t>(j.i64("fps", 60), 1, 60)));
            emit("{\"event\":\"preview_ok\",\"enabled\":" + std::string(en ? "true" : "false") + "}");
        } else if (cmd == "arm") {
            EncodeProfile p;
            p.native_size = j.flag("nativeSize", false);
            p.width = even_dim(uint32_t(j.i64("width", 1920)));
            p.height = even_dim(uint32_t(j.i64("height", 1080)));
            p.fps = (j.i64("fps", 60) == 30) ? 30u : 60u;
            p.bitrate_mbps = uint32_t(std::clamp<int64_t>(j.i64("bitrateMbps", 16), 2, 80));
            p.replay_ms = uint32_t(std::clamp<int64_t>(j.i64("replayMs", 30000), 5000, 1860000));
            // More than a minute never waits in memory.
            p.on_drive = j.flag("onDrive", false) || p.replay_ms > 60000;
            p.parts = j.flag("parts", false);
            {
                std::lock_guard<std::mutex> lk(state_mu);
                if ((armed.load() || arm_pending.load()) && want_encoder.load()) return; // duplicate Arm is idempotent
                if (capture_session_busy.load() && want_encoder.load() && recording_flag.load()) {
                    pending_on_drive = p.on_drive;
                    pending_ms.store(p.replay_ms);
                    pending_replay_ms = p.replay_ms; // size, rate and encoder stay the recording's
                    arm_pending.store(true);
                    emit(R"({"event":"arming"})");
                    return;
                }
                if (capture_session_busy.load()) {
                    emit(R"({"event":"error","message":"Stop the current recording or wait for capture to finish before arming replay."})");
                    return;
                }
                capture_session_busy.store(true);
                requested_profile = p;
                requested_encoder_id = j.str("encoderId");
                if (requested_encoder_id.empty()) requested_encoder_id = "auto";
                if (j.get("outDir")) out_dir = j.str("outDir");
                armed.store(true);
                want_encoder.store(true);
            }
            emit(R"({"event":"arming"})");
        } else if (cmd == "record_start") {
            EncodeProfile p;
            p.native_size = j.flag("nativeSize", false);
            p.width = even_dim(uint32_t(j.i64("width", 1920)));
            p.height = even_dim(uint32_t(j.i64("height", 1080)));
            p.fps = (j.i64("fps", 60) == 30) ? 30u : 60u;
            p.bitrate_mbps = uint32_t(std::clamp<int64_t>(j.i64("bitrateMbps", 16), 2, 80));
            p.replay_ms = uint32_t(std::clamp<int64_t>(j.i64("replayMs", 30000), 5000, 1860000));
            // More than a minute never waits in memory.
            p.on_drive = j.flag("onDrive", false) || p.replay_ms > 60000;
            p.parts = j.flag("parts", false);
            std::string dir = j.str("outDir");
            if (dir.empty()) {
                emit("{\"event\":\"error\",\"message\":\"Missing output folder for recording.\"}");
                return;
            }
            {
                std::lock_guard<std::mutex> lk(state_mu);
                if (recording_flag.load()) return; // never reset an in-progress writer
                if (record_stop_pending.load() || (capture_session_busy.load() && !want_encoder.load())) {
                    emit(R"({"event":"error","message":"Wait for recording to finish saving."})");
                    return;
                }
                out_dir = dir;
                record_with_replay.store(j.flag("withReplay", false));
                recording_flag.store(true);
                if (!want_encoder.load()) {
                    capture_session_busy.store(true);
                    requested_profile = p;
                    requested_encoder_id = j.str("encoderId");
                    if (requested_encoder_id.empty()) requested_encoder_id = "auto";
                    want_encoder.store(true);
                }
            }
            emit(R"({"event":"record_starting"})");
        } else if (cmd == "record_stop") {
            if (record_stop_pending.load()) return;
            if (!recording_flag.exchange(false) && !recorder.is_pending_or_recording()) {
                emit(R"({"event":"record_stopped"})");
                return;
            }
            record_stop_pending.store(true);
            release_encoder_after_recording();
            emit(R"({"event":"record_stopping"})");
        } else if (cmd == "save") {
            if (!armed.load() || !encoder_ready.load() || !ring.ready() || (encode_audio_requested.load() && audio.failed())) {
                emit("{\"event\":\"error\",\"message\":\"Replay buffer is not ready or audio capture has failed.\"}");
                return;
            }
            std::string dir = j.str("outDir");
            if (dir.empty()) {
                std::lock_guard<std::mutex> lk(state_mu);
                dir = out_dir;
            }
            if (saving.exchange(true)) {
                emit("{\"event\":\"error\",\"message\":\"A replay save is already in progress.\"}");
                return;
            }
            SaveAsk ask{ dir, uint32_t(std::clamp<int64_t>(j.i64("lastMs", 0), 0, 1860000)), j.flag("fresh", false),
                qpc_100ns() + std::clamp<int64_t>(j.i64("afterMs", 0), 0, 60000) * 10000 };
            if (j.i64("afterMs", 0) > 0) {
                std::lock_guard<std::mutex> lk(ask_mu);
                later_save = std::move(ask); // the capture loop writes it when that time has passed
            } else start_save(ask);
        } else if (cmd == "disarm") {
            // Ends replay only. A running recording keeps the encoder.
            {
                std::lock_guard<std::mutex> lk(state_mu);
                armed.store(false); arm_pending.store(false);
                if (!recording_flag.load()) want_encoder.store(false);
            }
            finish_later_save(true);
            ring.clear();
            if (auto p = parts_now()) p->clear();
            emit(R"({"event":"disarmed"})");
        } else if (cmd == "stop") {
            armed.store(false); arm_pending.store(false);
            if (recording_flag.exchange(false) || recorder.is_pending_or_recording()) record_stop_pending.store(true);
            want_encoder.store(false);
            emit(R"({"event":"stopping"})");
        } else if (cmd == "screenshot") {
            Shot s{ j.str("path"), j.str("layer") };
            std::lock_guard<std::mutex> lk(state_mu);
            if (!s.path.empty() && shots.size() < 8) shots.push_back(std::move(s));
        } else if (cmd == "browser_frame") {
            std::string id = j.str("id");
            std::string path = j.str("path");
            if (!id.empty() && !path.empty()) sources.push_browser_frame(id, path);
        } else if (cmd == "status") {
            if (watch_audio.load()) refresh_watch();
            uint64_t held_ms = 0, target_ms = 30000;
            size_t used_b = 0, cap_b = 0;
            double actual_mbps = 0.0;
            ring.stats(held_ms, target_ms, used_b, cap_b, actual_mbps);
            EncodeProfile prof;
            std::string encoder_name, encoder_id;
            { std::lock_guard<std::mutex> lk(state_mu); prof = encoder_ready.load() ? active_profile : requested_profile; encoder_name = active_encoder_name; encoder_id = active_encoder_id; }

            std::ostringstream os;
            os << "{\"event\":\"status\""
               << ",\"armed\":" << (is_armed() ? "true" : "false")
               << ",\"replayReady\":" << (is_armed() && ring.ready() && !(encode_audio_requested.load() && audio.failed()) ? "true" : "false")
               << ",\"recording\":" << (recorder.is_recording() ? "true" : "false")
               << ",\"recordStarting\":" << (recording_flag.load() && !recorder.is_recording() ? "true" : "false")
               << ",\"recordStopping\":" << (record_stop_pending.load() ? "true" : "false")
               << ",\"encoderName\":" << json_escape(encoder_name)
               << ",\"encoderId\":" << json_escape(encoder_id)
               << ",\"encoderHardware\":" << (!encoder_name.empty() ? "true" : "false")
               << ",\"gpuVendor\":" << json_escape(gpu_vendor())
               << ",\"recMs\":" << recorder.duration_ms()
               << ",\"heldMs\":" << held_ms
               << ",\"targetMs\":" << target_ms
               << ",\"ringBytes\":" << used_b + (parts_now() ? size_t(parts_now()->held_bytes()) : 0)
               << ",\"parts\":" << (parts_now() ? "true" : "false")
               << ",\"capBytes\":" << cap_b
               << ",\"actualFps\":" << actual_fps.load()
               << ",\"actualMbps\":" << actual_mbps
               << ",\"width\":" << prof.width
               << ",\"height\":" << prof.height
               << ",\"targetFps\":" << prof.fps
               << ",\"targetMbps\":" << prof.bitrate_mbps
               << ",\"encoded\":" << total_encoded.load()
               << ",\"dropped\":" << total_dropped.load()
               << ",\"hasAudio\":" << (audio.has_audio() ? "true" : "false")
               << ",\"previewFps\":" << pv_fps_est.load()
               << ",\"previewAgeMs\":" << last_preview_age_ms.load()
               << ",\"cameraOut\":" << (camera_want.load() ? "true" : "false")
               << ",\"cameraSeen\":" << (camera_seen.load() ? "true" : "false")
               << ",\"gpu\":" << json_escape(wide_to_utf8(gpu.desc.Description))
               << ",\"sources\":[";
            auto ss = sources.statuses();
            for (size_t i = 0; i < ss.size(); ++i) {
                if (i) os << ',';
                os << "{\"id\":" << json_escape(ss[i].id)
                   << ",\"kind\":" << json_escape(ss[i].kind)
                   << ",\"state\":" << json_escape(ss[i].state)
                   << ",\"w\":" << ss[i].width
                   << ",\"h\":" << ss[i].height
                   << ",\"error\":" << json_escape(ss[i].error) << '}';
            }
            os << "],\"levels\":[";
            auto lv = audio.levels();
            for (size_t i = 0; i < lv.size(); ++i) {
                if (i) os << ',';
                os << "{\"id\":" << json_escape(lv[i].id)
                   << ",\"endpoint\":" << json_escape(lv[i].endpoint_id)
                   << ",\"rms\":" << lv[i].rms_dbfs
                   << ",\"peak\":" << lv[i].peak_dbfs
                   << ",\"peakHold\":" << lv[i].peak_hold_dbfs
                   << ",\"left\":" << lv[i].side_dbfs[0]
                   << ",\"right\":" << lv[i].side_dbfs[1]
                   << ",\"clip\":" << (lv[i].clipping ? "true" : "false")
                   << ",\"lost\":" << (lv[i].lost ? "true" : "false")
                   << ",\"error\":" << json_escape(lv[i].error) << '}';
            }
            os << "]}";
            emit(os.str());
        }
    }
};

} // namespace rc
