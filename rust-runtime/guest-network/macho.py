"""Wrap a fixed-address freestanding ARM entry point in an iOS 5 dynamic executable."""
import struct

def executable(code, framework='/System/Library/Frameworks/SystemConfiguration.framework/SystemConfiguration', tail_pad=0):
    u=lambda *v:struct.pack('<'+'I'*len(v),*v)
    label=lambda s:s.encode().ljust(16,b'\0')
    def segment(s,vm,size,off,n,prot,sec=b''):
        return u(1,56+len(sec))+label(s)+u(vm,size,off,n,prot,prot,bool(sec),0)+sec
    def string_command(cmd,s,library):
        offset=24 if library else 12
        b=s.encode()+b'\0';b=b.ljust((len(b)+3)&~3,b'\0');return u(cmd,offset+len(b),offset)+(u(0,0,0) if library else b'')+b
    end=(4096+len(code)+tail_pad+4095)&~4095
    sec=label('__text')+label('__TEXT')+u(0x5000,len(code),4096,2,0,0,0x80000400,0,0)
    commands=[segment('__PAGEZERO',0,16384,0,0,0),segment('__TEXT',0x4000,end,0,end,5,sec),segment('__LINKEDIT',0x4000+end,4096,end,4,1),u(0x80000022,48,*([0]*10)),u(2,24,end,0,end,4),u(11,80,*([0]*18)),string_command(14,'/usr/lib/dyld',False),u(0x25,16,0x50000,0x50000),u(5,84,1,17,*([0]*15),0x5000,0),string_command(12,'/usr/lib/libSystem.B.dylib',True),string_command(12,framework,True)]
    data=b''.join(commands);head=u(0xfeedface,12,9,2,len(commands),len(data),0x85)+data;assert len(head)<4096
    return (head.ljust(4096,b'\0')+code).ljust(end,b'\0')+bytes(4)
