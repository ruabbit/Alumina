#!/usr/bin/env python3
"""Validate the packaged display and guest lockdown receipts. Pass the evidence directory."""
import argparse
import json
import plistlib
import re
from pathlib import Path

EXPECTED = {'ProductVersion': '5.0', 'BasebandVersion': '1.0.11', 'BasebandStatus': 'BBRejectedTicket', 'SIMStatus': 'kCTSIMSupportSIMStatusNotInserted'}

def read_checked(path):
    text = path.read_text(errors='replace')
    error = re.search(r'UnhandledException|unimplemented (?:BSD syscall|Mach trap)|guest stopped before|stage \d+ timed out|^PID \d+ .* exited [1-9]\d*\b|(?<!\d)-(?:42180|42032)\b', text, re.M)
    if error:
        raise ValueError(f'{path.name}: {error.group()}')
    return text

def display(path):
    text = read_checked(path)
    rows = [(stage, float(t)) for stage, t in re.findall(r'^accepted (\w+) ([\d.]+)s$', text, re.M)]
    if [s for s, _ in rows] != ['lock', 'off', 'wake', 'home'] or not all(a[1] < b[1] for a, b in zip(rows, rows[1:])) or 'guest stopped: stopped' not in text.splitlines():
        raise ValueError(f'{path.name}: incomplete display cycle')
    result = dict(rows)
    result['home_button_to_lock'] = round(result['wake'] - result['off'], 3)
    return result

def radio(path):
    text = read_checked(path)
    result = {}
    for key, line in re.findall(r'^bb-query (\w+) reply=(.+)$', text, re.M):
        payload = plistlib.loads(json.loads(line).encode())
        if key in result or payload.get('Request') != 'GetValue' or payload.get('Key') != key:
            raise ValueError(f'{path.name}: invalid or duplicate reply for {key}')
        result[key] = payload['Value']
    live = re.findall(r'^bb-live pid=\d+ program=(\S+) exit=(.*)$', text, re.M)
    if result != EXPECTED or {Path(p).name for p, status in live if status == 'None'} != {'lockdownd', 'CommCenter'} or any(status != 'None' for _,status in live):
        raise ValueError(f'{path.name}: incomplete radio values or service liveness')
    return result

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    base = parser.parse_args().directory
    results = {}
    for os_name, default, offline, query in [('macOS','mac-display','mac-offline','mac-radio-full'), ('Linux','linux-display','linux-offline','linux-offline'), ('Windows','windows-display','win-offline','win-offline')]:
        results[os_name] = {'default_seconds': display(base/(default+'.log')), 'offline_seconds': display(base/(offline+'.log')), 'lockdown': radio(base/(query+'.log'))}
    print(json.dumps(results, indent=2))

if __name__ == '__main__':
    main()
