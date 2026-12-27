#pragma once
#include "audio.hpp"
#include "gpu_compositor.hpp"

namespace rc {

// A small ISO BMFF free box keeps the logical route order with the MP4.
// Ordinary players skip it and play the first (stereo program) track.
inline std::string track_manifest(IMFMediaType* type) {
    UINT32 count=0,n=0;
    if(!type || FAILED(type->GetUINT32(StemCount,&count)) || count<3)return {};
    hr_check(type->GetBlobSize(StemNames,&n),"Read stem labels");
    std::string names(n,0);
    hr_check(type->GetBlob(StemNames,reinterpret_cast<BYTE*>(names.data()),n,nullptr),"Stem labels");
    return R"({"names":)"+names+"}";
}
inline void append_tracks(const std::string& path,const std::string& json){
    // Open an existing finalized MP4 only. Never create a labels-only file.
    std::fstream file;
    for(int retry=0;retry<12;++retry){
        file.open(std::filesystem::path(utf8_to_wide(path)),std::ios::binary|std::ios::in|std::ios::out);
        if(file)break;
        std::this_thread::sleep_for(std::chrono::milliseconds(25));
    }
    file.exceptions(std::ios::badbit|std::ios::failbit);
    file.seekg(0,std::ios::end);
    const uint64_t length=uint64_t(file.tellg());
    bool media=false,index=false;
    for(uint64_t pos=0;pos+8<=length;){
        file.seekg(pos);
        uint32_t raw;char type[4];
        file.read(reinterpret_cast<char*>(&raw),4).read(type,4);
        uint64_t size=_byteswap_ulong(raw),header=8;
        if(size==1){
            uint64_t large;
            file.read(reinterpret_cast<char*>(&large),8);
            size=_byteswap_uint64(large);header=16;
        }
        if(size<header||size>length-pos)throw std::runtime_error("Invalid MP4 box after encoding.");
        if(!memcmp(type,"moov",4)&&size>header)index=true;
        if(!memcmp(type,"mdat",4)&&size>header)media=true;
        pos+=size;
    }
    if(!index||!media)throw std::runtime_error("Save failed: incomplete MP4. Try saving the replay again.");
    if(json.empty())return;
    file.seekp(0,std::ios::end);
    UINT32 n=UINT32(json.size()),size=_byteswap_ulong(n+20);
    file.write(reinterpret_cast<char*>(&size),4).write("free",4).write(json.data(),n)
        .write(reinterpret_cast<char*>(&n),4).write("RCSSTEM1",8);
    file.close();
}
struct VideoPacket {
    int64_t qpc_100ns = 0;
    int64_t duration_100ns = 0;
    bool is_idr = false;
    std::vector<uint8_t> data;
};

// Replay video, packed one packet after another into 1 MiB blocks taken directly from
// Windows. Thousands of packets of different sizes on the normal heap leave gaps that
// are never handed back, so memory crept up for as long as replay ran. A block goes
// back to Windows with its last packet; a clip being saved keeps its own blocks.
class PacketBytes {
    std::shared_ptr<const uint8_t> bytes;
    size_t count = 0;
    friend class PacketStore;
public:
    const uint8_t* data() const { return bytes.get(); }
    size_t size() const { return count; }
    bool empty() const { return count == 0; }
};
class PacketStore {
    static constexpr size_t kBlock = 1ull << 20;
    std::shared_ptr<uint8_t> block;
    size_t used = 0, room = 0;
public:
    PacketBytes put(const std::vector<uint8_t>& v) {
        if (!block || v.size() > room - used) {
            const size_t size = std::max(kBlock, (v.size() + 0xFFFF) & ~size_t(0xFFFF));
            auto* p = static_cast<uint8_t*>(VirtualAlloc(nullptr, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE));
            if (!p) throw std::bad_alloc();
            block = std::shared_ptr<uint8_t>(p, [](uint8_t* q) { VirtualFree(q, 0, MEM_RELEASE); });
            used = 0; room = size;
        }
        std::memcpy(block.get() + used, v.data(), v.size());
        PacketBytes out;
        out.bytes = std::shared_ptr<const uint8_t>(block, block.get() + used);
        out.count = v.size();
        used += v.size();
        return out;
    }
    void clear() { block.reset(); used = room = 0; }
};
struct StoredVideo {
    int64_t qpc_100ns = 0;
    int64_t duration_100ns = 0;
    bool is_idr = false;
    PacketBytes data;
};

struct RingSnapshot {
    // Packet payloads are immutable after admission; snapshots retain ownership
    // without copying compressed video or audio bytes under the ring mutex.
    std::vector<std::shared_ptr<const StoredVideo>> video;
    std::vector<std::shared_ptr<const AudioPacket>> audio;
    ComPtr<IMFMediaType> video_type;
    ComPtr<IMFMediaType> audio_type;
    int64_t start_qpc = 0;
    int64_t end_qpc = 0;
};

struct SaveResult {
    bool ok = false;
    std::string path;
    std::string name;
    std::string error;
    uint64_t duration_ms = 0;
    uint64_t save_ms = 0;
    uint64_t frames = 0;
    bool has_audio = false;
};

inline bool is_annex_b_idr(const uint8_t* p, size_t n) {
    for (size_t i = 0; i + 4 < n; ++i) {
        if (p[i] == 0 && p[i + 1] == 0) {
            size_t hdr = 0;
            if (p[i + 2] == 1) hdr = i + 3;
            else if (i + 5 < n && p[i + 2] == 0 && p[i + 3] == 1) hdr = i + 4;
            if (hdr && hdr < n) {
                uint8_t nal = p[hdr] & 0x1F;
                if (nal == 5) return true;
                i = hdr;
            }
        }
    }
    return false;
}

inline std::string timestamp_stem(const char* prefix) {
    SYSTEMTIME st{};
    GetLocalTime(&st);
    char buf[96];
    std::snprintf(buf, sizeof(buf), "%s-%04d%02d%02d-%02d%02d%02d-%03d",
        prefix, st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds);
    return buf;
}

inline std::string unique_mp4_path(const std::string& dir, const char* prefix) {
    std::filesystem::create_directories(std::filesystem::path(utf8_to_wide(dir)));
    std::string stem = timestamp_stem(prefix);
    for (int attempt = 0; attempt < 100; ++attempt) {
        std::string name = attempt == 0 ? (stem + ".mp4") : (stem + "-" + std::to_string(attempt) + ".mp4");
        auto full = std::filesystem::path(utf8_to_wide(dir)) / utf8_to_wide(name);
        if (!std::filesystem::exists(full)) return wide_to_utf8(full.wstring());
    }
    return wide_to_utf8((std::filesystem::path(utf8_to_wide(dir)) / utf8_to_wide(stem + ".mp4")).wstring());
}

inline bool atomic_publish_file(const std::string& tmp_path, const std::string& final_path) {
    return MoveFileW(utf8_to_wide(tmp_path).c_str(), utf8_to_wide(final_path).c_str()) != FALSE;
}

// Writes compressed H.264 + optional AAC straight to MP4 using IMFSinkWriter (zero re-encoding!)
inline ComPtr<IMFSinkWriter> open_passthrough_writer(
    const std::string& mp4_path,
    IMFMediaType* video_type,
    IMFMediaType* audio_type,
    DWORD& out_v_stream,
    DWORD& out_a_stream,
    bool& out_has_audio)
{
    out_v_stream = 0;
    out_a_stream = DWORD(-1);
    out_has_audio = false;

    ComPtr<IMFAttributes> attr;
    hr_check(MFCreateAttributes(&attr, 2), "writer attr");
    attr->SetUINT32(MF_SINK_WRITER_DISABLE_THROTTLING, TRUE);
    // Explicitly specify MP4 container so temp filenames always mux cleanly!
    attr->SetGUID(MF_TRANSCODE_CONTAINERTYPE, MFTranscodeContainerType_MPEG4);

    // Also double-check video_type has valid output stream attributes
    ComPtr<IMFSinkWriter> writer;
    hr_check(MFCreateSinkWriterFromURL(utf8_to_wide(mp4_path).c_str(), nullptr, attr.Get(), &writer), "MFCreateSinkWriterFromURL");

    // Copy video output type directly (preserves SPS/PPS sequence header, BT.709, profile, size, fps)
    ComPtr<IMFMediaType> vtype;
    hr_check(MFCreateMediaType(&vtype), "vtype");
    hr_check(video_type->CopyAllItems(vtype.Get()), "copy vtype");
    hr_check(writer->AddStream(vtype.Get(), &out_v_stream), "AddStream video");
    hr_check(writer->SetInputMediaType(out_v_stream, vtype.Get(), nullptr), "SetInputMediaType video");

    if (audio_type) {
        ComPtr<IMFMediaType> atype;
        hr_check(MFCreateMediaType(&atype), "atype");
        hr_check(audio_type->CopyAllItems(atype.Get()), "copy atype");
        UINT32 count=1;
        audio_type->GetUINT32(StemCount,&count);
        atype->DeleteItem(StemCount);atype->DeleteItem(StemNames);
        for(UINT32 i=0;i<count;++i){
            DWORD idx=0;
            hr_check(writer->AddStream(atype.Get(),&idx),"Add AAC stream");
            if(!i)out_a_stream=idx;
            if(idx!=out_a_stream+i)throw std::runtime_error("Unexpected AAC stream order");
            hr_check(writer->SetInputMediaType(idx,atype.Get(),nullptr),"Set AAC stream");
        }
        out_has_audio=true;
    }
    hr_check(writer->BeginWriting(), "BeginWriting");
    return writer;
}

template<class Bytes> void write_compressed_sample(
    IMFSinkWriter* writer,
    DWORD stream_idx,
    const Bytes& data,
    int64_t pts_100ns,
    int64_t dur_100ns,
    bool clean_point)
{
    if (data.empty()) return;
    ComPtr<IMFMediaBuffer> buf;
    hr_check(MFCreateMemoryBuffer(DWORD(data.size()), &buf), "MFCreateMemoryBuffer");
    BYTE* dst = nullptr;
    hr_check(buf->Lock(&dst, nullptr, nullptr), "buf lock");
    std::memcpy(dst, data.data(), data.size());
    buf->Unlock();
    buf->SetCurrentLength(DWORD(data.size()));

    ComPtr<IMFSample> sample;
    hr_check(MFCreateSample(&sample), "MFCreateSample");
    sample->AddBuffer(buf.Get());
    sample->SetSampleTime(std::max<int64_t>(0, pts_100ns));
    sample->SetSampleDuration(std::max<int64_t>(1, dur_100ns));
    if (clean_point) sample->SetUINT32(MFSampleExtension_CleanPoint, TRUE);
    hr_check(writer->WriteSample(stream_idx, sample.Get()), "WriteSample");
}

inline SaveResult save_snapshot_mp4(const RingSnapshot& snap, const std::string& out_dir) {
    SaveResult res;
    auto t0 = std::chrono::steady_clock::now();
    if (snap.video.empty() || !snap.video_type) {
        res.error = "Replay buffer is not ready yet.";
        return res;
    }
    std::string final_path, tmp_path;
    try {
        final_path = unique_mp4_path(out_dir, "Replay");
        tmp_path = final_path + ".saving.mp4";
        DWORD v_idx = 0, a_idx = DWORD(-1);
        bool has_audio = false;
        auto writer = open_passthrough_writer(
            tmp_path,
            snap.video_type.Get(),
            snap.audio.empty() ? nullptr : snap.audio_type.Get(),
            v_idx, a_idx, has_audio);

        const int64_t base_qpc = snap.start_qpc;
        int64_t last_v_pts = -1;
        for (const auto& packet : snap.video) {
            const auto& vp = *packet;
            int64_t pts = std::max<int64_t>(0, vp.qpc_100ns - base_qpc);
            if (pts <= last_v_pts) pts = last_v_pts + 1;
            last_v_pts = pts;
            write_compressed_sample(writer.Get(), v_idx, vp.data, pts, vp.duration_100ns, vp.is_idr);
        }
        if (has_audio && a_idx != DWORD(-1)) {
            std::array<int64_t,9> last_a_pts;last_a_pts.fill(-1);
            for (const auto& packet : snap.audio) {
                const auto& ap = *packet;
                if (ap.track >= last_a_pts.size()) throw std::runtime_error("Invalid audio track index.");
                if (ap.qpc_100ns < base_qpc || ap.qpc_100ns > snap.end_qpc + 1000000) continue;
                int64_t pts = std::max<int64_t>(0, ap.qpc_100ns - base_qpc);
                if (pts <= last_a_pts[ap.track]) pts = last_a_pts[ap.track] + 1;
                last_a_pts[ap.track] = pts;
                write_compressed_sample(writer.Get(), a_idx+ap.track, ap.data, pts, ap.duration_100ns, true);
            }
        }
        hr_check(writer->Finalize(), "Finalize");
        writer.Reset();

        append_tracks(tmp_path,has_audio?track_manifest(snap.audio_type.Get()):std::string{});
        if (!atomic_publish_file(tmp_path, final_path)) {
            throw std::runtime_error("Failed to publish saved MP4.");
        }
        res.ok = true;
        res.path = final_path;
        res.name = wide_to_utf8(std::filesystem::path(utf8_to_wide(final_path)).filename().wstring());
        res.duration_ms = uint64_t(std::max<int64_t>(0, (snap.end_qpc - snap.start_qpc) / 10000));
        res.frames = snap.video.size();
        res.has_audio = has_audio;
        res.save_ms = uint64_t(std::chrono::duration_cast<std::chrono::milliseconds>(
            std::chrono::steady_clock::now() - t0).count());
    } catch (const std::exception& e) {
        if (!tmp_path.empty()) DeleteFileW(utf8_to_wide(tmp_path).c_str());
        res.ok = false;
        res.error = e.what();
    }
    return res;
}

// ---------------- Dynamic Compressed Replay Ring ----------------
class ReplayRing {
    std::mutex mu;
    std::deque<std::shared_ptr<const StoredVideo>> video;
    PacketStore store;
    std::deque<std::shared_ptr<const AudioPacket>> audio;
    size_t video_bytes = 0;
    size_t audio_bytes = 0;
    uint64_t target_ms = 30000;
    size_t cap_bytes = 128ull << 20;
    ComPtr<IMFMediaType> video_type;
    ComPtr<IMFMediaType> audio_type;
    std::vector<uint8_t> silence; // one packet, for tracks that began later

