// Private child of the Windows replay host. No arguments, no default target, no enumeration.
// Three inherited pipes only: stdin=48B RCCT commands, stdout=v2 media, stderr=48B RCAK states.
// Host owns the explicit user choice/consent, independent handle and immediate local revocation.
#include "native_broker_common.hpp"
struct Control {
 HANDLE in,out,ack;ULONGLONG partialSince=0; bool eof=false;
 Control():in(GetStdHandle(STD_INPUT_HANDLE)),out(GetStdHandle(STD_OUTPUT_HANDLE)),ack(GetStdHandle(STD_ERROR_HANDLE)){
  for(auto h:{in,out,ack})insist(h&&h!=INVALID_HANDLE_VALUE&&GetFileType(h)==FILE_TYPE_PIPE,"private pipes required");
  insist(!CompareObjectHandles(in,out)&&!CompareObjectHandles(in,ack)&&!CompareObjectHandles(ack,out),"private pipes must be distinct");
 }
 std::optional<Command> poll(){DWORD avail=0;if(!PeekNamedPipe(in,nullptr,0,nullptr,&avail,nullptr)){
    if(GetLastError()==ERROR_BROKEN_PIPE){eof=true;return {};}winrt::throw_last_error();}
  insist(avail<=4*48,"control backlog");if(avail<48){if(avail){if(!partialSince)partialSince=GetTickCount64();insist(GetTickCount64()-partialSince<2000,"partial control timeout");}return {};}
  partialSince=0;BYTE b[48]{};DWORD got=0;insist(ReadFile(in,b,48,&got,nullptr)&&got==48,"truncated control");
  insist(!memcmp(b,"RCCT",4)&&le(b+4,2)==1&&le(b+6,2)==48&&!le(b+40,8),"bad command header");
  Command m{(u32)le(b+8,4),{(DWORD)le(b+12,4),le(b+16,8),le(b+24,8),le(b+32,8)}};
  insist(m.op>=1&&m.op<=3&&m.pin.pid&&m.pin.hwnd&&m.pin.birth&&m.pin.generation,"invalid command");return m;
 }
 void reply(u32 op,End reason,const Pin& s){BYTE b[48]{};memcpy(b,"RCAK",4);put(b+4,1,2);put(b+6,48,2);put(b+8,op,4);put(b+12,(u32)reason,4);put(b+16,s.generation,8);put(b+24,s.pid,4);put(b+28,GetCurrentProcessId(),4);put(b+32,s.hwnd,8);put(b+40,s.birth,8);
  DWORD written=0;insist(WriteFile(ack,b,sizeof(b),&written,nullptr)&&written==sizeof(b),"status pipe unavailable");}
};
static int serve(Control& io){return serve_scoped(io,PinnedItem::bind,[](const cap::BoundSource& s,Control& io,const auto& stop){return with_media(s,io,stop,cap::run_bound,cap::Options{});});}
int wmain(int argc,wchar_t**){if(argc!=1)return 2;try{
 SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);Control c;winrt::init_apartment(winrt::apartment_type::multi_threaded);return serve(c);
 }catch(...){return 1;}}

