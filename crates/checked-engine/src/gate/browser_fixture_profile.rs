//! Only two fixed sRGB charts emitted by the isolated test WebView are eligible.
//! No profile bytes are inflated, written to disk, or passed to a color decoder.
use super::{BrowserSnapshot,R,check_png};
impl BrowserSnapshot {
    pub(crate) fn normalize_generated_css_chart(&mut self)->R<()> {
        if self.failed || self.ticket.dimensions()!=(320,180){return Err("Not a completed generated CSS chart".into())}
        strip_fixture_profile(&mut self.bytes)
    }
}
fn crc32(bytes:&[u8])->u32 {
    let mut c=!0u32;
    for b in bytes {c^=u32::from(*b);for _ in 0..8{c=(c>>1)^(0xedb88320 & 0u32.wrapping_sub(c&1));}}
    !c
}
fn strip_fixture_profile(p:&mut Vec<u8>)->R<()> {
    if !(57..=65536).contains(&p.len()) || !p.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"){return Err("Invalid generated chart envelope".into())}
    let (mut at,mut count,mut skip)=(33,0,None);let(mut idat,mut srgb)=(false,false);
    while at<p.len(){
        if p.len()-at<12||count>=4096{return Err("Invalid generated chart chunk".into())}
        let n=u32::from_be_bytes(p[at..at+4].try_into().unwrap()) as usize;
        if n>p.len()-at-12{return Err("Truncated generated chart chunk".into())}
        let end=at+12+n;
        match &p[at+4..at+8]{
          b"iCCP"=>{
            if skip.is_some()||idat||srgb||!(5..=4096).contains(&n){return Err("Unexpected generated chart profile placement or size".into())}
            let d=&p[at+8..end-4];let i=d.iter().take(80).position(|b|*b==0).ok_or("Invalid generated chart profile name")?;
            if i==0||i+3>n||d[i+1]!=0||!d[..i].iter().all(|b|matches!(b,32..=126))||
                  p[end-4..end]!=crc32(&p[at+4..end-4]).to_be_bytes(){return Err("Invalid generated chart profile envelope".into())}
            skip=Some(at..end);
          }
          b"sRGB"=>{if skip.is_some(){return Err("Conflicting generated chart color spaces".into())}srgb=true;}
          b"IDAT"=>idat=true,
          _=>{}
        }
        count+=1;at=end;
    }
    if let Some(r)=skip{p.drain(r);}
    check_png(p,320,180)
}
#[cfg(test)]mod tests{
    use super::*;
    include!("browser_fixture_bytes.rs");
    fn chunk(t:&[u8;4],d:&[u8])->Vec<u8>{let mut c=(d.len() as u32).to_be_bytes().to_vec();c.extend(t);c.extend(d);c.extend(crc32(&c[4..]).to_be_bytes());c}
    fn put(p:&[u8],n:usize,c:&[u8])->Vec<u8>{[&p[..n],c,&p[n..]].concat()}
    fn plain()->Vec<u8>{let mut p=FIXTURE[..33].to_vec();let mut i=33;
        while i<FIXTURE.len(){let e=i+12+u32::from_be_bytes(FIXTURE[i..i+4].try_into().unwrap()) as usize;
           if matches!(&FIXTURE[i+4..i+8],b"IDAT"|b"IEND"){p.extend(&FIXTURE[i..e])}i=e;}p}
    #[test]fn only_fixture_screenshots_strip_one_profile_and_preserve_every_other_byte(){
        assert_eq!(crc32(b"123456789"),0xcbf43926);let p=plain();let c=chunk(b"iCCP",b"sRGB\0\0opaque");
        let mut normalized=put(&p,33,&c);assert!(check_png(&normalized,W,H).is_err());
        strip_fixture_profile(&mut normalized).unwrap();assert_eq!(normalized,p);
        let mut unchanged=FIXTURE.to_vec();strip_fixture_profile(&mut unchanged).unwrap();assert_eq!(unchanged,FIXTURE);
        let mut bad_crc=c.clone();*bad_crc.last_mut().unwrap()^=1;let mut big=b"sRGB\0\0".to_vec();big.resize(4097,1);
        for mut invalid in [put(&put(&p,33,&c),33,&c),put(&p,p.len()-12,&c),put(&p,33,&bad_crc),
           put(&p,33,&chunk(b"iCCP",b"sRGB\0\x01wrong-method")),put(&p,33,&chunk(b"iCCP",&big)),
           put(&put(&p,33,&c),33,&chunk(b"sRGB",&[0])),put(&p,33,&chunk(b"tEXt",b"unexpected"))]{
             assert!(strip_fixture_profile(&mut invalid).is_err());
        }
    }
}