    void trim_audio_locked(int64_t cutoff) {
        while (!audio.empty() && audio.front()->qpc_100ns < cutoff) {
            audio_bytes -= audio.front()->data.size();
            audio.pop_front();
        }
    }

    void trim_locked() {
        const int64_t keep_ticks = int64_t(target_ms) * 10000LL;
        if (!video.empty()) trim_audio_locked(video.front()->qpc_100ns - 5000000LL);
        while (!video.empty()) {
            int64_t newest = video.back()->qpc_100ns + video.back()->duration_100ns;
            bool over_time = (newest - video.front()->qpc_100ns) > keep_ticks + 12000000LL;
            bool over_mem = (video_bytes + audio_bytes) > cap_bytes;
            if (!over_time && !over_mem) break;
            // Drop up to next IDR so buffer ALWAYS starts on a decodable keyframe!
            size_t drop_end = 1;
            while (drop_end < video.size() && !video[drop_end]->is_idr) ++drop_end;
            if (drop_end >= video.size()) {
                // A broken encoder may stop producing clean points. Never retain an
                // unbounded GOP: drop it and reject predictive input until the next IDR.
                video.clear();
                store.clear();
                video_bytes = 0;
                audio.clear();
                audio_bytes = 0;
                break;
            }
            for (size_t i = 0; i < drop_end; ++i) {
                video_bytes -= video.front()->data.size();
                video.pop_front();
            }
        }
        if (!video.empty()) trim_audio_locked(video.front()->qpc_100ns - 5000000LL);
        // While waiting for a keyframe, retain only a bounded recent audio tail.
        if (!audio.empty() && video.empty()) trim_audio_locked(audio.back()->qpc_100ns - 5000000LL);
        const size_t audio_limit = std::min<size_t>(64ull << 20, cap_bytes);
        while (!audio.empty() && (audio_bytes > audio_limit || audio_bytes + video_bytes > cap_bytes)) {
            audio_bytes -= audio.front()->data.size();
            audio.pop_front();
        }
    }

public:
    void configure(uint32_t replay_ms, uint32_t bitrate_mbps, bool with_audio) {
        std::lock_guard<std::mutex> lk(mu);
        video.clear();
        audio.clear();
        store.clear();
        video_bytes = 0;
        audio_bytes = 0;
        video_type.Reset();
        audio_type.Reset();
        size_locked(replay_ms, bitrate_mbps, with_audio);
    }
    // Empties the buffer for a new length; the running encoder's types stay valid.
    void restart(uint32_t replay_ms, uint32_t bitrate_mbps, bool with_audio) {
        std::lock_guard<std::mutex> lk(mu);
        video.clear();
        audio.clear();
        store.clear();
        video_bytes = 0;
        audio_bytes = 0;
        size_locked(replay_ms, bitrate_mbps, with_audio);
    }

private:
    void size_locked(uint32_t replay_ms, uint32_t bitrate_mbps, bool with_audio) {
        target_ms = replay_ms;
        // Dynamic sizing with 1.4x headroom for VBR peaks & GOP boundaries, capped at 512 MiB
        double bytes_per_sec = (double(bitrate_mbps) * 1000000.0 + (with_audio ? 256000.0 : 0.0)) / 8.0;
        size_t need = static_cast<size_t>(bytes_per_sec * (double(replay_ms) / 1000.0) * 1.4) + (16ull << 20);
        cap_bytes = std::clamp<size_t>(need, 64ull << 20, 512ull << 20);
    }

public:

