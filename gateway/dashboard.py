"""Synthetic load source. Reports HTTP acceptance, never physical display FPS."""
from client import View, sample
import argparse
import json
import math
import time

parser = argparse.ArgumentParser()
parser.add_argument('--hz', type=float, default=2)
parser.add_argument('--seconds', type=int, default=60)
args = parser.parse_args()
if not .2 <= args.hz <= 20 or not 1 <= args.seconds <= 3600:
    parser.error('0.2 <= hz <= 20, 1 <= seconds <= 3600')
card = json.loads(sample.with_name('dashboard.json').read_text(encoding='utf8'))
card['title'] = 'GPU · 模拟推送'
card['actions'][1]['label'] = '暂停/继续'
view = View(card)
start = time.monotonic()
next_poll = next_frame = start
held = False
sent = 0
temp, power = card['data']['temp'], card['data']['power']
while (now := time.monotonic()) - start < args.seconds:
    elapsed = now - start
    force = False
    if now >= next_poll:
        for event in view.events():
            if event == 'hold':
                held = not held
            elif event == 'refresh':
                force = True
            print(event, 'paused' if held else 'active', flush=True)
        next_poll = now + .25
    if force or (not held and now >= next_frame):
        load = round(65 + 25 * math.sin(elapsed) + 8 * math.cos(4 * elapsed))
        temp = temp[1:] + [round(45 + load / 3)]
        power = power[1:] + [load * 2 + 15]
        result = view.update(load=load, temp=temp, power=power, step='seq '+str(sent+1),
                             mem=round(65+14*math.cos(elapsed)),run=100*elapsed/args.seconds)
        sent += 1
        if sent == 1 or not sent % max(1, round(args.hz*5)):
            print('seq', sent, 'WSS connected', result['connected'], flush=True)
        next_frame = now + 1 / args.hz
    time.sleep(.002 if not held else .05)
print('Gateway accepted', sent, 'updates. Not a display FPS measurement.')
