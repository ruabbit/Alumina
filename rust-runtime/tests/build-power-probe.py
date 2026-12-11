"""Build the firmware comparison for the ignored Rust modular power test."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

here = Path(__file__).resolve().parent
sys.path.insert(0, str(here.parent / 'guest-network'))
from macho import executable
power, reducer, original = json.loads((here.parent/'resources/net-device.json').read_text())['power']
with tempfile.TemporaryDirectory() as t:
    temp = Path(t)
    layout = temp/'layout.ld'
    layout.write_text('SECTIONS { . = 0x5000; .text : { *(.entry) *(.text*) *(.rodata*) } }')
    subprocess.run(['arm-none-eabi-gcc', '-marm', '-march=armv7-a', '-ffixed-r9', '-Os', '-ffreestanding', '-nostdlib', '-fno-builtin', '-T', layout, f'-DPOWER={power}u', f'-DREDUCER={reducer}u', f'-DORIGINAL={original}u', here/'firmware-power.c', '-o', temp/'qa.elf'], check=True)
    subprocess.run(['arm-none-eabi-objcopy', '-O','binary', temp/'qa.elf',temp/'qa.bin'],check=True)
    Path(sys.argv[1]).write_bytes(executable((temp/'qa.bin').read_bytes()))
