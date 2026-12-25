// One staged source candidate, one retained finalized picture, no invented PTS.
// Generic resource ownership permits pure tests of the same flow used by GPU ingress.
#pragma once
#include "native_frame_selector.hpp"
#include <optional>
#include <utility>
#include <stdexcept>
namespace replay::experiment {
using cadence::Tick;using cadence::Action;
template<class Buffer> class PacedInput {
    struct Kept { Tick qpc; Buffer picture; };
    cadence::FrameSelector selector_;std::optional<Kept> previous_;bool active_=true;
public:
    explicit PacedInput(unsigned fps):selector_(fps){}
    bool has_finalized()const noexcept{return previous_.has_value();}
    void revoke()noexcept { active_=false;previous_.reset(); }
    // stage() copies incoming pixels into the SINGLE reusable candidate; freeze()
    // obtains an independent bounded encoder slot from current candidate first.
    // emit(Buffer&&,begin,end) transfers an older finalized picture + two actual
    // timestamps. Any unwind revokes this instance; host discards its unpublished epoch.
    template<class Stage,class Freeze,class Emit>
    Action offer(Tick q,Stage&& stage,Freeze&& freeze,Emit&& emit){
        if(!active_)throw std::logic_error("closed cadence epoch");
        try{
            auto d=selector_.offer(q);
            switch(d.action){
            case Action::stage:case Action::replace:stage();break;
            case Action::skip:break;
            case Action::emit_and_stage:{
                auto next=freeze();
                if(previous_){emit(std::move(previous_->picture),previous_->qpc,d.emitted);previous_.reset();}
                previous_.emplace(Kept{d.emitted,std::move(next)});stage();break;
            }
            default:throw std::runtime_error("invalid compositor timestamp or source gap");
            }return d.action;
        }catch(...){revoke();throw;}
    }
    template<class Emit> void stop(Emit&& emit){
        if(!active_)throw std::logic_error("closed cadence epoch");
        try{
            auto last=selector_.take_tail();
            if(previous_){if(!last||*last<=previous_->qpc)throw std::runtime_error("discontinuous tail");
                emit(std::move(previous_->picture),previous_->qpc,*last);}
            revoke();
        }catch(...){revoke();throw;}
    }
};
} // namespace replay::experiment
