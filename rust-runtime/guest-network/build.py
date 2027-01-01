"""Build the freestanding radio adapter against the selected firmware shared cache."""
import argparse,hashlib,struct,subprocess,tempfile,re,json
from pathlib import Path
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('dyld_cache', type=Path)
parser.add_argument('--output-dir', type=Path)
modes = parser.add_mutually_exclusive_group()
modes.add_argument('--input-only', action='store_true', help='build the input forwarder without iOS 5 radio adapters')
modes.add_argument('--network-only', action='store_true', help='build the iOS 6 SystemConfiguration helper')
modes.add_argument('--netconfig-only', action='store_true', help='build netconfig.macho for any firmware (iOS 4/5/6)')
modes.add_argument('--ios4-helpers', action='store_true', help='build inputd and netconfig for iOS 4 shared caches')
args = parser.parse_args()
here=Path(__file__).resolve().parent;out=args.output_dir or here.parent/'resources';out.mkdir(parents=True,exist_ok=True);cache=args.dyld_cache.read_bytes();word=lambda at:struct.unpack_from('<I',cache,at)[0]
def cstring(at):return cache[at:cache.index(0,at)].decode(errors='replace')
maps=[struct.unpack_from('<QQQ',cache,word(16)+i*32) for i in range(word(20))];syms={};bindings={}
graphics_abi = None
for i in range(word(28)):
 row=word(24)+i*32;va=struct.unpack_from('<Q',cache,row)[0];image=cstring(word(row+24)).rsplit('/',1)[-1];base=next(o+va-a for a,n,o in maps if a<=va<a+n);p=base+28
 if args.input_only and image not in {'GraphicsServices','SpringBoardServices','CoreFoundation','libSystem.B.dylib','libsystem_kernel.dylib','libsystem_c.dylib','libsystem_notify.dylib','libnotify.dylib'}:
  continue
 for _ in range(word(base+16)):
  cmd,n=struct.unpack_from('<II',cache,p)
  if image == "GraphicsServices" and cmd == 0x25:  # LC_VERSION_MIN_IPHONEOS
   graphics_abi = word(p+8) >> 16
  if cmd==2:
   table,count,strings,_=struct.unpack_from('<4I',cache,p+8)
   for j in range(count):
    idx,kind,sect,desc,addr=struct.unpack_from('<IBBHI',cache,table+12*j)
    if sect and addr and idx:
     label=cstring(strings+idx)
     if image == 'BluetoothManager' and label.startswith('-[BluetoothManager '):
      syms[image,label.split(' ',1)[1][:-1]]=addr | int(bool(desc & 8))
     if image == 'PhotoLibrary' and label=='-[PLPhotoTileViewController loadView]':
      syms[image,label]=addr | int(bool(desc & 8))
     if image == 'EventKit' and label in ('-[EKPersistentSource constraints]', '-[EKPersistentSource refresh]'):
      syms[image,label]=addr | int(bool(desc & 8))
     if label.startswith('_'):
      label=label[1:];syms[image,label]=addr|(1 if desc&8 else 0)
      if kind&1 or image=='MobileWiFi' or (image in {'libdnsinfo.dylib','libSystem.B.dylib'} and label=='_dns_configuration_server_port'):bindings[label]=syms[image,label]
  p+=n
def build_input(directory):
 from macho import executable
 abi = 4 if (args.ios4_helpers and graphics_abi is None) else graphics_abi
 if abi not in (4, 5, 6):
  raise ValueError(f'unsupported GraphicsServices input ABI {abi}')
 source = (here / 'inputd.c').read_text()
 required = {'mach_task_self_'} | (set(re.findall(r'FN\((\w+)', source)) - {'n'})
 (directory / 'imports.h').write_text(''.join(f'#define ADDR_{name} {bindings[name]:#x}u\n' for name in sorted(required)))
 script = directory / 'input.ld'
 script.write_text('SECTIONS { . = 0x5000; .text : { *(.entry) *(.text*) *(.rodata*) } }')
 elf = directory / 'inputd.elf'
 subprocess.run(['arm-none-eabi-gcc', '-marm', '-march=armv7-a', '-ffixed-r9', '-Os', '-ffreestanding', '-fno-builtin', '-nostdlib', f'-DGS_INPUT_ABI={abi}', '-I', directory, '-T', script, here/'inputd.c', '-lgcc', '-o', elf], check=True)
 binary = directory / 'inputd.bin'
 subprocess.run(['arm-none-eabi-objcopy', '-O', 'binary', elf, binary], check=True)
 (out / 'inputd.macho').write_bytes(executable(binary.read_bytes(), '/System/Library/PrivateFrameworks/GraphicsServices.framework/GraphicsServices'))

