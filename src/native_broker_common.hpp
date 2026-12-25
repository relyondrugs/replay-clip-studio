// Shared internal pin/lease and Bind->Arm->Stop state machine. Included by the existing v1
// wrapper and an opt-in project-fixture-only experimental wrapper. No global source fallback.
#pragma once
#include "native_bound_capture.hpp"
#include <dwmapi.h>
#include <windows.graphics.capture.interop.h>
#include <cstring>
#include <cwchar>
#include <optional>
#pragma comment(lib,"dwmapi")
#pragma comment(lib,"onecore")
namespace cap=replay::capture;
namespace gc=winrt::Windows::Graphics::Capture;
using End=cap::End;
using u64=uint64_t;using u32=uint32_t;
struct Pin {DWORD pid=0; u64 hwnd=0,birth=0,generation=0; bool operator==(const Pin&)const=default;};
struct Command {u32 op=0;Pin pin;};
struct Handle {HANDLE h=nullptr;~Handle(){if(h)CloseHandle(h);} Handle()=default;Handle(const Handle&)=delete;};
static void insist(bool ok,const char* text){if(!ok) throw std::runtime_error(text);}
static u64 le(const BYTE*b,size_t n){u64 x=0;for(size_t i=0;i<n;i++)x|=u64(b[i])<<(8*i);return x;}
static void put(BYTE*b,u64 n,size_t bytes){for(size_t i=0;i<bytes;i++)b[i]=BYTE(n>>(8*i));}
static u64 birth_of(HANDLE ph){FILETIME c,x,k,u;insist(GetProcessTimes(ph,&c,&x,&k,&u),"source creation time unavailable");return (u64(c.dwHighDateTime)<<32)|c.dwLowDateTime;}
static void pump(){MSG msg{};for(unsigned n=0;n<64&&PeekMessageW(&msg,nullptr,0,0,PM_REMOVE);++n){TranslateMessage(&msg);DispatchMessageW(&msg);}}
class PinnedItem {
 Handle process;Pin pin;HWND hwnd=nullptr;DWORD tid=0;ATOM klass=0;RECT original{};End revoked=End::running;
 std::shared_ptr<std::atomic_bool> vanished=std::make_shared<std::atomic_bool>(false);
 std::array<HWINEVENTHOOK,4> hooks{};static thread_local PinnedItem* active;
 gc::GraphicsCaptureItem item{nullptr};winrt::event_token closed{};
 static bool eligible(HWND w){if(!IsWindow(w)||w==GetDesktopWindow()||w==GetShellWindow()||GetAncestor(w,GA_ROOT)!=w||!IsWindowVisible(w)||IsIconic(w))return false;
  DWORD cloaked=0;wchar_t cls[256]{};if(FAILED(DwmGetWindowAttribute(w,DWMWA_CLOAKED,&cloaked,sizeof(cloaked)))||cloaked||!GetClassNameW(w,cls,256))return false;
  for(auto denied:{L"Progman",L"WorkerW",L"Shell_TrayWnd",L"Shell_SecondaryTrayWnd",L"SHELLDLL_DefView",L"#32769"})if(!wcscmp(cls,denied))return false;
  return true;
 }
 static void CALLBACK event(HWINEVENTHOOK hook,DWORD ev,HWND w,LONG object,LONG child,DWORD,DWORD){
  auto l=active;if(!l||l->hwnd!=w||l->revoked!=End::running)return;
  bool owned=false;for(auto k:l->hooks)owned|=(k&&k==hook);if(!owned)return;
  if(ev==EVENT_SYSTEM_MINIMIZESTART||((ev==EVENT_OBJECT_DESTROY||ev==EVENT_OBJECT_HIDE)&&object==OBJID_WINDOW&&child==CHILDID_SELF))l->revoked=End::lost;
  else if(ev==EVENT_OBJECT_LOCATIONCHANGE&&object==OBJID_WINDOW&&child==CHILDID_SELF){RECT r{};if(GetClientRect(w,&r)&&(r.right!=l->original.right||r.bottom!=l->original.bottom))l->revoked=End::resized;}
 }
 PinnedItem()=default;
public:
 ~PinnedItem(){if(active==this)active=nullptr;for(auto h:hooks)if(h)UnhookWinEvent(h);if(item&&closed.value){try{item.Closed(closed);}catch(...){}}}
 static std::unique_ptr<PinnedItem> bind(Pin selected){
  insist(!active&&selected.pid!=GetCurrentProcessId()&&selected.hwnd<=UINTPTR_MAX,"invalid external selection");
  auto l=std::unique_ptr<PinnedItem>(new PinnedItem);l->pin=selected;l->hwnd=reinterpret_cast<HWND>((uintptr_t)selected.hwnd);
  DWORD mySession=0,sourceSession=0;insist(ProcessIdToSessionId(GetCurrentProcessId(),&mySession)&&ProcessIdToSessionId(selected.pid,&sourceSession)&&mySession==sourceSession,"wrong logon session");
  l->process.h=OpenProcess(SYNCHRONIZE|PROCESS_QUERY_LIMITED_INFORMATION,FALSE,selected.pid);DWORD handleFlags=0;
  insist(l->process.h&&GetHandleInformation(l->process.h,&handleFlags)&&!(handleFlags&HANDLE_FLAG_INHERIT)&&GetProcessId(l->process.h)==selected.pid&&birth_of(l->process.h)==selected.birth,"bad selected-process pin");
  DWORD pid=0;l->tid=GetWindowThreadProcessId(l->hwnd,&pid);l->klass=ATOM(GetClassLongPtrW(l->hwnd,GCW_ATOM));
  insist(pid==selected.pid&&l->tid&&l->klass&&eligible(l->hwnd)&&GetClientRect(l->hwnd,&l->original)&&l->original.right>0&&l->original.bottom>0,"ineligible window");
  active=l.get();const DWORD evs[]{EVENT_OBJECT_DESTROY,EVENT_OBJECT_HIDE,EVENT_SYSTEM_MINIMIZESTART,EVENT_OBJECT_LOCATIONCHANGE};for(size_t i=0;i<4;i++){
   l->hooks[i]=SetWinEventHook(evs[i],evs[i],nullptr,event,selected.pid,l->tid,WINEVENT_OUTOFCONTEXT);insist(l->hooks[i]!=nullptr,"cannot watch source lifecycle");}
  pump();insist(l->state()==End::running,"source lost before binding");
  auto factory=winrt::get_activation_factory<gc::GraphicsCaptureItem,IGraphicsCaptureItemInterop>();winrt::check_hresult(factory->CreateForWindow(l->hwnd,winrt::guid_of<gc::IGraphicsCaptureItem>(),winrt::put_abi(l->item)));
  auto v=l->vanished;l->closed=l->item.Closed([v](auto const&,auto const&){v->store(true);});pump();insist(l->state()==End::running,"source lost during bind");
  return l;
 }
 End state(){if(revoked!=End::running)return revoked;DWORD pid=0;RECT r{};
  if(vanished->load()||WaitForSingleObject(process.h,0)!=WAIT_TIMEOUT||GetWindowThreadProcessId(hwnd,&pid)!=tid||pid!=pin.pid||!eligible(hwnd)||ATOM(GetClassLongPtrW(hwnd,GCW_ATOM))!=klass||!GetClientRect(hwnd,&r))return revoked=End::lost;
  if(r.right!=original.right||r.bottom!=original.bottom)return revoked=End::resized;return End::running;
 }
 gc::GraphicsCaptureItem capability()const{return item;}
};
inline thread_local PinnedItem* PinnedItem::active=nullptr;

