#include "../compositor/engine.hpp"
#include <climits>

namespace {
// V2 is intentionally separate from the historical private DLL. All exported
// calls are checked and must be made by the creating host thread. No renderer
// IPC should ever receive a raw native handle or call this API directly.
enum : int32_t { OK=0, INVALID_ARGUMENT=1, WRONG_THREAD=2, NATIVE_FAILURE=3 };
thread_local char last_error[1024]{};

int32_t fail(int32_t code,const char* message) noexcept {
    std::snprintf(last_error,sizeof(last_error),"%s",message?message:"Native error");
    return code;
}
template<class F> int32_t boundary(F&& fn) noexcept {
    last_error[0]='\0';
    try { return fn(); }
    catch(const winrt::hresult_error& e) {
        std::snprintf(last_error,sizeof(last_error),"Windows native error: 0x%08X",static_cast<unsigned>(e.code().value));
        return NATIVE_FAILURE;
    } catch(const std::exception& e) { return fail(NATIVE_FAILURE,e.what()); }
    catch(...) { return fail(NATIVE_FAILURE,"Unknown native exception"); }
}

struct Handle {
    DWORD owner=GetCurrentThreadId();
    bool com_owned=false,mf_started=false;
    std::unique_ptr<rc::CompositorEngine> engine;
    ~Handle() noexcept {
        // CompositorEngine owns and joins render/save workers. This API enforces
        // the creating thread, so destruction cannot join itself from a callback.
        engine.reset();
        if(mf_started) MFShutdown();
        if(com_owned) CoUninitialize();
    }
};
int32_t checked_handle(void* raw,Handle*& out) noexcept {
    if(!raw) return fail(INVALID_ARGUMENT,"Native handle is null");
    auto* h=static_cast<Handle*>(raw); // trusted host owns the non-null pointer
    if(h->owner!=GetCurrentThreadId()) return fail(WRONG_THREAD,"Native handle is thread-affine");
    if(!h->engine) return fail(INVALID_ARGUMENT,"Native engine is unavailable");
    out=h; return OK;
}
int32_t checked_text(char** out,const std::string& text) {
    if(text.size()>=UINT_MAX) return fail(INVALID_ARGUMENT,"Native response too large");
    auto* allocated=static_cast<char*>(std::malloc(text.size()+1));
    if(!allocated)return fail(NATIVE_FAILURE,"Native string allocation failed");
    std::memcpy(allocated,text.c_str(),text.size()+1);
    *out=allocated;
    return OK;
}
}

