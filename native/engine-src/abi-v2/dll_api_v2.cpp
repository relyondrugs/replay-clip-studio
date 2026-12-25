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

__declspec(dllexport) void __cdecl rc_v2_free_string(char* s) noexcept {std::free(s);}
}