template<class Io,class Bind,class Run> static int serve_scoped(Io& io,Bind&& bind,Run&& run){
 Pin pin{};bool armed=false,terminal=false;
 auto report=[&](u32 op,End r){io.reply(op,r,pin);if(op>=3)terminal=true;};
 try{
  const auto start=GetTickCount64();std::optional<Command> m;
  while(!(m=io.poll())&&!io.eof){insist(GetTickCount64()-start<=5000,"no bind received");Sleep(5);}
  if(!m)return 3;pin=m->pin;insist(m->op==1,"first operation must bind");
  auto live=bind(pin);report(1,End::running); // NO GPU, WGC pool/session, or audio before Arm
  for(;;){
   pump();auto s=live->state();if(s!=End::running){report(3,s);return 0;}
   auto c=io.poll();if(io.eof){report(3,End::stopped);return 0;}
   if(!c){MsgWaitForMultipleObjectsEx(0,nullptr,25,QS_ALLINPUT,MWMO_INPUTAVAILABLE);continue;}
   insist(c->pin==pin,"command identity mismatch");
   if(c->op==3){report(3,End::stopped);return 0;}
   insist(c->op==2,"arm expected exactly once");pump();s=live->state();
   if(s!=End::running){report(3,s);return 0;}break;
  }
  armed=true;report(2,End::running);bool stopping=false;End ctl=End::running;
  auto poll=[&](){pump();auto s=live->state();if(s!=End::running)return s;
   if(ctl!=End::running)return ctl;
   try{auto c=io.poll();if(io.eof)return ctl=End::error;
    if(c){if(c->op!=3||!(c->pin==pin)||stopping)return ctl=End::error;stopping=true;}
   }catch(...){return ctl=End::error;}return End::running;};
  cap::BoundSource src{live->capability(),reinterpret_cast<HWND>((uintptr_t)pin.hwnd),pin.pid,pin.birth,pin.generation,poll};
  auto result=run(src,io,[&]{return stopping;});report(3,result.reason);return result.reason==End::error?1:0;
 }catch(...){if(!terminal)try{report(armed?3:4,End::error);}catch(...){}return 1;}
}
template<class Io,class Stop,class Run>
static cap::Outcome with_media(const cap::BoundSource& src,Io& io,Stop&& stop,Run&& run,const cap::Options& opts){
 cap::wire::Pipe pipe(io.out);winrt::check_hresult(MFStartup(MF_VERSION));struct Mf{~Mf(){MFShutdown();}} mf;
 return run(src,pipe,stop,opts);
}