    void set_video_type(IMFMediaType* t) { std::lock_guard<std::mutex> lk(mu); video_type = t; }
    void set_audio_type(IMFMediaType* t, std::vector<uint8_t> quiet = {}) {
        std::lock_guard<std::mutex> lk(mu);
        audio_type = t;
        silence = std::move(quiet);
    }

    void push_video(VideoPacket&& p) {
        std::lock_guard<std::mutex> lk(mu);
        if (p.data.empty() || p.data.size() > cap_bytes) {
            // Losing a compressed packet can invalidate following predictive frames.
            video.clear(); audio.clear(); store.clear(); video_bytes = audio_bytes = 0;
            return;
        }
        if (video.empty() && !p.is_idr) return; // first packet must decode independently
        auto packet = std::make_shared<const StoredVideo>(StoredVideo{ p.qpc_100ns, p.duration_100ns, p.is_idr, store.put(p.data) });
        video_bytes += packet->data.size();
        video.push_back(std::move(packet));
        trim_locked();
    }

    void push_audio(AudioPacket&& p) {
        std::lock_guard<std::mutex> lk(mu);
        if (p.data.empty() || p.data.size() > std::min<size_t>(64ull << 20, cap_bytes)) return;
        auto packet = std::make_shared<const AudioPacket>(std::move(p));
        audio_bytes += packet->data.size();
        audio.push_back(std::move(packet));
        trim_locked();
    }

    void stats(uint64_t& held_ms, uint64_t& out_target_ms, size_t& used_bytes, size_t& out_cap_bytes, double& actual_mbps) {
        std::lock_guard<std::mutex> lk(mu);
        out_target_ms = target_ms;
        used_bytes = video_bytes + audio_bytes;
        out_cap_bytes = cap_bytes;
        if (video.size() < 2) { held_ms = 0; actual_mbps = 0.0; return; }
        int64_t span = (video.back()->qpc_100ns + video.back()->duration_100ns) - video.front()->qpc_100ns;
        held_ms = uint64_t(std::max<int64_t>(0, span / 10000));
        double secs = double(held_ms) / 1000.0;
        actual_mbps = secs > 0.1 ? (double(video_bytes) * 8.0 / secs / 1000000.0) : 0.0;
    }

    bool ready() {
        std::lock_guard<std::mutex> lk(mu);
        return video.size() >= 2 && video.front()->is_idr && bool(video_type);
    }

