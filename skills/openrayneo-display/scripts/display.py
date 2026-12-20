"""Local OpenRayneo controller. Python 3.10+, stdlib only."""
import argparse, json, os, sys
from urllib.parse import urlencode
from urllib.request import Request, build_opener, HTTPRedirectHandler, ProxyHandler
from urllib.error import HTTPError

class LocalOnly(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None

def run():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("status")
    signals = sub.add_parser("signals")
    signals.add_argument("after", type=int, nargs="?", default=0)
    signals.add_argument("--channel", default="")
    sub.add_parser("events").add_argument("after", type=int)
    for name in ("mount","define","present"):
        sub.add_parser(name).add_argument("file", nargs="?", default="-")
    for name in ("update", "close", "focus"):
        p = sub.add_parser(name)
        p.add_argument("id")
        p.add_argument("rev", type=int)
        if name == "update":
            p.add_argument("seq", type=int)
            p.add_argument("data", nargs="?", default="-")
    a = parser.parse_args()
    key = os.getenv("OPENRAYNEO_KEY")
    if not key:
        parser.error("Set OPENRAYNEO_KEY on the gateway machine")
    path, payload = "ui", None
    if a.cmd == "status":
        path = "status"
    elif a.cmd == "signals":
        path = "signals?" + urlencode({"after": a.after, "channel": a.channel})
    elif a.cmd == "events":
        path = "events?after=" + str(a.after)
    elif a.cmd in ("mount","define","present"):
        if a.file == "-":
            payload = json.load(sys.stdin)
        else:
            with open(a.file, encoding="utf8") as f:
                payload = json.load(f)
        if a.cmd == "define":
            payload = {"layout":payload}
        payload["type"] = "ui." + a.cmd
    else:
        payload = dict(type="ui.focus" if a.cmd == "focus" else "ui.unmount", id=a.id, rev=a.rev)
        if a.cmd == "update":
            data = json.load(sys.stdin) if a.data == "-" else json.loads(a.data)
            payload.update(type="ui.state", seq=a.seq, data=data)
    body = None if payload is None else json.dumps(payload, ensure_ascii=False,allow_nan=False).encode()
    req = Request("http://127.0.0.1:8769/"+path, data=body,
                  headers={"Authorization":"Bearer "+key,"Content-Type":"application/json"})
    with build_opener(ProxyHandler({}),LocalOnly()).open(req,timeout=5) as r:
        print(json.dumps(json.load(r),ensure_ascii=False))
if __name__ == "__main__":
    try:
        run()
    except HTTPError as e:
        sys.exit(f"Gateway HTTP {e.code}: verify key, Wire version, schema, rev and seq")
    except (ValueError, TypeError, OSError) as e:
        sys.exit(str(e))
