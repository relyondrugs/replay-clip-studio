// Integer-clock, phase-locked frame selection for timestamped capture. No Windows,
// codecs, allocation, or synthesized times. This header is NOT wired to capture yet.
#pragma once
#include <cstdint>
#include <optional>
#include <stdexcept>

namespace replay::cadence {

using Tick = std::uint64_t; // positive absolute compositor QPC in 100ns units
enum class Action { stage, replace, skip, emit_and_stage, invalid };
enum class Fault { none, zero_clock, backward_clock, discontinuity, inactive };

struct Decision {
    Action action;
    // Actual QPC of the PREVIOUS staged source frame, only for emit_and_stage.
    Tick emitted = 0;
    Fault fault = Fault::none;
};

class FrameSelector {
    static constexpr Tick tps = 10000000;
    const unsigned fps_;
    const Tick max_gap_;
    Tick origin_=0, last_input_=0, staged_=0, bucket_=0, error_=0, last_emitted_=0;
    bool active_=true;
    Decision reject(Fault f) noexcept { active_=false; staged_=0; return {Action::invalid,0,f}; }
public:
    explicit FrameSelector(unsigned fps, Tick max_gap=5000000) : fps_(fps), max_gap_(max_gap) {
        if(fps<1 || fps>240 || max_gap < (tps+fps-1)/fps)
            throw std::invalid_argument("frame rate or maximum clock gap is invalid");
    }
    // Caller opens a new generation/ring before reusing the object after loss.
    void reset() noexcept {
        origin_=last_input_=staged_=bucket_=error_=last_emitted_=0; active_=true;
    }
    Decision offer(Tick q) noexcept {
        if(!active_) return {Action::invalid,0,Fault::inactive};
        if(!q) return reject(Fault::zero_clock);
        if(!origin_) {origin_=last_input_=staged_=q;return {Action::stage};}
        if(q==last_input_)return {Action::skip}; // same WGC frame, not another slot
        if(q<last_input_)return reject(Fault::backward_clock);
        if(q-last_input_>max_gap_)return reject(Fault::discontinuity);
        last_input_=q;
        // Center buckets on the first compositor timestamp and exact rational target
        // grid. Split seconds/remainder: never multiply a large absolute QPC by fps.
        const Tick delta=q-origin_;
        const Tick scaled=(delta%tps)*fps_;
        const Tick local=(scaled+tps/2)/tps;
        const Tick target=(delta/tps)*fps_+local;
        const Tick centre=local*tps;
        const Tick error=scaled>=centre?scaled-centre:centre-scaled;
        if(target==bucket_){
            if(error>=error_)return {Action::skip}; // stable tie: keep earlier frame
            staged_=q;error_=error;return {Action::replace};
        }
        if(last_emitted_ && staged_-last_emitted_>max_gap_)return reject(Fault::discontinuity);
        Tick previous=staged_;last_emitted_=staged_;staged_=q;bucket_=target;error_=error;
        return {Action::emit_and_stage,previous};
    }
    // Graceful stop only. This is a REAL final source timestamp, suitable as the
    // end of the previous frame. It does NOT provide a duration for the final one.
    // On source loss/resize: don't flush; discard all unpublished frames/generation.
    std::optional<Tick> take_tail() noexcept {
        if(!active_||!staged_){active_=false;return std::nullopt;}
        active_=false;
        if(last_emitted_ && staged_-last_emitted_>max_gap_)return std::nullopt;
        return staged_;
    }
};
} // namespace replay::cadence
