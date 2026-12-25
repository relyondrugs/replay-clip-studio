// Windows C++20, component only. Accepts an already-bound capture-item capability from
// a trusted picker/lease owner. No window enumeration, CreateForWindow, monitor capture,
// file IO, device audio, input hooks or default source. WGC->D3D11 VP->NVIDIA hardware
// MFT. In-process caller initializes WinRT MTA and Media Foundation, serializes each
// lease, and keeps its pin/control callbacks alive until return. Valid for SDR only.
#pragma once
#define NOMINMAX
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11_4.h>
#include <dxgi1_6.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <mftransform.h>
#include <dshow.h>
#include <codecapi.h>
#pragma comment(lib,"strmiids")
#include <wrl/client.h>
#include <array>
#include <vector>
#include <string>
#include <stdexcept>

#include <chrono>
#include <thread>
#include <cstdio>
#pragma comment(lib,"d3d11")
#pragma comment(lib,"dxgi")
#pragma comment(lib,"mfplat")
#pragma comment(lib,"mfuuid")
#pragma comment(lib,"ole32")
#pragma comment(lib,"oleaut32")
#include <atomic>
#include <memory>
#include <map>

#include <windows.graphics.directx.direct3d11.interop.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Graphics.DirectX.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>
#pragma comment(lib,"windowsapp")
#pragma comment(lib,"user32")

