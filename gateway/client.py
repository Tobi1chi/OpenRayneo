"""Python 3.10+. Only the optional generate command contacts your model."""
import json, os, time, sys, pathlib
from urllib.request import Request, urlopen

def request(url, key, body=None):
    headers={'Content-Type':'application/json','Authorization':'Bearer '+key}
    data=None if body is None else json.dumps(body,ensure_ascii=False).encode()
    with urlopen(Request(url,data=data,headers=headers),timeout=60) as r:
        return json.load(r)

def api(path,body=None):
    return request('http://127.0.0.1:8769/'+path,os.environ['OPENRAYNEO_KEY'],body)

class View:
    def __init__(self,card):
        response=api('ui',{**card,'type':'ui.mount'})
        self.meta={'id':card['id'],'rev':response['rev']}
        self.cursor=response['cursor']
        self.seq=0
    def update(self,**data):
        self.seq+=1
        return api('ui',{**self.meta,'type':'ui.state','seq':self.seq,'data':data})
    def events(self):
        for e in api('events?after='+str(self.cursor)):
            self.cursor=e['cursor']
            if all(e[k]==v for k,v in self.meta.items()):
                yield e['action']
    def close(self):
        return api('ui',{**self.meta,'type':'ui.unmount'})

sample=pathlib.Path(__file__).with_name('card.json')
def generate(prompt):
    rules="""仅输出一份 JSON 眼镜卡片。使用用户给出的数据，未知数值用文字说明或标明模拟。
type 固定 ui.mount。id 与 bind 用字母开头的简短英文标识符。title 最多17字符。
blocks 1到12个，非text每行并排两个，text占整行，每两行自动分页，每行不同 bind，对应 data 中的同名键。
kind 可选 text(1到22字符)、metric(必须另有label最多10字符，值为短数字或最多11字符)、
progress和gauge(数字0到100)、sparkline(2到48个数字的数组)、histogram(2到24个非负数的数组)，图表附上6字以内的label。不能输出代码。
actions 固定为 [{"id":"ok","label":"知道了"},{"id":"later","label":"稍后"}]。
结构参考 """+sample.read_text(encoding='utf8')
    reply=request(os.environ['MODEL_URL'],os.environ.get('MODEL_KEY','local'),{
        'model':os.environ['MODEL_NAME'],'messages':[{'role':'system','content':rules},
        {'role':'user','content':prompt}],'temperature':0.2})
    card=json.loads(reply['choices'][0]['message']['content'])
    card.update(type='ui.mount',actions=[{'id':'ok','label':'知道了'},{'id':'later','label':'稍后'}])
    print(json.dumps(card,ensure_ascii=False,indent=2))

def demo():
    v=View(json.loads(sample.read_text(encoding='utf8')))
    print('已推送模拟进度。选择查看详情或稍后，Ctrl+C 结束。',flush=True)
    pct=64
    while True:
        for action in v.events():
            print('选择',action,flush=True)
            if action=='later':
                v.close()
                return
            if action=='detail':
                v=View(dict(id='detail',title='测试详情 · 模拟',blocks=[
                    dict(kind='text',bind='note'),dict(kind='sparkline',bind='series')],
                    data=dict(note='近六轮 Recall@5 趋势',series=[70,72,81,79,84,86]),
                    actions=[dict(id='back',label='返回'),dict(id='later',label='关闭')]))
            elif action=='back':
                v=View(json.loads(sample.read_text(encoding='utf8')))
            break
        if v.meta['id']=='bench' and pct<100:
            pct+=1
            v.update(samples=f'{pct*6} / 600',pct=pct)
        time.sleep(1)

if __name__=='__main__':
    args=sys.argv[1:]
    if not args: demo()
    elif args[0]=='generate': generate(' '.join(args[1:]))
    elif args[0]=='push':
        v=View(json.loads(pathlib.Path(args[1]).read_text(encoding='utf8')))
        print(v.meta,flush=True)
        while True:
            for action in v.events(): print(action,flush=True)
            time.sleep(.5)
    else: raise SystemExit('client.py [generate PROMPT | push FILE]')