def build_netconfig(directory, configd_dns=False):
 from macho import executable
 script = directory / 'config.ld'
 script.write_text('SECTIONS { . = 0x5000; .text : { *(.entry) *(.text*) *(.rodata*) } }')
 elf = directory / 'config.elf'
 flags = ['-DCONFIGD_OWNS_DNS'] if configd_dns else []
 subprocess.run(['arm-none-eabi-gcc', '-marm', '-march=armv7-a', '-ffixed-r9', '-Os', '-ffreestanding', '-fno-builtin', '-nostdlib', *flags, '-I', directory, '-T', script, here/'netconfig.c', '-o', elf], check=True)
 flat = directory / 'config.bin'
 subprocess.run(['arm-none-eabi-objcopy', '-O', 'binary', elf, flat], check=True)
 (out/'netconfig.macho').write_bytes(executable(flat.read_bytes(), tail_pad=256))

if args.ios4_helpers:
 with tempfile.TemporaryDirectory() as temp:
  directory = Path(temp)
  build_input(directory)
  (directory/'imports.h').write_text('')
  source = subprocess.check_output(['arm-none-eabi-gcc', '-E', '-I', directory, here/'netconfig.c'], text=True)
  required = set(re.findall(r'ADDR_(\w+)', source))
  (directory/'imports.h').write_text(''.join(f'#define ADDR_{name} {bindings[name]:#x}u\n' for name in sorted(required)))
  build_netconfig(directory, configd_dns=False)
 raise SystemExit(0)

if args.network_only or args.netconfig_only:
 configd_dns = (graphics_abi == 6)
 if args.network_only and not configd_dns:
  raise ValueError('expected iOS 6 firmware for the configd DNS interface')
 with tempfile.TemporaryDirectory() as temp:
  directory = Path(temp)
  (directory/'imports.h').touch()
  pre_flags = ['-DCONFIGD_OWNS_DNS'] if configd_dns else []
  source = subprocess.check_output(['arm-none-eabi-gcc', '-E', *pre_flags, '-I', directory, here/'netconfig.c'], text=True)
  required = set(re.findall(r'ADDR_(\w+)', source))
  if not required:
   raise ValueError('missing network helper imports')
  (directory/'imports.h').write_text(''.join(f'#define ADDR_{name} {bindings[name]:#x}u\n' for name in sorted(required)))
  build_netconfig(directory, configd_dns=configd_dns)
 raise SystemExit(0)

if args.input_only:
 with tempfile.TemporaryDirectory() as temp:
  build_input(Path(temp))
 raise SystemExit(0)
