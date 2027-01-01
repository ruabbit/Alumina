use crate::{files::OpenFile,files::Endpoint,machine::Machine};
use std::{cell::{OnceCell,RefCell},rc::Rc};
use anyhow::Result;

#[derive(Clone,Default)]
pub struct Inet { pub local:RefCell<Vec<u8>>, pub peer:RefCell<Vec<u8>> }
fn wildcard(family:u32)->Vec<u8>{let mut addr=vec![0;if family==30{28}else{16}];addr[0]=addr.len()as u8;addr[1]=family as u8;addr}
fn bind(m:&Machine,s:&Rc<OpenFile>,mut addr:Vec<u8>)->Result<(),u32>{
    if !s.inet.local.borrow().is_empty(){return Err(22);}
    let mut sockets=m.world.inet.borrow_mut();let family=s.socket_family;let kind=s.socket_type;
    let mut port=u16::from_be_bytes([addr[2],addr[3]]);
    let busy=|port|sockets.get(&(family,kind,port)).and_then(std::rc::Weak::upgrade).is_some();
    if port==0 {port=(49152..=65535).find(|&n|!busy(n)).ok_or(48u32)?;}else if busy(port){return Err(48);}
    addr[2..4].copy_from_slice(&port.to_be_bytes());*s.inet.local.borrow_mut()=addr;
    sockets.insert((family,kind,port),Rc::downgrade(s));Ok(())
}
impl Machine {
    pub fn inet_endpoint(&mut self,s:&Rc<OpenFile>,id:i32,b:u32,c:u32)->Result<u32>{
        let family=s.socket_family;let width=if family==30{28}else{16};
        if id==31||id==32 {let selected=if id==31{&s.inet.peer}else{&s.inet.local};let mut addr=selected.borrow().clone();if addr.is_empty(){if id==31{return Ok(57);}addr=wildcard(family);}self.put_sockaddr(b,c,&addr)?;return Ok(0);}
        if c<width{return Ok(22);}let mut addr=self.read(b,width as usize)?;if addr[1]!=family as u8{return Ok(47);}addr[0]=width as u8;
        let local=if family==2{addr[4]==127||addr[4..8]==[0;4]}else{addr[8..23]==[0;15]&&addr[23]<=1&&addr[24..28]==[0;4]};
        if cfg!(target_os="macos")
            && family==2
            && (addr[4..8]==crate::wireless::ipv4_address()
                || (crate::cellular_net::device_has_baseband() && addr[4..8]==crate::cellular_net::ipv4_address()))
            && id==104
        {
            return Ok(bind(self,s,addr).err().unwrap_or(0));
        }
        if !local{return Ok(if id==104{49}else{51});}
        if id==104{return Ok(bind(self,s,addr).err().unwrap_or(0));}
        if s.socket_type!=1{return Ok(45);}if s.endpoint.get().is_some(){return Ok(56);}
        let port=u16::from_be_bytes([addr[2],addr[3]]);let Some(server)=self.world.inet.borrow().get(&(family,1,port)).and_then(std::rc::Weak::upgrade)else{return Ok(61);};
        let Some(cap)=server.backlog.get()else{return Ok(61);};if server.pending.borrow().len()>=cap{return Ok(35);}
        if s.inet.local.borrow().is_empty(){let mut src=wildcard(family);if family==2{src[4..8].copy_from_slice(&[127,0,0,1]);}else{src[23]=1;}if let Err(e)=bind(self,s,src){return Ok(e);}}
        let(a,b)=Endpoint::pair(true);let _=s.endpoint.set(a);*s.inet.peer.borrow_mut()=addr.clone();let peer=OpenFile{socket_family:family,socket_type:1,inet:Inet{local:addr.into(),peer:s.inet.local.clone()},endpoint:OnceCell::from(b),options:server.options.clone(),..OpenFile::new("socket",2)};server.pending.borrow_mut().push_back(Rc::new(peer));crate::threads::bump_wake_epoch();Ok(0)
    }
    pub fn put_sockaddr(&mut self,p:u32,len:u32,addr:&[u8])->Result<()> {let cap=self.u32(len)?as usize;self.put(p,&addr[..cap.min(addr.len())])?;self.put(len,&(addr.len()as u32).to_le_bytes())}
}