    RingSnapshot snapshot() {
        std::lock_guard<std::mutex> lk(mu);
        RingSnapshot s;
        if (video.empty()) return s;
        // Find first IDR at or after (end - target_ms)
        int64_t end_qpc = video.back()->qpc_100ns + video.back()->duration_100ns;
        int64_t want_start = end_qpc - int64_t(target_ms) * 10000LL;
        size_t start_idx = 0;
        for (size_t i = 0; i < video.size(); ++i) {
            if (video[i]->is_idr && video[i]->qpc_100ns <= want_start) start_idx = i;
        }
        // Make sure start_idx is an IDR
        while (start_idx < video.size() && !video[start_idx]->is_idr) ++start_idx;
        if (start_idx >= video.size()) return s;
        s.video.assign(video.begin() + start_idx, video.end());
        s.start_qpc = s.video.front()->qpc_100ns;
        s.end_qpc = s.video.back()->qpc_100ns + s.video.back()->duration_100ns;
        s.video_type = video_type;
        s.audio_type = audio_type;
        UINT32 tracks = 1;
        if (audio_type) audio_type->GetUINT32(StemCount, &tracks);
        std::array<int64_t, 9> head;
        head.fill(INT64_MAX);
        for (const auto& ap : audio) {
            if (ap->qpc_100ns >= s.start_qpc && ap->qpc_100ns <= s.end_qpc && ap->track < std::min<UINT32>(tracks, 9)) {
                s.audio.push_back(ap);
                head[ap->track] = std::min(head[ap->track], ap->qpc_100ns);
            }
        }
        if (audio_type) fill_heads(s, std::min<UINT32>(tracks, 9), head);
        return s;
    }

private:
    // A device added while replay ran has no sound from before that. Its track still
    // covers the whole clip, so it stays in step: silent, or, for what was the only
    // device until then, the sound that was recorded of it.
    void fill_heads(RingSnapshot& s, UINT32 tracks, std::array<int64_t, 9>& head) {
        const size_t before = s.audio.size();
        if (tracks > 1) {
            const int64_t joined = head[1];
            for (size_t i = 0; i < before; ++i) {
                const auto& ap = *s.audio[i];
                if (ap.track || !ap.solo || (joined != INT64_MAX && ap.qpc_100ns + ap.duration_100ns / 2 > joined)) continue;
                auto copy = std::make_shared<AudioPacket>(ap);
                copy->track = 1;
                head[1] = std::min(head[1], ap.qpc_100ns);
                s.audio.push_back(std::move(copy));
            }
        }
        if (!silence.empty()) for (UINT32 t = 0; t < tracks; ++t) {
            const int64_t end = head[t] == INT64_MAX ? s.end_qpc : head[t];
            for (int64_t k = 1;; ++k) {
                const int64_t at = end - k * 640000 / 3; // 1024 samples at 48 kHz
                if (at < s.start_qpc) break;
                auto quiet = std::make_shared<AudioPacket>();
                quiet->track = t;
                quiet->qpc_100ns = at;
                quiet->duration_100ns = 213333;
                quiet->data = silence;
                s.audio.push_back(std::move(quiet));
            }
        }
        if (s.audio.size() != before)
            std::stable_sort(s.audio.begin(), s.audio.end(), [](const auto& a, const auto& b) { return a->qpc_100ns < b->qpc_100ns; });
    }

public:

    void clear() {
        std::lock_guard<std::mutex> lk(mu);
        video.clear(); audio.clear(); store.clear();
        video_bytes = 0; audio_bytes = 0;
    }
};

// ---------------- Direct Continuous MP4 Recorder (OBS "Start Recording"!) ----------------
class DirectRecorder {
    std::mutex mu;
    ComPtr<IMFSinkWriter> writer;
    DWORD v_stream = 0, a_stream = DWORD(-1);
    bool has_audio = false;
    UINT32 a_tracks = 0; // fixed once the file is open; later devices are in track 0 only
    std::atomic<bool> active{false};
    bool pending_start = false;
    std::string pending_dir;
    std::string tmp_path, final_path, metadata;
    int64_t base_qpc = 0;
    int64_t last_v_pts = -1;std::array<int64_t,9> last_a_pts{};
    uint64_t v_frames = 0;
    std::string last_err;
    std::atomic<uint64_t> rec_ms{0};

public:
    bool is_recording() const { return active; }
    uint64_t duration_ms() const { return rec_ms.load(); }
    std::string failure() { std::lock_guard<std::mutex> lk(mu); return last_err; }

    // Deferred open: waits for the first IDR packet so MF_MT_MPEG_SEQUENCE_HEADER (SPS/PPS) is guaranteed populated!
    void request_start(const std::string& out_dir) {
        std::lock_guard<std::mutex> lk(mu);
        if (active || pending_start) return;
        pending_dir = out_dir;
        pending_start = true;
        base_qpc = 0;
        last_v_pts = -1;
        last_a_pts.fill(-1);
        v_frames = 0;
        last_err.clear();
        rec_ms.store(0);
    }

    bool is_pending_or_recording() {
        std::lock_guard<std::mutex> lk(mu);
        return active || pending_start;
    }

    void push_video_deferred(const VideoPacket& vp, IMFMediaType* vtype, IMFMediaType* atype) {
        std::lock_guard<std::mutex> lk(mu);
        if (pending_start && !active) {
            if (!vp.is_idr || !vtype) return;
            try {
                final_path = unique_mp4_path(pending_dir, "Recording");
                tmp_path = final_path + ".recording.mp4";
                metadata=track_manifest(atype);
                writer = open_passthrough_writer(tmp_path, vtype, atype, v_stream, a_stream, has_audio);
                a_tracks = 1;
                if (atype) atype->GetUINT32(StemCount, &a_tracks);
                base_qpc = vp.qpc_100ns;
                last_v_pts = -1;
                last_a_pts.fill(-1);
                v_frames = 0;
                rec_ms.store(0);
                pending_start = false;
                active = true;
            } catch (const std::exception& e) {
                last_err = e.what();
                pending_start = false;
                return;
            }
        }
        if (!active || !writer) return;
        int64_t pts = std::max<int64_t>(0, vp.qpc_100ns - base_qpc);
        if (pts <= last_v_pts) pts = last_v_pts + 1;
        last_v_pts = pts;
        try {
            write_compressed_sample(writer.Get(), v_stream, vp.data, pts, vp.duration_100ns, vp.is_idr);
            ++v_frames;
            rec_ms.store(uint64_t((pts + vp.duration_100ns) / 10000));
        } catch (const std::exception& e) {
            if (last_err.empty()) last_err = e.what();
        }
    }

    void start(const std::string& out_dir, IMFMediaType* vtype, IMFMediaType* atype) {
        std::lock_guard<std::mutex> lk(mu);
        if (active) return;
        final_path = unique_mp4_path(out_dir, "Recording");
        tmp_path = final_path + ".recording.mp4";
        metadata=track_manifest(atype);
        writer = open_passthrough_writer(tmp_path, vtype, atype, v_stream, a_stream, has_audio);
        a_tracks = 1;
        if (atype) atype->GetUINT32(StemCount, &a_tracks);
        base_qpc = 0;
        last_v_pts = -1;
        last_a_pts.fill(-1);
        v_frames = 0;
        rec_ms.store(0);
        active = true;
        last_err.clear();
    }

