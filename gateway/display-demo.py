"""Example task producer and action consumer. All data is synthetic."""
import json
import time
from pathlib import Path
from client import View, api

def load(name):
    return json.loads(Path(__file__).with_name(name+'.json').read_text(encoding='utf8'))

def demo():
    base, detail = load('display'), load('detail')
    if api('status')['card']:
        raise SystemExit('当前已有卡片，请先让原任务撤卡。')
    page = View(base)
    started = time.monotonic()
    print('模拟实验 · 查看详情 / 返回概览 / 收起', flush=True)
    try:
        while True:
            current = api('status')['card']
            if not current or any(current[k] != v for k,v in page.meta.items()):
                return
            for action in page.events():
                if action == 'hide':
                    page.close()
                    return
                page = View(detail if action == 'detail' else base)
                break
            pct = min(100, 64 + int(time.monotonic()-started))
            data = base['data']
            if pct > data['pct']:
                data.update(pct=pct, samples=f'{6*pct} / 600', eta=f'{(100-pct+2)//3} 分钟' if pct<100 else '已完成',rate=data['rate'][1:]+[16+(pct*7)%8])
                if pct == 100:
                    base['title'] = '召回实验 · 完成'
                if page.meta['id'] == base['id']:
                    if pct == 100:
                        page = View(base)
                    else:
                        page.update(**data)
            time.sleep(.35)
    except KeyboardInterrupt:
        page.close()

if __name__ == '__main__':
    demo()
