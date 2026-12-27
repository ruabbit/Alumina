"""Exercise the stock iOS About and Bluetooth panes using guest-only touch input.

Requires Pillow and Tesseract. The evidence directory must be new. Both visits
use stock labels, the framebuffer, and the raw guest console for verification.
"""
import argparse
import io
import json
import os
from pathlib import Path
import re
import subprocess
import time

from PIL import Image


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('references', type=Path)
    parser.add_argument('evidence', type=Path)
    args = parser.parse_args()
    out = args.evidence.resolve()
    out.mkdir(parents=True)
    log = out / 'guest.log'
    results = {}
    with log.open('w') as console, subprocess.Popen(
        [args.binary.resolve(), '--check-display', args.references.resolve(), out],
        env=dict(os.environ, ARMV7_QA_SCENE='interaction', ARMV7_TRACE_RADIO='1',
                 ARMV7_TRACE_RPC_ERRORS='1'), stdout=console, stderr=subprocess.STDOUT,
    ) as guest:
        index = 0

        def command(text):
            nonlocal index
            step = index
            index += 1
            tmp = out / 'command.tmp'
            tmp.write_text(text)
            tmp.replace(out / f'step-{step}.txt')
            if text == 'done':
                return guest.wait(15)
            limit = time.monotonic() + (155 if step == 0 else 15)
            while not (out / f'ack-{step}').exists():
                if guest.poll() is not None or time.monotonic() > limit:
                    raise RuntimeError(f'guest did not acknowledge {text} at step {step}')
                time.sleep(.08)
            if text == 'frame':
                raw = out / f'view-{step}.rgba'
                pixels = raw.read_bytes()  # 640 pixels wide; the height depends on the model
                picture = Image.frombytes('RGBA', (640, len(pixels) // 2560), pixels).convert('RGB')
                raw.unlink()
                return picture

        def expect(name, *labels, switch=None, rows=()):
            deadline = time.monotonic() + 24
            stable_since = None
            while time.monotonic() < deadline:
                picture = command('frame')
                png = out / (name + '.png')
                picture.save(png, compress_level=1)
                if name == 'home':
                    labels_image = picture.crop((320, 711, 636, 750)).convert('L').resize((948, 117))
                    data = io.BytesIO()
                    labels_image.save(data, 'PNG')
                    text = subprocess.check_output(
                        ['tesseract', 'stdin', 'stdout', '--psm', '7'],
                        input=data.getvalue(), stderr=subprocess.DEVNULL).decode()
                else:
                    text = subprocess.check_output(['tesseract', png, 'stdout'], stderr=subprocess.DEVNULL, text=True)
                if switch is False and 'off' not in text.casefold():
                    # The stock OFF track sometimes falls outside Tesseract's automatic text regions.
                    text += '\n' + subprocess.check_output(
                        ['tesseract', png, 'stdout', '--psm', '6'], stderr=subprocess.DEVNULL, text=True)
                # Blue track left of the thumb when powered on, white/grey when off.
                r, g, b = picture.getpixel((469, 179))
                on = b > r + 70 and g > r + 35
                row_matches = all(re.search(r'^' + re.escape(label) + r'[^\w\n]*'
                                            + re.escape(value) + r'\s*$', text, re.M | re.I)
                                  for label, value in rows)
                if row_matches and all(label.casefold() in text.casefold() for label in labels) and (switch is None or on == switch):
                    if stable_since is None:
                        stable_since = time.monotonic()
                    if time.monotonic() - stable_since >= 1.2:
                        results[name] = text.strip()
                        return
                else:
                    stable_since = None
                time.sleep(.25)
            raise RuntimeError(f'{name} failed to match {labels}, switch={switch}: {text}')

        def open_about(name):
            command('tap 150 98')
            expect(name, 'Name', 'Capacity', 'Available', '5.0 (9A334)')
            command('drag 152 412 152 150')
            expect(name + '-identity', rows=(('Model', 'MD234LL'),
                   ('Serial Number', 'SIMN94000001'), ('Wi-Fi Address', '7E:11:A1:DE:00:01'),
                   ('Bluetooth', '7E:11:A1:DE:00:02'), ('Modem Firmware', '1.0.11')))
            command('tap 35 42')
            expect(name + '-return', 'About', 'Software Update', 'Bluetooth')

        try:
            command('tap 273 328')
            expect('settings', 'General', 'Airplane Mode')
            command('tap 150 448')
            expect('general', 'About', 'Bluetooth')
            open_about('about-first')
            open_about('about-second')
            command('tap 150 358')
            expect('bluetooth-off', 'General Bluetooth', 'OFF', switch=False)
            command('tap 260 96')
            expect('bluetooth-on', 'Devices', switch=True)
            completed = 'Bluetooth discovery /Applications/Preferences.app/Preferences completed'
            limit = time.monotonic() + 15
            while completed not in log.read_text(errors='replace'):
                if guest.poll() is not None or time.monotonic() > limit:
                    raise RuntimeError('Bluetooth discovery did not finish while the pane was open')
                time.sleep(.15)
            expect('bluetooth-after-inquiry', 'Devices', switch=True)
            command('tap 35 42')
            expect('general-on', 'About', 'Bluetooth On')
            command('tap 150 358')
            expect('bluetooth-reopened', 'Devices', switch=True)
            command('tap 260 96')
            expect('bluetooth-off-again', 'Bluetooth', 'OFF', switch=False)
            command('tap 35 42')
            expect('general-off', 'About', 'Bluetooth Off')
            command('home')
            expect('home', 'App Store', 'Settings')
            if command('done'):
                raise RuntimeError('display check exited unsuccessfully')
            raw = log.read_text(errors='replace')
            if re.search(r'Please fix|Please add|Preferences exited (?!0\b)\d+|unimplemented (system call|syscall)|guest stopped|UnhandledException', raw):
                raise RuntimeError('guest console regression; see guest.log')
            (out / 'checks.json').write_text(json.dumps(results, indent=2) + '\n')
            print(f'{len(results)} screens verified, inquiry completed, guest exited cleanly')
        finally:
            if guest.poll() is None:
                guest.terminate()


if __name__ == '__main__':
    main()