    void push_video(const VideoPacket& vp) {
        std::lock_guard<std::mutex> lk(mu);
        if (!active || !writer) return;
        if (base_qpc == 0) {
            if (!vp.is_idr) return; // ALWAYS start continuous recording on an IDR keyframe!
            base_qpc = vp.qpc_100ns;
        }
        int64_t pts = std::max<int64_t>(0, vp.qpc_100ns - base_qpc);
        if (pts <= last_v_pts) pts = last_v_pts + 1;
        last_v_pts = pts;
        try {
            write_compressed_sample(writer.Get(), v_stream, vp.data, pts, vp.duration_100ns, vp.is_idr);
            ++v_frames;
            rec_ms.store(uint64_t((pts + vp.duration_100ns) / 10000));
        } catch (const std::exception& e) {
            if (last_err.empty()) last_err = e.what();
        }
    }

    void push_audio(const AudioPacket& ap) {
        std::lock_guard<std::mutex> lk(mu);
        if (!active || !writer || !has_audio || base_qpc == 0) return;
        if (ap.qpc_100ns < base_qpc) return;
        if (ap.track >= a_tracks) return;
        if (ap.track >= last_a_pts.size()) { last_err = "Invalid audio track index."; return; }
        int64_t pts = std::max<int64_t>(0, ap.qpc_100ns - base_qpc);
        if (pts <= last_a_pts[ap.track]) pts = last_a_pts[ap.track] + 1;
        last_a_pts[ap.track] = pts;
        try {
            write_compressed_sample(writer.Get(), a_stream+ap.track, ap.data, pts, ap.duration_100ns, true);
        } catch (const std::exception& e) { if (last_err.empty()) last_err = e.what(); }
    }

    // Do not publish a silently incomplete recording. Preserve a private temporary
    // file for recovery, if possible, while releasing the sink and file handles.
    void abort() {
        std::lock_guard<std::mutex> lk(mu);
        active = false; pending_start = false;
        if (writer) { try { writer->Finalize(); } catch (...) {} writer.Reset(); }
        rec_ms.store(0);
    }

    SaveResult stop() {
        SaveResult res;
        std::lock_guard<std::mutex> lk(mu);
        if (!active && !pending_start) { res.error = "Not recording."; return res; }
        if (pending_start && !active) { pending_start = false; res.error = "Recording stopped before first keyframe."; return res; }
        active = false;
        pending_start = false;
        auto t0 = std::chrono::steady_clock::now();
        try {
            if (writer) {
                hr_check(writer->Finalize(), "Finalize recording");
                writer.Reset();
            }
            if (!last_err.empty()) {
                res.error = "Recording interrupted: " + last_err;
                last_err.clear(); rec_ms.store(0); return res;
            }
            if(v_frames)append_tracks(tmp_path,has_audio?metadata:std::string{});
            if (v_frames == 0 || !atomic_publish_file(tmp_path, final_path)) {
                DeleteFileW(utf8_to_wide(tmp_path).c_str());
                res.error = !last_err.empty() ? last_err : (v_frames == 0 ? "No video frames were recorded." : "Failed to save recording.");
                last_err.clear();
                return res;
            }
            last_err.clear();
            res.ok = true;
            res.path = final_path;
            res.name = wide_to_utf8(std::filesystem::path(utf8_to_wide(final_path)).filename().wstring());
            res.duration_ms = rec_ms.load();
            res.frames = v_frames;
            res.has_audio = has_audio;
            res.save_ms = uint64_t(std::chrono::duration_cast<std::chrono::milliseconds>(
                std::chrono::steady_clock::now() - t0).count());
        } catch (const std::exception& e) {
            DeleteFileW(utf8_to_wide(tmp_path).c_str());
            res.error = e.what();
        }
        rec_ms.store(0);
        return res;
    }
};

// ---------------- Hardware H.264 High Profile MFT Encoder (NVENC / QSV / AMF) ----------------
class VideoEncoder {
    static constexpr int kSlots = 8;

    struct SlotPool {
        std::array<std::atomic_bool, kSlots> free;
        SlotPool() { for (auto& f : free) f.store(true); }
        int acquire() {
            for (int i = 0; i < kSlots; ++i) if (free[i].exchange(false)) return i;
            return -1;
        }
        void release(int i) { if (i >= 0 && i < kSlots) free[i].store(true); }
    };

    struct ReturnCb final : IMFAsyncCallback {
        std::atomic<ULONG> refs{1};
        std::shared_ptr<SlotPool> pool;
        int slot;
        ReturnCb(std::shared_ptr<SlotPool> p, int s) : pool(std::move(p)), slot(s) {}
        HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
            if (!out) return E_POINTER;
            *out = nullptr;
            if (iid != __uuidof(IUnknown) && iid != __uuidof(IMFAsyncCallback)) return E_NOINTERFACE;
            *out = static_cast<IMFAsyncCallback*>(this);
            AddRef();
            return S_OK;
        }
        ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
        ULONG STDMETHODCALLTYPE Release() override { ULONG r = --refs; if (!r) delete this; return r; }
        HRESULT STDMETHODCALLTYPE GetParameters(DWORD*, DWORD*) override { return E_NOTIMPL; }
        HRESULT STDMETHODCALLTYPE Invoke(IMFAsyncResult*) override { pool->release(slot); return S_OK; }
    };

    static HRESULT set_u32_opt(ICodecAPI* c, const GUID& prop, ULONG val) {
        VARIANT v{};
        v.vt = VT_UI4;
        v.ulVal = val;
        return c->SetValue(&prop, &v);
    }

