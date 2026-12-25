#pragma once
// A/B candidate only. No active spin or synthetic frame timestamps. Bound each wait
// so the render owner can service asynchronous encoder events and shutdown promptly.
class ReplayFrameWait {
    HANDLE timer_ = CreateWaitableTimerExW(nullptr,nullptr,CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,TIMER_MODIFY_STATE|SYNCHRONIZE);
public:
    ReplayFrameWait() = default; ReplayFrameWait(const ReplayFrameWait&) = delete;
    ~ReplayFrameWait(){if(timer_)CloseHandle(timer_);}
    void wait(long long remaining100ns) {
        if(remaining100ns<=0)return;
        if(timer_){
            LARGE_INTEGER due{};due.QuadPart=-std::min<long long>(remaining100ns,80000);
            if(SetWaitableTimerEx(timer_,&due,0,nullptr,nullptr,nullptr,0) &&
                WaitForSingleObject(timer_,32)==WAIT_OBJECT_0)return;
            CloseHandle(timer_);timer_=nullptr;
        }
        // Preserve the original behavior on unsupported Windows versions or timer failure.
        auto us=remaining100ns/10;
        if(us>1500)std::this_thread::sleep_for(std::chrono::microseconds(std::min<long long>(us-1000,2000)));
        else std::this_thread::yield();
    }
};