extern "C" {
__declspec(dllexport) uint32_t __cdecl rc_abi_version() noexcept { return 2; }

// Return required bytes including the NUL. Error belongs to the caller thread
// and remains valid until the next checked command on that thread.
__declspec(dllexport) uint32_t __cdecl rc_v2_copy_last_error(char* out,uint32_t cap) noexcept {
    size_t n=std::strlen(last_error);
    if(out && cap){ size_t copy=std::min<size_t>(n,cap-1); std::memcpy(out,last_error,copy); out[copy]='\0'; }
    return uint32_t(n+1);
}

// Optional, before create: which graphics card to use. Zero length = automatic.
__declspec(dllexport) int32_t __cdecl rc_v2_set_adapter(const char* id,uint32_t len) noexcept {
    return boundary([&]()->int32_t {
        if(len>32 || (len && !id)) return fail(INVALID_ARGUMENT,"Invalid graphics card id");
        rc::wanted_adapter().assign(id?id:"",len);
        return OK;
    });
}

// Optional: where the program writes what the game controller does. It must stay valid
// for as long as the library is loaded.
__declspec(dllexport) void __cdecl rc_v2_set_pad(void* share) noexcept {
    rc::pad_share().store(static_cast<rc::PadShare*>(share),std::memory_order_release);
}

// A controller by itself, for the window where it is customized. It is the same one the
// recorder draws. Call all three from one thread; `still` is a design nobody touches.
struct PadView {
    rc::GpuDevice gpu;
    std::unique_ptr<rc::PadSource> live, still;
    rc::ComPtr<ID3D11Texture2D> back; uint32_t w=0,h=0;
};
std::unique_ptr<PadView>& pad_view() { static std::unique_ptr<PadView> v; return v; }
__declspec(dllexport) int32_t __cdecl rc_v2_pad_view(const char* text,uint32_t len,uint32_t lit,int32_t box,
    int32_t still,uint32_t width,uint8_t* out,uint32_t bytes) noexcept {
    return boundary([&]()->int32_t {
        if(!text||len>8192||width%96||width<192||width>1440||!out||bytes!=width*(width*2/3)*4) return fail(INVALID_ARGUMENT,"Bad controller picture");
        auto& v=pad_view(); if(!v) v=std::make_unique<PadView>();
        rc::LayerPlan l; l.id="view"; l.kind="pad"; l.text.assign(text,len); l.color_rgb=lit&0xFFFFFF; l.bg_box=box!=0; l.scale=100;
        const uint32_t tall=width*9/16; // as wide as the whole canvas
        auto& src=still?v->still:v->live;
        if(!src||src->nat_w.load()!=width) src=std::make_unique<rc::PadSource>(l,tall,still!=0); else src->update_plan(l);
        src->prepare(v->gpu);
        const rc::LayerTex* t=src->poll_texture(v->gpu);
        if(!t||!t->tex) return fail(NATIVE_FAILURE,src->get_error().c_str());
        if(v->w!=t->width||v->h!=t->height||!v->back) {
            D3D11_TEXTURE2D_DESC d{}; t->tex->GetDesc(&d); d.Usage=D3D11_USAGE_STAGING; d.BindFlags=0; d.MiscFlags=0; d.CPUAccessFlags=D3D11_CPU_ACCESS_READ;
            rc::hr_check(v->gpu.dev->CreateTexture2D(&d,nullptr,v->back.ReleaseAndGetAddressOf()),"pad copy"); v->w=t->width; v->h=t->height;
        }
        v->gpu.ctx->CopyResource(v->back.Get(),t->tex.Get());
        D3D11_MAPPED_SUBRESOURCE m{}; rc::hr_check(v->gpu.ctx->Map(v->back.Get(),0,D3D11_MAP_READ,0,&m),"pad read");
        for(uint32_t y=0;y<v->h;++y) {
            const auto* s=static_cast<const uint8_t*>(m.pData)+size_t(y)*m.RowPitch; auto* o=out+size_t(y)*v->w*4;
            for(uint32_t x=0;x<v->w;++x,s+=4,o+=4) { o[0]=s[2]; o[1]=s[1]; o[2]=s[0]; o[3]=s[3]; }
        }
        v->gpu.ctx->Unmap(v->back.Get(),0);
        return OK;
    });
}
/// The part at a place of the last live picture, or -1. Its piece is added 256 times, 65536 for the PlayStation one.
__declspec(dllexport) int32_t __cdecl rc_v2_pad_pick(float x,float y) noexcept {
    try { auto& v=pad_view(); if(!v||!v->live) return -1; const int p=v->live->pick(x,y); return p<0?-1:p+(v->live->play()?65536:0); } catch(...) { return -1; }
}
__declspec(dllexport) void __cdecl rc_v2_pad_close() noexcept { pad_view().reset(); }

__declspec(dllexport) int32_t __cdecl rc_v2_create(
    rc::EventCallback ev, rc::PreviewReadyCallback pv, void* user, void** out) noexcept {
    return boundary([&]()->int32_t {
        if(!out) return fail(INVALID_ARGUMENT,"Create needs an output handle");
        *out=nullptr;
        if(!ev) return fail(INVALID_ARGUMENT,"Create needs an event callback");
        auto h=std::make_unique<Handle>();
        HRESULT co=CoInitializeEx(nullptr,COINIT_MULTITHREADED);
        // WebView2 lives on an STA; the native engine belongs on its own MTA
        // worker. Do not quietly run it on the UI's incompatible apartment.
        if(SUCCEEDED(co))h->com_owned=true;
        else if(co==RPC_E_CHANGED_MODE)return fail(WRONG_THREAD,"Native engine requires a separate MTA owner thread");
        else rc::hr_check(co,"CoInitializeEx");
        rc::hr_check(MFStartup(MF_VERSION),"MFStartup");
        h->mf_started=true;
        h->engine=std::make_unique<rc::CompositorEngine>(ev,pv,user);
        *out=h.release();
        return OK;
    });
}

__declspec(dllexport) int32_t __cdecl rc_v2_set_preview_buffer(void* raw,uint8_t* ptr,uint32_t cap) noexcept {
    return boundary([&]()->int32_t {
        Handle* h=nullptr;if(auto err=checked_handle(raw,h);err!=OK)return err;
        if((ptr==nullptr)!=(cap==0) || cap>1920u*1080u*4u)
            return fail(INVALID_ARGUMENT,"Invalid preview buffer");
        h->engine->set_preview_buffer(ptr,cap);return OK;
    });
}

__declspec(dllexport) int32_t __cdecl rc_v2_ack_preview(void* raw) noexcept {
    return boundary([&]()->int32_t {
        Handle* h=nullptr;if(auto err=checked_handle(raw,h);err!=OK)return err;
        h->engine->ack_preview();return OK;
    });
}

// Counted UTF-8, not an unbounded C-string scan. Rust must still validate
// semantic command/source leases; this is an ABI safety boundary, not auth.
__declspec(dllexport) int32_t __cdecl rc_v2_send_json(void* raw,const char* bytes,uint32_t len) noexcept {
    return boundary([&]()->int32_t {
        Handle* h=nullptr;if(auto err=checked_handle(raw,h);err!=OK)return err;
        if(!bytes || !len || len>256u*1024u || std::memchr(bytes,'\0',len))
            return fail(INVALID_ARGUMENT,"Invalid counted UTF-8 command");
        std::string payload(bytes,len);
        auto parsed=rc::parse_json(payload);
        if(!parsed.is_obj() || parsed.str("cmd").empty())return fail(INVALID_ARGUMENT,"Expected native command object");
        h->engine->handle_command(payload);return OK;
    });
}

// Caller owns a unique pointer slot; the wrapper consumes/nulls it once. The
// Rust owner retains callback context, preview buffer and module until return.
__declspec(dllexport) int32_t __cdecl rc_v2_destroy(void** raw) noexcept {
    return boundary([&]()->int32_t {
        if(!raw)return fail(INVALID_ARGUMENT,"Destroy needs a pointer slot");
        if(!*raw)return OK;
        Handle* h=nullptr;if(auto err=checked_handle(*raw,h);err!=OK)return err;
        *raw=nullptr;
        delete h;
        return OK;
    });
}

__declspec(dllexport) int32_t __cdecl rc_v2_list_audio_devices_json(void* raw,char** out) noexcept {
    return boundary([&]()->int32_t {
        if(!out)return fail(INVALID_ARGUMENT,"Missing response pointer");
        *out=nullptr;
        Handle* h=nullptr;if(auto err=checked_handle(raw,h);err!=OK)return err;
        return checked_text(out,rc::list_audio_devices_json());
    });
}

__declspec(dllexport) int32_t __cdecl rc_v2_list_cameras_json(void* raw,char** out) noexcept {
    return boundary([&]()->int32_t {
        if(!out)return fail(INVALID_ARGUMENT,"Missing response pointer");
        *out=nullptr;
        Handle* h=nullptr;if(auto err=checked_handle(raw,h);err!=OK)return err;
        return checked_text(out,rc::list_cameras_json());
    });
}

// What a camera offers: its sizes, frame rates, formats and picture controls. This opens
// the camera for a moment, so it is only for a person who asked for its settings.
__declspec(dllexport) int32_t __cdecl rc_v2_camera_info(const char* link,uint32_t len,char** out) noexcept {
    return boundary([&]()->int32_t {
        if(!out||!link||!len||len>8192) return fail(INVALID_ARGUMENT,"Invalid camera");
        *out=nullptr;
        struct Scope { HRESULT co=CoInitializeEx(nullptr,COINIT_MULTITHREADED), mf=MFStartup(MF_VERSION);
            ~Scope(){ if(SUCCEEDED(mf))MFShutdown(); if(SUCCEEDED(co))CoUninitialize(); } } scope;
        auto camera=rc::open_camera(rc::utf8_to_wide(std::string(link,len)));
        struct Off { IMFMediaSource* s; ~Off(){ s->Shutdown(); } } off{camera.Get()};
        return checked_text(out,rc::camera_info_json(camera.Get()));
    });
}

__declspec(dllexport) void __cdecl rc_v2_free_string(char* s) noexcept {std::free(s);}
}
