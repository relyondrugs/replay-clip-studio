// RCCT/RCAK v2: epoch pins the profile once; status and media never share a pipe.
#pragma once
#include "native_broker_common.hpp"
struct CaptureQuality {DWORD fps=0,bps=0;bool operator==(const CaptureQuality&)const=default;};
static bool allowed(CaptureQuality p){return p==CaptureQuality{30,8000000}||p==CaptureQuality{60,16000000};}
struct V2Control {
 HANDLE in,out,ack;ULONGLONG partialSince=0;bool eof=false;std::optional<CaptureQuality> profile;
 V2Control():in(GetStdHandle(STD_INPUT_HANDLE)),out(GetStdHandle(STD_OUTPUT_HANDLE)),ack(GetStdHandle(STD_ERROR_HANDLE)){
  for(auto h:{in,out,ack})insist(h&&h!=INVALID_HANDLE_VALUE&&GetFileType(h)==FILE_TYPE_PIPE,"private pipes required");
  insist(!CompareObjectHandles(in,out)&&!CompareObjectHandles(in,ack)&&!CompareObjectHandles(ack,out),"pipes must be distinct");}
 std::optional<Command> poll(){DWORD avail=0;if(!PeekNamedPipe(in,nullptr,0,nullptr,&avail,nullptr)){
  if(GetLastError()==ERROR_BROKEN_PIPE){eof=true;return {};}winrt::throw_last_error();}
  insist(avail<=4*56,"control backlog");if(avail<56){if(avail){if(!partialSince)partialSince=GetTickCount64();insist(GetTickCount64()-partialSince<2000,"partial control timeout");}return {};}
  partialSince=0;BYTE b[56]{};DWORD got=0;insist(ReadFile(in,b,sizeof(b),&got,nullptr)&&got==sizeof(b),"truncated control");
  insist(!memcmp(b,"RCCT",4)&&le(b+4,2)==2&&le(b+6,2)==56&&!le(b+40,8),"invalid V2");
  Command c{(u32)le(b+8,4),{(DWORD)le(b+12,4),le(b+16,8),le(b+24,8),le(b+32,8)}};
  CaptureQuality q{(DWORD)le(b+48,4),(DWORD)le(b+52,4)};insist(c.op>=1&&c.op<=3&&c.pin.pid&&c.pin.hwnd&&c.pin.birth&&c.pin.generation&&allowed(q),"unrecognized V2 fields");
  if(!profile){insist(c.op==1,"first command must bind");profile=q;}else insist(*profile==q,"mid-generation profile change");return c;}
 void reply(u32 op,End e,const Pin& s){BYTE b[56]{};memcpy(b,"RCAK",4);put(b+4,2,2);put(b+6,56,2);put(b+8,op,4);put(b+12,(u32)e,4);put(b+16,s.generation,8);put(b+24,s.pid,4);put(b+28,GetCurrentProcessId(),4);put(b+32,s.hwnd,8);put(b+40,s.birth,8);
  if(profile){put(b+48,profile->fps,4);put(b+52,profile->bps,4);}DWORD n=0;insist(WriteFile(ack,b,sizeof(b),&n,nullptr)&&n==sizeof(b),"ack pipe unavailable");}
};
