// Shared candidate GPU pipeline. Accepts a retained capture item only; no source resolution/selection or arbitrary I/O.
#pragma once
#include "native_bound_capture.hpp"
#include "native_paced_input.hpp"
namespace replay::capture::experiment {
#define RCLP_EX_CHECK(x) ::replay::capture::ck((x),#x)
struct Slot {
    std::shared_ptr<FreeSlots> pool;int idx;
    explicit Slot(std::shared_ptr<FreeSlots> p):pool(std::move(p)),idx(pool->acquire()){
      if(idx<0)throw std::runtime_error("bounded encoder surface pool exhausted");
    }
    Slot(Slot&& s)noexcept:pool(std::move(s.pool)),idx(std::exchange(s.idx,-1)){}
    Slot(const Slot&)=delete;~Slot(){if(idx>=0)pool->free[idx]=true;}
};
// Fixed-size stage telemetry for explicitly owned fixture trials; no per-frame I/O.
struct Stages {
 uint64_t acquired=0,selected=0,replaced=0,skipped=0,submitted=0,encoded=0;
 uint64_t first=0,last=0,minGap=UINT64_MAX,maxGap=0,waitPermit=0,waitSlots=0,emptyPolls=0;
 long long priorMin=-1,requestedMin=-1,effectiveMin=-1;
 void ingress(uint64_t t){if(!first)first=t;if(last&&t>last){minGap=std::min(minGap,t-last);maxGap=std::max(maxGap,t-last);}last=t;++acquired;}
};
inline Outcome run_bound_paced(const BoundSource& src,wire::Pipe& pipe,const std::function<bool()>& stop,const Options& optIn={},Stages* telemetry=nullptr) {
 if(!src.item||!src.hwnd||!src.pid||!src.generation||!src.creationFiletime||!src.leaseState||!stop)
   throw std::invalid_argument("A bound capture item, pinned identity, and controls are required.");
 if(optIn.fps<1||optIn.fps>120||optIn.bitrate<100000||optIn.bitrate>100000000)
   throw std::invalid_argument("Invalid frame rate or bitrate.");
 Outcome result; Stages local; auto& counts=telemetry?*telemetry:local; bool publishedTerminal=false;
 auto terminal=[&](End e){result.reason=e;if(result.hello&&!publishedTerminal){pipe.send(wire::record(2,src.generation,result.published,0,0,0,(unsigned)e));publishedTerminal=true;}pipe.finish();};
 // Keep the same object throughout; never resolve by HWND again. Also independently listen
 // for closure so future host callbacks cannot mistake a retained dead item for a new window.
 auto closed=std::make_shared<std::atomic_bool>(false);auto item=src.item;
 auto closedEvent=item.Closed(winrt::auto_revoke,[closed](auto const&,auto const&){closed->store(true);});
 auto require_lease=[&]{auto r=src.leaseState();if(r!=End::running)throw Revoked{r};if(closed->load())throw Revoked{End::lost};};
 try {
 require_lease();if(stop()){terminal(End::stopped);return result;}
 const auto sz=item.Size();if(sz.Width<16||sz.Height<16||sz.Width>4096||sz.Height>4096||((sz.Width|sz.Height)&1))
    throw std::runtime_error("Source must be 16..4096 even physical pixels (no silent crop).");
 const UINT W=sz.Width,H=sz.Height,FPS=optIn.fps;
    Gpu g(W,H,FPS);auto activation=pick(g); struct ShutMft { IMFActivate* a; ~ShutMft(){a->ShutdownObject();} } shutdown{activation.Get()};Staging surfaces(g);
    auto free=std::make_shared<FreeSlots>();
    ComPtr<IMFTransform> tr;RCLP_EX_CHECK(activation->ActivateObject(IID_PPV_ARGS(&tr)));ComPtr<IMFAttributes> at;RCLP_EX_CHECK(tr->GetAttributes(&at));
    UINT32 aware=0;RCLP_EX_CHECK(at->GetUINT32(MF_SA_D3D11_AWARE,&aware));if(!aware)throw std::runtime_error("Hardware MFT not D3D11 aware.");
    RCLP_EX_CHECK(at->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK,TRUE));
    ComPtr<IMFDXGIDeviceManager> manager;UINT reset=0;RCLP_EX_CHECK(MFCreateDXGIDeviceManager(&reset,&manager));RCLP_EX_CHECK(manager->ResetDevice(g.dev.Get(),reset));
    RCLP_EX_CHECK(tr->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER,reinterpret_cast<ULONG_PTR>(manager.Get())));
    ComPtr<ICodecAPI> codec;RCLP_EX_CHECK(tr.As(&codec));RCLP_EX_CHECK(opt(codec.Get(),CODECAPI_AVEncMPVGOPSize,4*FPS));
    ComPtr<IMFMediaType> in,out;RCLP_EX_CHECK(MFCreateMediaType(&out));media(out.Get(),MFVideoFormat_H264,W,H,FPS);
    RCLP_EX_CHECK(out->SetUINT32(MF_MT_AVG_BITRATE,optIn.bitrate));RCLP_EX_CHECK(out->SetUINT32(MF_MT_MPEG2_PROFILE,66));RCLP_EX_CHECK(tr->SetOutputType(0,out.Get(),0));
    RCLP_EX_CHECK(MFCreateMediaType(&in));media(in.Get(),MFVideoFormat_NV12,W,H,FPS);RCLP_EX_CHECK(tr->SetInputType(0,in.Get(),0));
    RCLP_EX_CHECK(tr->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,0));RCLP_EX_CHECK(tr->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM,0));
    ComPtr<IMFMediaEventGenerator> events;RCLP_EX_CHECK(tr.As(&events));
    ComPtr<IDXGIDevice> idx;RCLP_EX_CHECK(g.dev.As(&idx));dx::Direct3D11::IDirect3DDevice devrt{nullptr};
    RCLP_EX_CHECK(CreateDirect3D11DeviceFromDXGIDevice(idx.Get(),reinterpret_cast<::IInspectable**>(winrt::put_abi(devrt))));

 auto pool=gc::Direct3D11CaptureFramePool::CreateFreeThreaded(devrt,dx::DirectXPixelFormat::B8G8R8A8UIntNormalized,2,sz);
 auto session=pool.CreateCaptureSession(item);session.IsCursorCaptureEnabled(false);
 // WGC's default capture interval can snap down to 56 fps at 280 Hz. This
 // capability is local to this capture session; no display settings change.
 // Allow upstream sampling 4x our target, then keep only real selected frames.
 if(FPS==60){if(auto timing=session.try_as<gc::IGraphicsCaptureSession5>()){
   counts.priorMin=timing.MinUpdateInterval().count();counts.requestedMin=10000000LL/(4*FPS);
   timing.MinUpdateInterval(winrt::Windows::Foundation::TimeSpan{counts.requestedMin});
   counts.effectiveMin=timing.MinUpdateInterval().count();
 }}bool captureClosed=false;
 auto close_source=[&]{if(!captureClosed){captureClosed=true;session.Close();pool.Close();}};
 struct Closer {decltype(close_source)& f;~Closer(){try{f();}catch(...){}}} closer{close_source};
 require_lease();if(stop()){close_source();terminal(End::stopped);return result;}session.StartCapture();require_lease();
 int permits=0;bool draining=false,drained=false;LONGLONG epoch=0,expectedOutputQpc=0,nextBoundary=10000000;
 std::map<LONGLONG,Meta> input;std::map<LONGLONG,bool> forced;
 auto drainUntil=std::chrono::steady_clock::time_point::max();
 bool stopping=false;
 ::replay::experiment::PacedInput<Slot> pace(FPS);
 // Invoked only with a permit and a true next selected compositor timestamp.
 auto submit=[&](Slot&& held,uint64_t begin,uint64_t end){
   require_lease();
   if(permits<1||held.idx<0||!begin||end<=begin||end-begin>5000000)
     throw std::runtime_error("unsafely bounded paced input");
   if(!epoch){epoch=LONGLONG(begin);pipe.send(wire::hello(src,epoch,W,H));result.hello=true;}
   const auto ts=LONGLONG(begin)-epoch,duration=LONGLONG(end-begin);
   if(ts>=nextBoundary){forced.emplace(ts,true);RCLP_EX_CHECK(opt(codec.Get(),CODECAPI_AVEncVideoForceKeyFrame,1));nextBoundary=(ts/10000000+1)*10000000;}
   ComPtr<IMFTrackedSample> tracked;RCLP_EX_CHECK(MFCreateTrackedSample(&tracked));ComPtr<IMFSample> sample;RCLP_EX_CHECK(tracked.As(&sample));
   ComPtr<IMFMediaBuffer> pixels;RCLP_EX_CHECK(MFCreateDXGISurfaceBuffer(__uuidof(ID3D11Texture2D),surfaces.nv[held.idx].Get(),0,FALSE,&pixels));
   RCLP_EX_CHECK(pixels->SetCurrentLength(W*H*3/2));RCLP_EX_CHECK(sample->AddBuffer(pixels.Get()));
   RCLP_EX_CHECK(sample->SetSampleTime(ts));RCLP_EX_CHECK(sample->SetSampleDuration(duration));
   const int idx=held.idx;ComPtr<IMFAsyncCallback> returned;returned.Attach(new SlotReturned(free,idx));
   RCLP_EX_CHECK(tracked->SetAllocator(returned.Get(),nullptr));held.idx=-1; // callback now exclusively owns return
   require_lease();RCLP_EX_CHECK(tr->ProcessInput(0,sample.Get(),0));--permits;
   if(!input.emplace(ts,Meta{LONGLONG(begin),duration,idx}).second||input.size()>32)throw std::runtime_error("MFT input bound");
   ++result.accepted;++counts.submitted;
 };
 while(!drained){
   require_lease();if(!pipe.healthy())throw std::runtime_error("output consumer lost");
   if(!stopping&&stop()){
     close_source();stopping=true;drainUntil=std::chrono::steady_clock::now()+std::chrono::seconds(3);
   }
   if(stopping&&std::chrono::steady_clock::now()>drainUntil)throw std::runtime_error("encoder stop timeout");
        for(unsigned eidx=0;eidx<24;++eidx){
            ComPtr<IMFMediaEvent> e;HRESULT h=events->GetEvent(MF_EVENT_FLAG_NO_WAIT,&e);if(h==MF_E_NO_EVENTS_AVAILABLE)break;RCLP_EX_CHECK(h);
            MediaEventType t;HRESULT st;RCLP_EX_CHECK(e->GetType(&t));RCLP_EX_CHECK(e->GetStatus(&st));RCLP_EX_CHECK(st);
            if(t==METransformNeedInput){if(++permits>32)throw std::runtime_error("MFT permit bound exceeded");}
            else if(t==METransformHaveOutput){
                MFT_OUTPUT_STREAM_INFO oi{};RCLP_EX_CHECK(tr->GetOutputStreamInfo(0,&oi));MFT_OUTPUT_DATA_BUFFER o{};ComPtr<IMFSample> allocated;
                if(!(oi.dwFlags&(MFT_OUTPUT_STREAM_PROVIDES_SAMPLES|MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))){
                    RCLP_EX_CHECK(MFCreateSample(&allocated));ComPtr<IMFMediaBuffer> ob;RCLP_EX_CHECK(MFCreateAlignedMemoryBuffer(oi.cbSize,oi.cbAlignment,&ob));RCLP_EX_CHECK(allocated->AddBuffer(ob.Get()));o.pSample=allocated.Get();}
                DWORD flags=0;auto h=tr->ProcessOutput(0,1,&o,&flags);if(o.pEvents)o.pEvents->Release();RCLP_EX_CHECK(h);
                ComPtr<IMFSample> s=allocated;if(!s&&o.pSample)s.Attach(o.pSample);if(!s)throw std::runtime_error("Empty output sample");
                LONGLONG pts;RCLP_EX_CHECK(s->GetSampleTime(&pts));auto it=input.find(pts);if(it==input.end())throw std::runtime_error("Missing exact corresponding WGC timestamp");
                const auto meta=it->second;input.erase(it);ComPtr<IMFMediaBuffer> data;RCLP_EX_CHECK(s->ConvertToContiguousBuffer(&data));BYTE* p=nullptr;DWORD used=0;
                RCLP_EX_CHECK(data->Lock(&p,nullptr,&used));
                wire::Bytes entry;
                try{
                    if(!used||used>wire::MAX||meta.duration<=0||meta.duration>5000000 ||meta.qpc<=0 ||
                       meta.qpc!=epoch+pts || (result.published==0?meta.qpc!=epoch : meta.qpc!=expectedOutputQpc))
                        throw std::runtime_error("Rejected AU bounds or timestamps.");
                    auto flags=wire::nal_flags(p,used);auto fk=forced.find(pts);
                    if((result.published==0||fk!=forced.end())&&flags!=3)throw std::runtime_error("Encoder failed to produce self-contained IDR.");
                    if(fk!=forced.end())forced.erase(fk);
                    entry=wire::record(1,src.generation,result.published,meta.qpc,meta.duration,used,flags);entry.insert(entry.end(),p,p+used);
                }catch(...){data->Unlock();throw;}
                RCLP_EX_CHECK(data->Unlock()); require_lease();pipe.send(std::move(entry));
                expectedOutputQpc=meta.qpc+meta.duration;++result.published;++counts.encoded;
            } else if(t==METransformDrainComplete){drained=true;break;}
        }


   if(stopping&&!draining&&(!pace.has_finalized()||permits>0)){
     pace.stop(submit);
     if(!result.accepted){drained=true;break;}
     RCLP_EX_CHECK(tr->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM,0));RCLP_EX_CHECK(tr->ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN,0));draining=true;
   }
   if(stopping||permits<1||free->used()>=SLOTS){if(!stopping){counts.waitPermit+=permits<1;counts.waitSlots+=free->used()>=SLOTS;}std::this_thread::sleep_for(std::chrono::milliseconds(2));continue;}
   auto frame=pool.TryGetNextFrame();if(!frame){++counts.emptyPolls;std::this_thread::sleep_for(std::chrono::milliseconds(2));continue;}
   auto actual=frame.ContentSize();if(actual.Width!=sz.Width||actual.Height!=sz.Height)throw Revoked{End::resized};
   require_lease();const auto t=frame.SystemRelativeTime().count();
   if(t<=0||std::abs(t-clock100())>100000000LL)throw std::runtime_error("bad WGC compositor clock");
   counts.ingress(uint64_t(t));const auto decision=pace.offer(t,[&]{ // one candidate BGRA texture; replacing does not perform any conversion
     require_lease();
     auto access=frame.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
     ComPtr<ID3D11Texture2D> raw;RCLP_EX_CHECK(access->GetInterface(IID_PPV_ARGS(&raw)));D3D11_TEXTURE2D_DESC d{};raw->GetDesc(&d);
     if(d.Width!=W||d.Height!=H||d.Format!=DXGI_FORMAT_B8G8R8A8_UNORM)throw Revoked{End::resized};
     g.ctx->CopyResource(surfaces.bgra.Get(),raw.Get());
   },[&]{ // VP reads old BGRA candidate BEFORE the next candidate copy on this same immediate context
     require_lease();Slot slot(free);D3D11_VIDEO_PROCESSOR_STREAM in{};in.Enable=TRUE;in.pInputSurface=surfaces.input.Get();
     RCLP_EX_CHECK(g.vc->VideoProcessorBlt(g.vp.Get(),surfaces.outputs[slot.idx].Get(),0,1,&in));return slot;
   },submit);frame.Close();
   using ::replay::cadence::Action;
   if(decision==Action::emit_and_stage)++counts.selected;
   else if(decision==Action::replace)++counts.replaced;
   else if(decision==Action::skip)++counts.skipped;
 }
 close_source();RCLP_EX_CHECK(tr->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING,0));require_lease();
 if(result.accepted!=result.published||!input.empty()||!forced.empty())throw std::runtime_error("Incomplete encoder output at stop.");
 terminal(End::stopped);return result;
 }catch(const Revoked& e){terminal(e.reason);return result;}
 catch(...){if(!publishedTerminal){try{terminal(End::error);}catch(...){}}throw;}
}

#undef RCLP_EX_CHECK
} // namespace replay::capture::experiment