    static void setup_video_type(IMFMediaType* m, const GUID& fmt, uint32_t w, uint32_t h, uint32_t fps) {
        hr_check(m->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video), "major");
        hr_check(m->SetGUID(MF_MT_SUBTYPE, fmt), "subtype");
        hr_check(m->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive), "interlace");
        hr_check(MFSetAttributeSize(m, MF_MT_FRAME_SIZE, w, h), "size");
        hr_check(MFSetAttributeRatio(m, MF_MT_FRAME_RATE, fps, 1), "fps");
        hr_check(MFSetAttributeRatio(m, MF_MT_PIXEL_ASPECT_RATIO, 1, 1), "par");
        hr_check(m->SetUINT32(MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709), "primaries");
        hr_check(m->SetUINT32(MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709), "transfer");
        hr_check(m->SetUINT32(MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709), "matrix");
        hr_check(m->SetUINT32(MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235), "range");
    }

    GpuDevice& gpu;
    ComPtr<IMFActivate> activation;
    ComPtr<IMFTransform> mft;
    ComPtr<IMFMediaEventGenerator> events;
    ComPtr<ICodecAPI> codec;
    ComPtr<IMFDXGIDeviceManager> dxgi_mgr;
    ComPtr<IMFMediaType> out_type;
    std::shared_ptr<SlotPool> pool;
    std::array<ComPtr<ID3D11Texture2D>, kSlots> nv12_tex;
    std::array<ComPtr<ID3D11VideoProcessorOutputView>, kSlots> vp_out;
    std::map<LONGLONG, std::pair<int64_t, int64_t>> in_meta;
    int permits = 0;
    int64_t epoch_qpc = 0;
    int64_t next_idr_ts = 10000000;
    uint32_t W = 0, H = 0, FPS = 60, bitrate_bps = 16000000;
    std::atomic<uint64_t> encoded_count{0};
    std::atomic<uint64_t> dropped_count{0};
    bool header_known = false;
    std::string selected_name;
    std::string selected_id;

    GUID format = MFVideoFormat_H264;

    struct HardwareCandidate {
        std::string id, name;
        GUID format;
        ComPtr<IMFActivate> activate;
    };

    static std::string attribute_string(IMFAttributes* attrs, const GUID& key) {
        WCHAR* str = nullptr;
        UINT32 n = 0;
        if (FAILED(attrs->GetAllocatedString(key, &str, &n)) || !str) return {};
        struct Free { WCHAR* p; ~Free(){ CoTaskMemFree(p); } } free{str};
        return wide_to_utf8(std::wstring(str, n));
    }

    // H.264 first, so Auto keeps the format every player can open.
    static std::vector<HardwareCandidate> enumerate(GpuDevice& g) {
        auto all = enumerate(g, MFVideoFormat_H264, "H.264");
        for (auto [f, n] : { std::pair{ MFVideoFormat_HEVC, "HEVC" }, std::pair{ MFVideoFormat_AV1, "AV1" } })
            try { for (auto& c : enumerate(g, f, n)) all.push_back(std::move(c)); } catch (const std::exception&) {}
        return all;
    }
    static std::vector<HardwareCandidate> enumerate(GpuDevice& g, const GUID& format, const char* label) {
        ComPtr<IMFAttributes> a;
        hr_check(MFCreateAttributes(&a, 1), "encoder discovery attributes");
        hr_check(a->SetBlob(MFT_ENUM_ADAPTER_LUID, reinterpret_cast<BYTE*>(&g.desc.AdapterLuid), sizeof(LUID)), "encoder adapter identity");
        MFT_REGISTER_TYPE_INFO in_info{ MFMediaType_Video, MFVideoFormat_NV12 };
        MFT_REGISTER_TYPE_INFO out_info{ MFMediaType_Video, format };
        struct ActivationList {
            IMFActivate** all = nullptr;
            UINT32 count = 0;
            ~ActivationList() {
                if (all) { for (UINT32 i=0; i<count; ++i) if (all[i]) all[i]->Release(); CoTaskMemFree(all); }
            }
        } list;
        hr_check(MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            &in_info, &out_info, a.Get(), &list.all, &list.count), "MFTEnum2 hardware H.264");
        std::vector<HardwareCandidate> candidates;
        std::unordered_set<std::string> seen;
        for (UINT32 i = 0; i < list.count; ++i) {
            auto* act = list.all[i];
            std::string name = attribute_string(act, MFT_FRIENDLY_NAME_Attribute);
            std::string url = attribute_string(act, MFT_ENUM_HARDWARE_URL_Attribute);
            GUID clsid{};
            WCHAR guid[40]{};
            std::string id;
            if (SUCCEEDED(act->GetGUID(MFT_TRANSFORM_CLSID_Attribute, &clsid)) && StringFromGUID2(clsid, guid, 40))
                id = "mft:" + wide_to_utf8(guid);
            if (!url.empty()) id += "|" + url;
            if (id.empty()) id = "mft-name:" + name;
            if (name.empty()) name = std::string("Hardware ") + label + " (" + id + ")";
            if (!seen.insert(id).second) continue; // same activation identity advertised twice
            candidates.push_back({ id, name, format, ComPtr<IMFActivate>(act) });
        }
        return candidates;
    }

    void cleanup_candidate() noexcept {
        try {
            if (mft) mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if (activation) activation->ShutdownObject();
        } catch (...) {}
        events.Reset(); codec.Reset(); mft.Reset(); activation.Reset();
        out_type.Reset(); dxgi_mgr.Reset();
        for (auto& view : vp_out) view.Reset();
        for (auto& texture : nv12_tex) texture.Reset();
    }