#include <cstdint>
#include <mutex>
#include <condition_variable>
#include <deque>
#include <functional>
#include <algorithm>
#include <cmath>
namespace replay::capture {
using Microsoft::WRL::ComPtr;
namespace gc=winrt::Windows::Graphics::Capture;
namespace dx=winrt::Windows::Graphics::DirectX;
constexpr unsigned SLOTS=8;
static void ck(HRESULT hr,const char* step){if(FAILED(hr)){char buf[300];std::snprintf(buf,sizeof(buf),"%s failed: 0x%08X",step,(unsigned)hr);throw std::runtime_error(buf);}}
#define RCLP_CK(x) ck((x),#x)
struct Gpu{
    ComPtr<IDXGIAdapter3> adapter;
    DXGI_ADAPTER_DESC1 ad{};ComPtr<ID3D11Device> dev;ComPtr<ID3D11DeviceContext> ctx;
    ComPtr<ID3D11VideoDevice> vd;ComPtr<ID3D11VideoContext1> vc;ComPtr<ID3D11VideoProcessorEnumerator> ve;ComPtr<ID3D11VideoProcessor> vp;
    UINT W,H,FPS; Gpu(UINT W,UINT H,UINT FPS):W(W),H(H),FPS(FPS){
        ComPtr<IDXGIFactory1> f;RCLP_CK(CreateDXGIFactory1(IID_PPV_ARGS(&f)));ComPtr<IDXGIAdapter1> a;
        for(UINT i=0;;++i){a.Reset();auto hr=f->EnumAdapters1(i,&a);if(hr==DXGI_ERROR_NOT_FOUND)throw std::runtime_error("NVIDIA hardware adapter not found.");RCLP_CK(hr);
            RCLP_CK(a->GetDesc1(&ad));if(ad.VendorId==0x10de && !(ad.Flags&DXGI_ADAPTER_FLAG_SOFTWARE))break;}
        RCLP_CK(a.As(&adapter)); RCLP_CK(D3D11CreateDevice(a.Get(),D3D_DRIVER_TYPE_UNKNOWN,nullptr,D3D11_CREATE_DEVICE_BGRA_SUPPORT|D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            nullptr,0,D3D11_SDK_VERSION,&dev,nullptr,&ctx));
        ComPtr<ID3D11Multithread> mt;RCLP_CK(ctx.As(&mt));mt->SetMultithreadProtected(TRUE);
        RCLP_CK(dev.As(&vd));RCLP_CK(ctx.As(&vc));
        D3D11_VIDEO_PROCESSOR_CONTENT_DESC cd{};cd.InputFrameFormat=D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
        cd.InputWidth=W;cd.InputHeight=H;cd.OutputWidth=W;cd.OutputHeight=H;cd.InputFrameRate={FPS,1};cd.OutputFrameRate={FPS,1};cd.Usage=D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
        RCLP_CK(vd->CreateVideoProcessorEnumerator(&cd,&ve));ComPtr<ID3D11VideoProcessorEnumerator1> ve1;RCLP_CK(ve.As(&ve1));
        BOOL yes=FALSE;RCLP_CK(ve1->CheckVideoProcessorFormatConversion(DXGI_FORMAT_B8G8R8A8_UNORM,DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            DXGI_FORMAT_NV12,DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,&yes));if(!yes)throw std::runtime_error("GPU does not support exact BGRA->NV12 BT.709 conversion.");
        RCLP_CK(vd->CreateVideoProcessor(ve.Get(),0,&vp));vc->VideoProcessorSetStreamFrameFormat(vp.Get(),0,D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        vc->VideoProcessorSetStreamColorSpace1(vp.Get(),0,DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);vc->VideoProcessorSetOutputColorSpace1(vp.Get(),DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
        RECT rect{0,0,LONG(W),LONG(H)};vc->VideoProcessorSetStreamSourceRect(vp.Get(),0,TRUE,&rect);vc->VideoProcessorSetStreamDestRect(vp.Get(),0,TRUE,&rect);
        vc->VideoProcessorSetOutputTargetRect(vp.Get(),TRUE,&rect);
    }
};
static void media(IMFMediaType* m,GUID fmt,UINT W,UINT H,UINT FPS){
    RCLP_CK(m->SetGUID(MF_MT_MAJOR_TYPE,MFMediaType_Video));RCLP_CK(m->SetGUID(MF_MT_SUBTYPE,fmt));
    RCLP_CK(m->SetUINT32(MF_MT_INTERLACE_MODE,MFVideoInterlace_Progressive));
    RCLP_CK(MFSetAttributeSize(m,MF_MT_FRAME_SIZE,W,H));RCLP_CK(MFSetAttributeRatio(m,MF_MT_FRAME_RATE,FPS,1));
    RCLP_CK(MFSetAttributeRatio(m,MF_MT_PIXEL_ASPECT_RATIO,1,1));
    RCLP_CK(m->SetUINT32(MF_MT_VIDEO_PRIMARIES,MFVideoPrimaries_BT709));RCLP_CK(m->SetUINT32(MF_MT_TRANSFER_FUNCTION,MFVideoTransFunc_709));
    RCLP_CK(m->SetUINT32(MF_MT_YUV_MATRIX,MFVideoTransferMatrix_BT709));RCLP_CK(m->SetUINT32(MF_MT_VIDEO_NOMINAL_RANGE,MFNominalRange_16_235));
}
static ComPtr<IMFActivate> pick(Gpu &g){
    ComPtr<IMFAttributes> a;RCLP_CK(MFCreateAttributes(&a,1));RCLP_CK(a->SetBlob(MFT_ENUM_ADAPTER_LUID,(BYTE*)&g.ad.AdapterLuid,sizeof(LUID)));
    MFT_REGISTER_TYPE_INFO in{MFMediaType_Video,MFVideoFormat_NV12},out{MFMediaType_Video,MFVideoFormat_H264};IMFActivate** all=nullptr;UINT32 n=0;
    RCLP_CK(MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER,MFT_ENUM_FLAG_HARDWARE|MFT_ENUM_FLAG_SORTANDFILTER,&in,&out,a.Get(),&all,&n));
    ComPtr<IMFActivate> pick;for(UINT i=0;i<n;++i){
        if(!pick)pick=all[i];all[i]->Release();
    }
    CoTaskMemFree(all);if(!pick)throw std::runtime_error("No hardware H264 MFT registered for this adapter.");return pick;
}
static HRESULT opt(ICodecAPI* c,GUID prop,ULONG value){VARIANT v{};v.vt=VT_UI4;v.ulVal=value;return c->SetValue(&prop,&v);}

static LONGLONG clock100(){
    LARGE_INTEGER n,f;QueryPerformanceCounter(&n);QueryPerformanceFrequency(&f);return n.QuadPart/f.QuadPart*10000000+(n.QuadPart%f.QuadPart)*10000000/f.QuadPart;
}
struct FreeSlots {
    std::array<std::atomic_bool,SLOTS> free;
    FreeSlots(){for(auto &s:free)s.store(true);}
    int acquire(){for(size_t i=0;i<SLOTS;++i)if(free[i].exchange(false))return static_cast<int>(i);return -1;}
    unsigned used(){unsigned n=0;for(auto &s:free)n+=!s.load();return n;}
};
// IMFTrackedSample invokes this callback only after consumers let go. The
// surface pool cannot recycle an in-flight texture merely because Write returned.
struct SlotReturned final : IMFAsyncCallback {
    std::atomic<ULONG> refs{1};std::shared_ptr<FreeSlots> state;int slot;
    SlotReturned(std::shared_ptr<FreeSlots> s,int i):state(std::move(s)),slot(i){}
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid,void**out)override{
        if(!out)return E_POINTER;*out=nullptr;if(iid!=__uuidof(IUnknown)&&iid!=__uuidof(IMFAsyncCallback))return E_NOINTERFACE;
        *out=static_cast<IMFAsyncCallback*>(this);AddRef();return S_OK;}
    ULONG STDMETHODCALLTYPE AddRef()override{return ++refs;}
    ULONG STDMETHODCALLTYPE Release()override{auto left=--refs;if(!left)delete this;return left;}
    HRESULT STDMETHODCALLTYPE GetParameters(DWORD*,DWORD*)override{return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE Invoke(IMFAsyncResult*)override{state->free[slot].store(true);return S_OK;}
};
struct Staging {
    Gpu &g;
    ComPtr<ID3D11Texture2D> bgra;
    ComPtr<ID3D11VideoProcessorInputView> input;
    std::array<ComPtr<ID3D11Texture2D>,SLOTS> nv;
    std::array<ComPtr<ID3D11VideoProcessorOutputView>,SLOTS> outputs;
    Staging(Gpu& gpu):g(gpu){
        D3D11_TEXTURE2D_DESC d{};d.Width=g.W;d.Height=g.H;d.MipLevels=1;d.ArraySize=1;d.SampleDesc.Count=1;
        d.Format=DXGI_FORMAT_B8G8R8A8_UNORM;d.BindFlags=D3D11_BIND_RENDER_TARGET;
        RCLP_CK(g.dev->CreateTexture2D(&d,nullptr,&bgra));D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC id{};id.ViewDimension=D3D11_VPIV_DIMENSION_TEXTURE2D;
        RCLP_CK(g.vd->CreateVideoProcessorInputView(bgra.Get(),g.ve.Get(),&id,&input));
        d.Format=DXGI_FORMAT_NV12;
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC od{};od.ViewDimension=D3D11_VPOV_DIMENSION_TEXTURE2D;
        for(size_t i=0;i<SLOTS;++i){RCLP_CK(g.dev->CreateTexture2D(&d,nullptr,&nv[i]));RCLP_CK(g.vd->CreateVideoProcessorOutputView(nv[i].Get(),g.ve.Get(),&od,&outputs[i]));}
    }
    void convert(ID3D11Texture2D* source,int slot){
        D3D11_TEXTURE2D_DESC desc{};source->GetDesc(&desc);if(desc.Width!=g.W||desc.Height!=g.H||desc.Format!=DXGI_FORMAT_B8G8R8A8_UNORM)
            throw std::runtime_error("Wrong source dimensions or format.");
        g.ctx->CopyResource(bgra.Get(),source);
        D3D11_VIDEO_PROCESSOR_STREAM s{};s.Enable=TRUE;s.pInputSurface=input.Get();RCLP_CK(g.vc->VideoProcessorBlt(g.vp.Get(),outputs[slot].Get(),0,1,&s));
    }
};
struct Meta {LONGLONG qpc=0,duration=0;int slot=-1;};
enum class End : unsigned { running=0, stopped=1, lost=2, resized=3, error=4 };
struct BoundSource {
  gc::GraphicsCaptureItem item{nullptr};
  HWND hwnd{}; DWORD pid{}; uint64_t creationFiletime{}, generation{};
  // Must verify retained process/window identity, visible/nonminimized state and Closed;
  // return running only while the original selection remains valid. A focus change alone
  // is NOT loss. Called from capture thread; may pump that thread's lifecycle messages.
  std::function<End()> leaseState;
};
struct Options { unsigned fps=30,bitrate=8000000; };
struct Outcome { End reason=End::error; uint64_t accepted=0, published=0; bool hello=false; };
namespace wire {
constexpr size_t MAX=8u<<20;
using Bytes=std::vector<BYTE>;
static void put(Bytes& b,uint64_t n,unsigned size){for(unsigned i=0;i<size;i++)b.push_back(BYTE(n>>(i*8)));}
static void magic(Bytes& b,const char* p){b.insert(b.end(),p,p+4);}
static Bytes hello(const BoundSource& s,uint64_t q,UINT w,UINT h){
 Bytes b;magic(b,"RCLP");put(b,2,2);put(b,72,2);put(b,2,4);put(b,s.pid,4);put(b,reinterpret_cast<uintptr_t>(s.hwnd),8);
 put(b,s.generation,8);put(b,q,8);put(b,w,4);put(b,h,4);put(b,1,4);put(b,MAX,4);
 put(b,GetCurrentProcessId(),4);put(b,0,4);put(b,s.creationFiletime,8);return b;
}
static Bytes record(uint16_t kind,uint64_t g,uint64_t seq,uint64_t q,uint64_t dur,DWORD size,uint32_t flags){
    Bytes b; b.reserve(56+size_t(size));magic(b,"RCAU");put(b,kind,2);put(b,56,2);put(b,g,8);put(b,seq,8);put(b,q,8);put(b,q,8);
    put(b,dur,8);put(b,size,4);put(b,flags,4);return b;
}
static unsigned nal_flags(const BYTE* p,size_t n){
    bool vcl=false,idr=false,sps=false,pps=false,first=true;
    for(size_t i=0;i+3<n;i++)if(p[i]==0&&p[i+1]==0&&p[i+2]==1){
        if(first&&i>1)throw std::runtime_error("Not Annex B.");
        first=false; BYTE h=p[i+3]; if(h&128)throw std::runtime_error("Bad NAL.");auto t=h&31;
        vcl|=(t>=1&&t<=5);idr|=t==5;sps|=t==7;pps|=t==8;i+=2;
    }
    if(!vcl|| (idr&&(!sps||!pps)))throw std::runtime_error("Missing video or IDR headers.");
    return (idr?1u:0u)|((sps&&pps)?2u:0u);
}
class Pipe {
    HANDLE out;std::thread writer;std::mutex m;std::condition_variable cv;std::deque<Bytes> queue;
    size_t bytes=0;bool closing=false;std::atomic_bool ended{false},bad{false},abort{false};
    void work(){
        for(;;){
            Bytes frame;{std::unique_lock lock(m);cv.wait(lock,[&]{return closing||abort.load()||!queue.empty();});
                if(abort.load()|| (closing&&queue.empty()))break;frame=std::move(queue.front());queue.pop_front();}
            for(size_t i=0;i<frame.size() && !abort.load();){
                DWORD w=0,n=DWORD(std::min<size_t>(65536,frame.size()-i));
                if(!WriteFile(out,frame.data()+i,n,&w,nullptr)||!w){bad=true;break;}i+=w;
            }
            {std::lock_guard lock(m); bytes-=frame.size();}
            if(bad.load()||abort.load())break;
        }
        ended=true;cv.notify_all();
    }
    void cancel_and_join(){
        if(!writer.joinable())return;
        abort=true;cv.notify_all();
        // Repeat cancellation so a WriteFile racing with cancellation is not
        // left blocked behind a full anonymous pipe after the child is stopped.
        while(!ended.load()){CancelSynchronousIo(writer.native_handle());std::unique_lock lk(m);
            cv.wait_for(lk,std::chrono::milliseconds(15),[&]{return ended.load();});}
        writer.join();
    }
public:
    explicit Pipe(HANDLE binaryPipe):out(binaryPipe){
        if(!out||out==INVALID_HANDLE_VALUE||GetFileType(out)!=FILE_TYPE_PIPE)throw std::runtime_error("Expected an explicitly supplied pipe, not a terminal or file.");
        writer=std::thread([this]{work();});
    }
    ~Pipe(){cancel_and_join();}
    void send(Bytes b){
        if(b.size()>MAX+56)throw std::runtime_error("AU too large.");
        std::lock_guard guard(m);if(bad.load()||closing||queue.size()>=24||b.size()>2*(MAX+56)-bytes)
            throw std::runtime_error("Consumer closed or exceeded bounded writer queue.");
        bytes+=b.size();queue.push_back(std::move(b));cv.notify_one();
    }
    bool healthy()const{return !bad.load();}
    void finish(){{
            std::unique_lock lock(m);closing=true;cv.notify_all();
            if(!cv.wait_for(lock,std::chrono::seconds(2),[&]{return ended.load();}))throw std::runtime_error("Consumer stalled while flushing.");
        }writer.join();if(bad.load())throw std::runtime_error("Stream consumer closed.");}
};

} // namespace wire

struct Revoked { End reason; };
inline Outcome run_bound(const BoundSource& src,wire::Pipe& pipe,const std::function<bool()>& stop,const Options& optIn={}) {
 if(!src.item||!src.hwnd||!src.pid||!src.generation||!src.creationFiletime||!src.leaseState||!stop)
   throw std::invalid_argument("A bound capture item, pinned identity, and controls are required.");
 if(optIn.fps<1||optIn.fps>120||optIn.bitrate<100000||optIn.bitrate>100000000)
   throw std::invalid_argument("Invalid frame rate or bitrate.");
 Outcome result; bool publishedTerminal=false;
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
    ComPtr<IMFTransform> tr;RCLP_CK(activation->ActivateObject(IID_PPV_ARGS(&tr)));ComPtr<IMFAttributes> at;RCLP_CK(tr->GetAttributes(&at));
    UINT32 aware=0;RCLP_CK(at->GetUINT32(MF_SA_D3D11_AWARE,&aware));if(!aware)throw std::runtime_error("Hardware MFT not D3D11 aware.");
    RCLP_CK(at->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK,TRUE));
    ComPtr<IMFDXGIDeviceManager> manager;UINT reset=0;RCLP_CK(MFCreateDXGIDeviceManager(&reset,&manager));RCLP_CK(manager->ResetDevice(g.dev.Get(),reset));
    RCLP_CK(tr->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER,reinterpret_cast<ULONG_PTR>(manager.Get())));
    ComPtr<ICodecAPI> codec;RCLP_CK(tr.As(&codec));RCLP_CK(opt(codec.Get(),CODECAPI_AVEncMPVGOPSize,4*FPS));
    ComPtr<IMFMediaType> in,out;RCLP_CK(MFCreateMediaType(&out));media(out.Get(),MFVideoFormat_H264,W,H,FPS);
    RCLP_CK(out->SetUINT32(MF_MT_AVG_BITRATE,optIn.bitrate));RCLP_CK(out->SetUINT32(MF_MT_MPEG2_PROFILE,66));RCLP_CK(tr->SetOutputType(0,out.Get(),0));
    RCLP_CK(MFCreateMediaType(&in));media(in.Get(),MFVideoFormat_NV12,W,H,FPS);RCLP_CK(tr->SetInputType(0,in.Get(),0));
    RCLP_CK(tr->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,0));RCLP_CK(tr->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM,0));
    ComPtr<IMFMediaEventGenerator> events;RCLP_CK(tr.As(&events));
    ComPtr<IDXGIDevice> idx;RCLP_CK(g.dev.As(&idx));dx::Direct3D11::IDirect3DDevice devrt{nullptr};
    RCLP_CK(CreateDirect3D11DeviceFromDXGIDevice(idx.Get(),reinterpret_cast<::IInspectable**>(winrt::put_abi(devrt))));

 auto pool=gc::Direct3D11CaptureFramePool::CreateFreeThreaded(devrt,dx::DirectXPixelFormat::B8G8R8A8UIntNormalized,2,sz);
 auto session=pool.CreateCaptureSession(item);session.IsCursorCaptureEnabled(false);bool captureClosed=false;
 auto close_source=[&]{if(!captureClosed){captureClosed=true;session.Close();pool.Close();}};
 struct Closer {decltype(close_source)& f;~Closer(){try{f();}catch(...){}}} closer{close_source};
 require_lease();if(stop()){close_source();terminal(End::stopped);return result;}session.StartCapture();require_lease();
 int permits=0;bool draining=false,drained=false;LONGLONG epoch=0,lastAccepted=0,expectedOutputQpc=0,nextBoundary=10000000;
 std::map<LONGLONG,Meta> input;std::map<LONGLONG,bool> forced;Meta pending;auto drainUntil=std::chrono::steady_clock::time_point::max();
 while(!drained){
   require_lease();if(!pipe.healthy())throw std::runtime_error("Output consumer lost.");
   if(!draining && stop()){
     close_source(); if(pending.slot>=0){free->free[pending.slot]=true;pending=Meta{};}
     if(!result.accepted){drained=true;break;}
     RCLP_CK(tr->ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM,0));RCLP_CK(tr->ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN,0));draining=true;
     drainUntil=std::chrono::steady_clock::now()+std::chrono::seconds(3);
   }
   if(draining&&std::chrono::steady_clock::now()>drainUntil)throw std::runtime_error("Encoder drain deadline.");
        for(unsigned eidx=0;eidx<24;++eidx){
            ComPtr<IMFMediaEvent> e;HRESULT h=events->GetEvent(MF_EVENT_FLAG_NO_WAIT,&e);if(h==MF_E_NO_EVENTS_AVAILABLE)break;RCLP_CK(h);
            MediaEventType t;HRESULT st;RCLP_CK(e->GetType(&t));RCLP_CK(e->GetStatus(&st));RCLP_CK(st);
            if(t==METransformNeedInput){if(++permits>32)throw std::runtime_error("MFT permit bound exceeded");}
            else if(t==METransformHaveOutput){
                MFT_OUTPUT_STREAM_INFO oi{};RCLP_CK(tr->GetOutputStreamInfo(0,&oi));MFT_OUTPUT_DATA_BUFFER o{};ComPtr<IMFSample> allocated;
                if(!(oi.dwFlags&(MFT_OUTPUT_STREAM_PROVIDES_SAMPLES|MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))){
                    RCLP_CK(MFCreateSample(&allocated));ComPtr<IMFMediaBuffer> ob;RCLP_CK(MFCreateAlignedMemoryBuffer(oi.cbSize,oi.cbAlignment,&ob));RCLP_CK(allocated->AddBuffer(ob.Get()));o.pSample=allocated.Get();}
                DWORD flags=0;auto h=tr->ProcessOutput(0,1,&o,&flags);if(o.pEvents)o.pEvents->Release();RCLP_CK(h);
                ComPtr<IMFSample> s=allocated;if(!s&&o.pSample)s.Attach(o.pSample);if(!s)throw std::runtime_error("Empty output sample");
                LONGLONG pts;RCLP_CK(s->GetSampleTime(&pts));auto it=input.find(pts);if(it==input.end())throw std::runtime_error("Missing exact corresponding WGC timestamp");
                const auto meta=it->second;input.erase(it);ComPtr<IMFMediaBuffer> data;RCLP_CK(s->ConvertToContiguousBuffer(&data));BYTE* p=nullptr;DWORD used=0;
                RCLP_CK(data->Lock(&p,nullptr,&used));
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
                RCLP_CK(data->Unlock()); require_lease();pipe.send(std::move(entry));
                expectedOutputQpc=meta.qpc+meta.duration;++result.published;
            } else if(t==METransformDrainComplete){drained=true;break;}
        }

   if(draining||permits<1){std::this_thread::sleep_for(std::chrono::milliseconds(2));continue;}
   auto frame=pool.TryGetNextFrame();if(!frame){std::this_thread::sleep_for(std::chrono::milliseconds(2));continue;}
   require_lease();const LONGLONG t=frame.SystemRelativeTime().count();
   auto actual=frame.ContentSize();if(actual.Width!=sz.Width||actual.Height!=sz.Height)throw Revoked{End::resized};
   if(t<=0||std::abs(t-clock100())>100000000LL|| (lastAccepted&&t<=lastAccepted))throw std::runtime_error("Bad WGC frame clock.");
   if(lastAccepted&&t-lastAccepted<9000000/FPS){frame.Close();continue;}
   const int nextSlot=free->acquire();
   if(nextSlot<0){frame.Close();continue;} // do not resolve older pending duration across a dropped surface
   if(pending.slot>=0){
     LONGLONG ts=pending.qpc-epoch;pending.duration=t-pending.qpc;
     if(pending.duration<=0||pending.duration>5000000)throw std::runtime_error("Discontinuous capture clock; refusing to stretch or join.");
     if(ts>=nextBoundary){forced.emplace(ts,true);RCLP_CK(opt(codec.Get(),CODECAPI_AVEncVideoForceKeyFrame,1));nextBoundary=(ts/10000000+1)*10000000;}
     require_lease();
            ComPtr<IMFTrackedSample> tracked;RCLP_CK(MFCreateTrackedSample(&tracked));ComPtr<IMFSample> s;RCLP_CK(tracked.As(&s));
            ComPtr<IMFMediaBuffer> pixels;RCLP_CK(MFCreateDXGISurfaceBuffer(__uuidof(ID3D11Texture2D),surfaces.nv[pending.slot].Get(),0,FALSE,&pixels));
            RCLP_CK(pixels->SetCurrentLength(W*H*3/2));RCLP_CK(s->AddBuffer(pixels.Get()));RCLP_CK(s->SetSampleTime(ts));RCLP_CK(s->SetSampleDuration(pending.duration));
            ComPtr<IMFAsyncCallback> returned;returned.Attach(new SlotReturned(free,pending.slot));RCLP_CK(tracked->SetAllocator(returned.Get(),nullptr));
            RCLP_CK(tr->ProcessInput(0,s.Get(),0));--permits;if(!input.emplace(ts,pending).second||input.size()>32)throw std::runtime_error("MFT input queue exceeded limit");++result.accepted;pending=Meta{};

   }
   auto access=frame.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
   ComPtr<ID3D11Texture2D> raw;RCLP_CK(access->GetInterface(IID_PPV_ARGS(&raw)));surfaces.convert(raw.Get(),nextSlot);
   if(!epoch){epoch=t;require_lease();pipe.send(wire::hello(src,epoch,W,H));result.hello=true;}
   pending={t,0,nextSlot};lastAccepted=t;frame.Close();
 }
 close_source();RCLP_CK(tr->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING,0));require_lease();
 if(result.accepted!=result.published||!input.empty()||!forced.empty())throw std::runtime_error("Incomplete encoder output at stop.");
 terminal(End::stopped);return result;
 }catch(const Revoked& e){terminal(e.reason);return result;}
 catch(...){if(!publishedTerminal){try{terminal(End::error);}catch(...){}}throw;}
}
#undef RCLP_CK
} // namespace replay::capture
