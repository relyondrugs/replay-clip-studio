// Not the shipped helper. Host must explicitly bind the user's selected window
// and Arm in the same generation. No arguments, fallback, picker, preview or audio.
#include "native_quality_control.hpp"
#include "native_paced_capture.hpp"
class QualityBound {
 std::unique_ptr<PinnedItem> base;
 HWND hwnd;End revoked=End::running;
 QualityBound(HWND w,std::unique_ptr<PinnedItem> v):base(std::move(v)),hwnd(w){}
 static bool eligible(HWND w,DWORD expectedPid) {
   DWORD pid=0,affinity=~DWORD{0};wchar_t cls[256]{};
   if(!GetWindowThreadProcessId(w,&pid)||pid!=expectedPid||!GetClassNameW(w,cls,256))return false;
   if(!wcscmp(cls,L"DV2ControlHost")||!wcscmp(cls,L"ApplicationManager_ImmersiveShellWindow"))return false;
   // Never enable layered mode or modify protection to make this query pass.
   // Windows may return FALSE on certain unlayered windows. Unknown is unsupported.
   return GetWindowDisplayAffinity(w,&affinity)&&affinity==WDA_NONE;
 }
 DWORD pid=0;
public:
 static std::unique_ptr<QualityBound> bind(Pin p){
   insist(p.pid&&p.hwnd&&p.hwnd<=UINTPTR_MAX&&p.generation&&p.birth,"complete, explicit selection required");
   auto w=reinterpret_cast<HWND>((uintptr_t)p.hwnd);
   insist(eligible(w,p.pid),"target is protected or affinity unavailable");
   auto v=std::unique_ptr<QualityBound>(new QualityBound(w,PinnedItem::bind(p)));v->pid=p.pid;
   insist(v->state()==End::running,"target revoked while pinning");return v;
 }
 End state(){if(revoked!=End::running)return revoked;auto s=base->state();
   if(s!=End::running)return revoked=s;
   if(!eligible(hwnd,pid))return revoked=End::lost;
   return End::running;
 }
 gc::GraphicsCaptureItem capability()const{return base->capability();}
};
static int serve_candidate(V2Control& io){
 return serve_scoped(io,QualityBound::bind,[](const cap::BoundSource& src,V2Control& ctl,const auto& stop) {
   insist(ctl.profile&&allowed(*ctl.profile),"explicit 30/8 or 60/16 profile required");
   // Aggregate, fixed-size counters only; no file write, personal media log or protocol extension.
   cap::experiment::Stages stats{};
   auto run=[&](const auto& s,auto& p,const auto& t,const auto& q){return cap::experiment::run_bound_paced(s,p,t,q,&stats);};
   auto r=with_media(src,ctl,stop,run,cap::Options{ctl.profile->fps,ctl.profile->bps});
   if(r.reason==End::stopped)insist(stats.selected==stats.submitted&&stats.submitted==stats.encoded,"incomplete media at graceful Stop");
   return r;
 });
}
int wmain(int argc,wchar_t**){if(argc!=1)return 2;try{
 SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);V2Control io;
 winrt::init_apartment(winrt::apartment_type::multi_threaded);return serve_candidate(io);
 }catch(...){return 1;}}