public:
    static std::string options_json(GpuDevice& g) {
        auto options = enumerate(g);
        if (options.empty()) return "[]";
        std::string json = R"rc([{"id":"auto","name":"Auto (hardware)"})rc";
        for (const auto& choice : options) json += ",{\"id\":" + json_escape(choice.id) + ",\"name\":" + json_escape(choice.name) + ",\"codec\":\"" +
            (choice.format == MFVideoFormat_HEVC ? "hevc" : choice.format == MFVideoFormat_AV1 ? "av1" : "h264") + "\"}";
        return json + "]";
    }
    std::string name() const { return selected_name; }
    std::string id() const { return selected_id; }

    VideoEncoder(GpuDevice& g, ProgramRenderer& ren, uint32_t w, uint32_t h, uint32_t fps, uint32_t bitrate_mbps, const std::string& preferred_id = "auto")
        : gpu(g), W(w), H(h), FPS(fps), bitrate_bps(bitrate_mbps * 1000000u), pool(std::make_shared<SlotPool>())
    {
        auto candidates = enumerate(g);
        if (candidates.empty()) throw std::runtime_error("No hardware H.264 encoder was reported for the active GPU.");
        std::string failures;
        for (const auto& choice : candidates) {
            if (preferred_id != "auto" && !preferred_id.empty() && preferred_id != choice.id) continue;
            const bool automatic = preferred_id == "auto" || preferred_id.empty();
            if (automatic && choice.format != MFVideoFormat_H264) continue;
            format = choice.format;
            const bool h264 = format == MFVideoFormat_H264;
            activation = choice.activate;
            try {
        const HRESULT woke = activation->ActivateObject(IID_PPV_ARGS(&mft));
        GUID clsid{};
        // AMD refuses this way (0x8876086C) when the card drives no screen, yet the encoder
        // itself works. It gets our device below, so it runs on the right card.
        if (FAILED(woke) && SUCCEEDED(activation->GetGUID(MFT_TRANSFORM_CLSID_Attribute, &clsid)))
            CoCreateInstance(clsid, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&mft));
        if (!mft) hr_check(FAILED(woke) ? woke : E_FAIL, "Activate encoder");
        ComPtr<IMFAttributes> attrs;
        hr_check(mft->GetAttributes(&attrs), "MFT attrs");
        attrs->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK, TRUE);

        UINT reset_token = 0;
        hr_check(MFCreateDXGIDeviceManager(&reset_token, &dxgi_mgr), "DXGIDeviceManager");
        hr_check(dxgi_mgr->ResetDevice(g.dev.Get(), reset_token), "ResetDevice");
        hr_check(mft->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, reinterpret_cast<ULONG_PTR>(dxgi_mgr.Get())), "SET_D3D_MANAGER");

        hr_check(mft.As(&codec), "ICodecAPI");
        // High quality low-latency H.264 settings
        set_u32_opt(codec.Get(), CODECAPI_AVEncMPVGOPSize, FPS); // 1-second GOP for crisp replay boundaries
        set_u32_opt(codec.Get(), CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR);
        set_u32_opt(codec.Get(), CODECAPI_AVEncCommonMeanBitRate, bitrate_bps);
        set_u32_opt(codec.Get(), CODECAPI_AVEncCommonMaxBitRate, bitrate_bps + bitrate_bps / 2);
        set_u32_opt(codec.Get(), CODECAPI_AVEncCommonQualityVsSpeed, 65);
        set_u32_opt(codec.Get(), CODECAPI_AVEncH264CABACEnable, 1);
        set_u32_opt(codec.Get(), CODECAPI_AVEncCommonLowLatency, 1);
        set_u32_opt(codec.Get(), CODECAPI_AVEncMPVDefaultBPictureCount, 0);

        ComPtr<IMFMediaType> ot;
        hr_check(MFCreateMediaType(&ot), "ot");
        setup_video_type(ot.Get(), format, W, H, FPS);
        hr_check(ot->SetUINT32(MF_MT_AVG_BITRATE, bitrate_bps), "bitrate");
        // High profile (100) for dramatically cleaner motion & text vs Baseline (66)
        ot->SetUINT32(MF_MT_MPEG2_PROFILE, h264 ? UINT32(eAVEncH264VProfile_High) : 1u); // 1 = 8-bit Main for HEVC and AV1
        if (FAILED(mft->SetOutputType(0, ot.Get(), 0))) {
            if (h264) ot->SetUINT32(MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main);
            else ot->DeleteItem(MF_MT_MPEG2_PROFILE);
            hr_check(mft->SetOutputType(0, ot.Get(), 0), "SetOutputType H264");
        }

        ComPtr<IMFMediaType> it;
        hr_check(MFCreateMediaType(&it), "it");
        setup_video_type(it.Get(), MFVideoFormat_NV12, W, H, FPS);
        hr_check(mft->SetInputType(0, it.Get(), 0), "SetInputType NV12");

        hr_check(mft->GetOutputCurrentType(0, &out_type), "GetOutputCurrentType");
        hr_check(mft.As(&events), "IMFMediaEventGenerator");

        // Allocate bounded NV12 texture pool for VideoProcessor output -> NVENC input
        D3D11_TEXTURE2D_DESC td{};
        td.Width = W; td.Height = H;
        td.MipLevels = td.ArraySize = td.SampleDesc.Count = 1;
        td.Format = DXGI_FORMAT_NV12;
        td.Usage = D3D11_USAGE_DEFAULT;
        td.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ovd{};
        ovd.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
        for (int i = 0; i < kSlots; ++i) {
            hr_check(g.dev->CreateTexture2D(&td, nullptr, &nv12_tex[i]), "nv12 tex");
            hr_check(g.vd->CreateVideoProcessorOutputView(nv12_tex[i].Get(), ren.vp_enum.Get(), &ovd, &vp_out[i]), "vp_out");
        }

        hr_check(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0), "BEGIN_STREAMING");
        hr_check(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0), "START_OF_STREAM");
                selected_name = choice.name;
                selected_id = choice.id;
                return;
            } catch (const std::exception& e) {
                failures += (failures.empty() ? "" : "; ") + choice.name + ": " + e.what();
                cleanup_candidate();
            } catch (...) {
                failures += (failures.empty() ? "" : "; ") + choice.name + ": unknown initialization error";
                cleanup_candidate();
            }
        }
        if (failures.empty())
            throw std::runtime_error("Selected hardware encoder is unavailable on the active GPU. Choose Auto or another detected hardware encoder.");
        throw std::runtime_error("No selected hardware H.264 encoder could start: " + failures);
    }

    ~VideoEncoder() { cleanup_candidate(); }

    IMFMediaType* output_type() const { return out_type.Get(); }
    uint64_t encoded() const { return encoded_count.load(); }
    uint64_t dropped() const { return dropped_count.load(); }

    // Some drivers (AMD) announce their exact format with the first picture. That is normal;
    // the size and the format stay ours.
    void accept_new_output_type() {
        for (DWORD i = 0;; ++i) {
            ComPtr<IMFMediaType> t;
            hr_check(mft->GetOutputAvailableType(0, i, &t), "encoder output format");
            GUID sub{};
            if (FAILED(t->GetGUID(MF_MT_SUBTYPE, &sub)) || sub != format) continue;
            UINT32 w = 0, h = 0;
            if (FAILED(MFGetAttributeSize(t.Get(), MF_MT_FRAME_SIZE, &w, &h)) || !w) MFSetAttributeSize(t.Get(), MF_MT_FRAME_SIZE, W, H);
            else if (w != W || h != H) throw std::runtime_error("The encoder changed the picture size.");
            UINT32 rate = 0;
            if (FAILED(t->GetUINT32(MF_MT_AVG_BITRATE, &rate)) || !rate) t->SetUINT32(MF_MT_AVG_BITRATE, bitrate_bps);
            hr_check(mft->SetOutputType(0, t.Get(), 0), "new encoder output format");
            ComPtr<IMFMediaType> now;
            if (SUCCEEDED(mft->GetOutputCurrentType(0, &now)) && now) out_type = now;
            return;
        }
    }

    // An MP4 needs SPS and PPS up front. A driver that only puts them in the first picture
    // has them copied from there. True once nothing is left to do.
    bool keep_header(const uint8_t* p, size_t n) {
        UINT32 size = 0;
        if (format != MFVideoFormat_H264 || (SUCCEEDED(out_type->GetBlobSize(MF_MT_MPEG_SEQUENCE_HEADER, &size)) && size)) return true;
        std::vector<uint8_t> head;
        bool sps = false, pps = false;
        const auto start = [&](size_t i) { return i + 3 < n && !p[i] && !p[i + 1] && p[i + 2] == 1; };
        for (size_t i = 0; i + 3 < n; ++i) {
            if (!start(i)) continue;
            const uint8_t kind = p[i + 3] & 0x1F;
            if (kind == 5) break; // the picture itself
            size_t end = i + 3;
            while (end < n && !start(end)) ++end;
            if (kind == 7 || kind == 8) {
                size_t last = end;
                while (last < n && last > i + 4 && !p[last - 1]) --last; // zeros belong to the next start code
                head.push_back(0);
                head.insert(head.end(), p + i, p + last);
                (kind == 7 ? sps : pps) = true;
            }
            i = end - 1;
        }
        if (!sps || !pps) return false;
        ComPtr<IMFMediaType> t; // the old one may be in use for a clip
        hr_check(MFCreateMediaType(&t), "video header");
        hr_check(out_type->CopyAllItems(t.Get()), "video header");
        hr_check(t->SetBlob(MF_MT_MPEG_SEQUENCE_HEADER, head.data(), UINT32(head.size())), "video header");
        out_type = t;
        return true;
    }

    void drain_events(const std::function<void(VideoPacket&&)>& on_packet) {
        for (int i = 0; i < 32; ++i) {
            ComPtr<IMFMediaEvent> ev;
            HRESULT hr = events->GetEvent(MF_EVENT_FLAG_NO_WAIT, &ev);
            if (hr == MF_E_NO_EVENTS_AVAILABLE) break;
            hr_check(hr, "H.264 GetEvent");
            MediaEventType mt = MEUnknown;
            hr_check(ev->GetType(&mt), "H.264 event type");
            HRESULT event_status = S_OK;
            hr_check(ev->GetStatus(&event_status), "H.264 event status");
            hr_check(event_status, "H.264 transform event");
            if (mt == MEError) throw std::runtime_error("Hardware H.264 encoder emitted an error.");
            if (mt == METransformNeedInput) {
                ++permits;
            } else if (mt == METransformHaveOutput) {
                MFT_OUTPUT_STREAM_INFO osi{};
                hr_check(mft->GetOutputStreamInfo(0, &osi), "H.264 output stream info");
                MFT_OUTPUT_DATA_BUFFER odb{};
                ComPtr<IMFSample> alloc;
                if (!(osi.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))) {
                    hr_check(MFCreateSample(&alloc), "H.264 output sample");
                    ComPtr<IMFMediaBuffer> ob;
                    hr_check(MFCreateAlignedMemoryBuffer(std::max<DWORD>(osi.cbSize, 65536), osi.cbAlignment, &ob), "H.264 output buffer");
                    hr_check(alloc->AddBuffer(ob.Get()), "H.264 output sample buffer");
                    odb.pSample = alloc.Get();
                }
                DWORD status = 0;
                HRESULT ho = mft->ProcessOutput(0, 1, &odb, &status);
                if (odb.pEvents) odb.pEvents->Release();
                if (ho == MF_E_TRANSFORM_NEED_MORE_INPUT) continue;
                if (ho == MF_E_TRANSFORM_STREAM_CHANGE) { accept_new_output_type(); continue; }
                hr_check(ho, "H.264 ProcessOutput");
                ComPtr<IMFSample> s = alloc;
                if (!s && odb.pSample) s.Attach(odb.pSample);
                if (!s) continue;

                LONGLONG pts = 0;
                s->GetSampleTime(&pts);
                int64_t qpc = epoch_qpc + pts;
                int64_t dur = 10000000LL / FPS;
                auto it = in_meta.find(pts);
                if (it != in_meta.end()) {
                    qpc = it->second.first;
                    dur = it->second.second;
                    in_meta.erase(it);
                }
                ComPtr<IMFMediaBuffer> cbuf;
                if (SUCCEEDED(s->ConvertToContiguousBuffer(&cbuf)) && cbuf) {
                    BYTE* p = nullptr; DWORD len = 0;
                    if (SUCCEEDED(cbuf->Lock(&p, nullptr, &len)) && p && len > 0) {
                        UINT32 cp = 0;
                        bool idr = (SUCCEEDED(s->GetUINT32(MFSampleExtension_CleanPoint, &cp)) && cp != 0) || (format == MFVideoFormat_H264 && is_annex_b_idr(p, len));
                        // Capture finalized SPS/PPS header from MFT once stream has started
                        if (encoded_count.load() == 0) {
                            ComPtr<IMFMediaType> refreshed;
                            if (SUCCEEDED(mft->GetOutputCurrentType(0, &refreshed)) && refreshed) out_type = refreshed;
                        }
                        if (idr && !header_known) header_known = keep_header(p, len);
                        VideoPacket pkt;
                        pkt.qpc_100ns = qpc;
                        pkt.duration_100ns = dur;
                        pkt.is_idr = idr;
                        pkt.data.assign(p, p + len);
                        cbuf->Unlock();
                        ++encoded_count;
                        on_packet(std::move(pkt));
                    }
                }
            }
        }
    }

    bool submit_canvas(ProgramRenderer& ren, int64_t frame_qpc, int64_t dur_100ns) {
        if (permits <= 0) {
            ++dropped_count;
            return false;
        }
        int slot = pool->acquire();
        if (slot < 0) {
            ++dropped_count;
            return false;
        }
        bool callback_owns_slot = false;
        try {
            ren.blit_to_nv12(vp_out[slot].Get());
            if (!epoch_qpc) epoch_qpc = frame_qpc;
            LONGLONG ts = frame_qpc - epoch_qpc;
            if (ts == 0 || ts >= next_idr_ts) {
                set_u32_opt(codec.Get(), CODECAPI_AVEncVideoForceKeyFrame, 1);
                next_idr_ts = (ts / 10000000LL + 1) * 10000000LL;
            }
            ComPtr<IMFTrackedSample> tracked;
            hr_check(MFCreateTrackedSample(&tracked), "tracked");
            ComPtr<IMFSample> sample;
            hr_check(tracked.As(&sample), "sample");
            ComPtr<IMFMediaBuffer> pixels;
            hr_check(MFCreateDXGISurfaceBuffer(__uuidof(ID3D11Texture2D), nv12_tex[slot].Get(), 0, FALSE, &pixels), "dxgi buf");
            pixels->SetCurrentLength(W * H * 3 / 2);
            sample->AddBuffer(pixels.Get());
            sample->SetSampleTime(ts);
            sample->SetSampleDuration(dur_100ns);
            ComPtr<IMFAsyncCallback> ret;
            ret.Attach(new ReturnCb(pool, slot));
            hr_check(tracked->SetAllocator(ret.Get(), nullptr), "SetAllocator");
            callback_owns_slot = true; // MF now owns return notification, including failed ProcessInput
            HRESULT hr = mft->ProcessInput(0, sample.Get(), 0);
            if (FAILED(hr)) {
                if (hr != MF_E_NOTACCEPTING) hr_check(hr, "H.264 ProcessInput");
                permits = 0; // wait for the next explicit NeedInput rather than retrying a stale permit
                ++dropped_count;
                return false;
            }
            --permits;
            in_meta[ts] = { frame_qpc, dur_100ns };
            while (in_meta.size() > 32) in_meta.erase(in_meta.begin());
            return true;
        } catch (...) {
            if (!callback_owns_slot) pool->release(slot);
            ++dropped_count;
            throw; // GPU/device errors are fatal to this encoder lease, not silent frame drops
        }
    }
};

} // namespace rc