source=(here/'bluetooth.c').read_text()+(here/'device.c').read_text()+(here/'netconfig.c').read_text()+(here/'resolver.c').read_text()+(here/'bootstrap-cache.c').read_text()+(here/'inputd.c').read_text()+(here/'photo-rotation.c').read_text();imports={'mach_task_self_'}|set(re.findall(r'(?:FN|OBJ)\(\s*(\w+)',source))-{'name','n'}
with tempfile.TemporaryDirectory() as tmp:
 t=Path(tmp);(t/'imports.h').write_text(''.join('#define ADDR_%s 0x%xu\n'%(n,bindings[n]) for n in sorted(imports)));(t/'layout.ld').write_text('SECTIONS { . = 0xfff90000; .text : { *(.text*) *(.rodata*) } /DISCARD/ : { *(.ARM.attributes) *(.comment) } }');elf=t/'adapter.elf'
 # The adapter handles radio properties and notification lifetime, then
 # returns control to the original firmware routines where appropriate.
 forward=t/'property.S'
 assembly=['.syntax unified','.thumb','.text']
 for library, function, label, halfword, registers in [
     ('PhotoLibrary','-[PLPhotoTileViewController loadView]','original_photo_load',0xb5f0,'r4-r7, lr'),
     ('BluetoothManager','dealloc','original_bt_dealloc',0xb590,'r4, r7, lr'),
     ('Security','cczp_power','original_power',0xb5f0,'r4-r7, lr'),
     ('liblaunch.dylib','bootstrap_look_up3','original_lookup',0xb5f0,'r4-r7, lr'),
     ('MobileWiFi','WiFiDeviceClientCopyProperty','original_device_property',0xb5f0,'r4-r7, lr'),
     ('MobileWiFi','_WiFiDeviceClientCreate','original_device_create',0xb5f0,'r4-r7, lr'),
     ('MobileWiFi','__WiFiDeviceClientRelease','original_device_release',0xb590,'r4, r7, lr'),
     ('EventKit','-[EKPersistentSource constraints]','original_constraints',0xb5f0,'r4-r7, lr'),
     ('EventKit','-[EKPersistentSource refresh]','original_refresh',0xb5f0,'r4-r7, lr'),
 ]:
  symbol=syms[library,function]
  entry=symbol&~1
  offset=next(o+entry-a for a,n,o in maps if a<=entry<a+n)
  if not symbol&1 or struct.unpack_from('<H',cache,offset)[0]!=halfword:
   raise ValueError('unsupported guest prologue for '+function)
  assembly.extend([f'.global {label}', '.thumb_func', label+':',
                   f'  push {{{registers}}}', f'  ldr.w pc, ={symbol+2:#x}'])
 for runtime_function in ('objc_sync_enter','objc_sync_exit','_Unwind_SjLj_Register','_Unwind_SjLj_Unregister','_Unwind_SjLj_Resume'):
  assembly.extend([f'.global {runtime_function}', '.thumb_func', runtime_function+':',
                   f'  ldr.w pc, ={bindings[runtime_function]:#x}'])
 assembly.append('.section .note.GNU-stack,"",%progbits')
 forward.write_text('\n'.join(assembly)+'\n')
 eventkit=t/'eventkit.o'
 subprocess.run(['clang','-target','armv7-none-eabi','-march=armv7-a','-mthumb','-mfloat-abi=soft','-ffixed-r9','-fshort-enums','-Os','-ffreestanding','-fobjc-runtime=ios-5.0','-fobjc-exceptions','-fexceptions','-fsjlj-exceptions','-c',here/'eventkit.m','-o',eventkit],check=True)
 personality=bindings['__objc_personality_v0']
 subprocess.run(['arm-none-eabi-gcc','-marm','-march=armv7-a','-mfloat-abi=soft','-ffixed-r9','-Os','-ffreestanding','-fno-builtin','-nostdlib','-I',t,'-T',t/'layout.ld',f'-Wl,--defsym=__objc_personality_v0={personality:#x}',here/'device.c',here/'bootstrap-cache.c',here/'photo-rotation.c',forward,eventkit,'-lgcc','-o',elf],check=True)
 subprocess.run(['arm-none-eabi-objcopy','-O','binary',elf,out/'net-device.bin'],check=True);lookup={s.split()[2]:int(s.split()[0],16) for s in subprocess.check_output(['arm-none-eabi-nm','--defined-only',elf],text=True).splitlines() if len(s.split())==3};hooks=[]
 for line in (here/'hooks.txt').read_text().splitlines():
  lib,name,func=line.split();hooks.append([syms[lib,name],lookup[func],lib=='CoreTelephony'])
 for selector in ('constraints','refresh'):
  hooks.append([syms['EventKit',f'-[EKPersistentSource {selector}]'],lookup['synchronized_'+selector] | 1,False])
 (out/'net-device.json').write_text(json.dumps({'cache':hashlib.sha256(cache).hexdigest(),'hooks':hooks, 'photo_view':[syms['PhotoLibrary','-[PLPhotoTileViewController loadView]'],lookup['photo_load']], 'power':[syms['Security','cczp_power'],syms['Security','cczp_mod'],lookup['original_power']|1]},indent=2)+'\n')

 from macho import executable
 build_netconfig(t)

 # The input forwarder uses the same authenticated firmware symbol map.
 build_input(t)
