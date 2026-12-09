"""Hermetic tests for the OpenRayneo desktop glue (notify router + dictation)."""

from __future__ import annotations

import io
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

GLUE_DIR = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(GLUE_DIR))

import rayneo_dictate  # noqa: E402
import rayneo_notify  # noqa: E402

NOTIFY_SCRIPT = str(GLUE_DIR / "rayneo_notify.py")
NOTIFICATION_KEYS = {"title", "body", "appName", "appId", "subtitle", "notificationUID",
                     "timestamp", "category"}
HEALTH_KEYS = {"ok", "bleReady", "rfcommConnected", "dataChannelReady", "transport"}
VIRTUAL_MIC_KEYS = {"running", "audioState", "source", "engine", "stopping", "sid",
                    "audioPackets", "decodedSeconds", "decodeErrors", "audioRMS", "recording",
                    "virtualMicrophone", "virtualMicrophones", "error"}
NATIVE_KEYS = {"active", "capturing", "wakeID", "wake", "captureID", "audioPackets",
               "audioBytes", "decodedSeconds", "error", "events", "sequence",
               "officialCloudEnabled"}


def health(data_ready=False, rfcomm=False):
    return {"ok": True, "bleReady": data_ready, "rfcommConnected": rfcomm,
            "dataChannelReady": data_ready, "transport": "rfcomm" if rfcomm else "ble"}


def virtual_mic(running, sid=None):
    return {"running": running, "audioState": "waiting" if running else "stopped",
            "source": "glasses", "engine": "virtual-microphone", "stopping": False, "sid": sid,
            "audioPackets": 0, "decodedSeconds": 0.0, "decodeErrors": 0, "audioRMS": 0.0,
            "recording": None, "virtualMicrophone": None, "virtualMicrophones": [], "error": None}


def native(sequence=0, events=(), active=False, capturing=False, wake_id=None, rc=None):
    return {"active": active, "capturing": capturing, "wakeID": wake_id,
            "wake": {} if rc is None else {"rc": rc}, "captureID": wake_id if capturing else None,
            "audioPackets": 0, "audioBytes": 0, "decodedSeconds": 0.0, "error": None,
            "events": list(events), "sequence": sequence, "officialCloudEnabled": False}


def event(sequence, kind, wake_id=None, rc=None):
    return {"sequence": sequence, "kind": kind, "wakeID": wake_id, "receivedAt": 1.0,
            "body": None if rc is None else {"rc": rc}}


class MockBridge:
    """Real local http.server bridge with scripted routes and request capture."""

    def __init__(self, routes=None):
        self.routes = dict(routes or {})  # (method, path) -> (status, body, delay_s)
        self.requests = []
        bridge = self

        class Handler(BaseHTTPRequestHandler):
            def _handle(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b""
                bridge.requests.append({
                    "method": self.command, "path": self.path, "time": time.monotonic(),
                    "headers": dict(self.headers.items()),
                    "json": json.loads(raw) if raw else None,
                })
                status, body, delay, *extra = bridge.routes.get(
                    (self.command, self.path), (404, {"error": "not found"}, 0))
                if delay:
                    time.sleep(delay)
                data = json.dumps(body).encode()
                self.send_response(status)
                for name, value in (extra[0] if extra else {}).items():
                    self.send_header(name, value)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                try:
                    self.wfile.write(data)
                except (BrokenPipeError, ConnectionResetError):
                    pass

            do_GET = do_POST = _handle

            def log_message(self, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def posts(self, path="/v1/notifications"):
        return [r for r in self.requests if r["method"] == "POST" and r["path"] == path]

    def wait_for_post(self, path="/v1/notifications", timeout=10.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.posts(path):
                return self.posts(path)[0]
            time.sleep(0.02)
        return None

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def notify_routes(health_body, delay=0):
    return {("GET", "/health"): (200, health_body, delay),
            ("POST", "/v1/notifications"): (202, {"ok": True, "sent": "notification"}, 0)}


def dead_url():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    return f"http://127.0.0.1:{port}"


def hook_env(home, **extra):
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": home}
    env.update(extra)
    return env


class NotifyRoutingTests(unittest.TestCase):
    def setUp(self):
        self.servers = []

    def tearDown(self):
        for server in self.servers:
            server.close()

    def bridge(self, routes):
        server = MockBridge(routes)
        self.servers.append(server)
        return server

    def test_local_8765_hit_via_data_channel_ready(self):
        local = self.bridge(notify_routes(health(data_ready=True)))
        fallback = self.bridge(notify_routes(health(data_ready=True)))
        result = rayneo_notify.route_notification(
            "Build", "green", primary_url=local.url, primary_token="tok",
            fallback_url=fallback.url, fallback_token="fb")
        self.assertEqual(result, "local")
        post = local.posts()[0]
        self.assertEqual(post["headers"]["Authorization"], "Bearer tok")
        self.assertEqual(post["json"], {"title": "Build", "body": "green", "appName": "OpenRayneo"})
        self.assertEqual(fallback.requests, [])

    def test_local_8765_hit_via_macos_rfcomm_connected(self):
        # Legacy macOS /health omits dataChannelReady and relies on bleReady && rfcommConnected.
        mac_ready = {"ok": True, "bleReady": True, "rfcommConnected": True}
        mac_ble_not_ready = {"ok": True, "bleReady": False, "rfcommConnected": True}
        local_not_ready = self.bridge(notify_routes(mac_ble_not_ready))
        self.assertFalse(rayneo_notify.health_ready(local_not_ready.url, 1.0))
        local = self.bridge(notify_routes(mac_ready))
        result = rayneo_notify.route_notification(
            "T", "B", app_id="com.x", subtitle="sub", primary_url=local.url, primary_token="tok")
        self.assertEqual(result, "local")
        self.assertEqual(local.posts()[0]["json"]["appId"], "com.x")
        self.assertEqual(local.posts()[0]["json"]["subtitle"], "sub")

    def test_local_disconnected_falls_back_to_8766_with_fallback_token(self):
        local = self.bridge(notify_routes(health(data_ready=False, rfcomm=False)))
        fallback = self.bridge(notify_routes(health(rfcomm=True)))
        result = rayneo_notify.route_notification(
            "T", "B", primary_url=local.url, primary_token="tok",
            fallback_url=fallback.url, fallback_token="fb-token")
        self.assertEqual(result, "fallback")
        self.assertEqual(local.posts(), [])
        post = fallback.posts()[0]
        self.assertEqual(post["headers"]["Authorization"], "Bearer fb-token")
        self.assertEqual(post["json"]["title"], "T")
        # Environment / token-file resolution feeds the same route.
        with tempfile.TemporaryDirectory() as home:
            cfg = Path(home, ".config/openrayneo")
            cfg.mkdir(parents=True)
            cfg.joinpath("token").write_text("file-tok\n")
            cfg.joinpath("fallback_token").write_text("file-fb\n")
            config = rayneo_notify.resolve_config(
                None, {"HOME": home, "OPENRAYNEO_FALLBACK_URL": fallback.url})
        self.assertEqual(config["primary_url"], "http://127.0.0.1:8765")
        self.assertEqual((config["primary_token"], config["fallback_token"]), ("file-tok", "file-fb"))
        self.assertEqual(config["fallback_url"], fallback.url)

    def test_both_unreachable_fail_open(self):
        started = time.monotonic()
        result = rayneo_notify.route_notification(
            "T", "B", primary_url=dead_url(), fallback_url=dead_url(), fallback_token="x")
        self.assertEqual(result, "dropped")
        self.assertLess(time.monotonic() - started, 3.0)
        with tempfile.TemporaryDirectory() as home:
            env = hook_env(home, OPENRAYNEO_PRIMARY_URL=dead_url(),
                           OPENRAYNEO_FALLBACK_URL=dead_url())
            for argv, stdin in (([ "--hook", "claude"], '{"hook_event_name":"Stop"}'),
                                (["--hook", "codex"], "not json"),
                                (["Title", "Body"], "")):
                proc = subprocess.run([sys.executable, NOTIFY_SCRIPT, *argv], input=stdin,
                                      capture_output=True, text=True, env=env, timeout=20)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertNotIn("Traceback", proc.stderr)

    def test_antigravity_stop_hook_prints_empty_object_and_detaches_post(self):
        # /health is slow (150 ms, inside the 250 ms budget) so delivery
        # provably finishes after the hook process has already exited.
        local = self.bridge(notify_routes(health(data_ready=True), delay=0.15))
        payload = {"hookEventName": "Stop", "terminationReason": "NO_TOOL_CALL",
                   "lastUserInput": "Fix the failing unit test", "error": "",
                   "workspacePaths": ["/work/OpenRayneo"], "conversationId": "c1"}
        with tempfile.TemporaryDirectory() as home:
            env = hook_env(home, OPENRAYNEO_PRIMARY_URL=local.url, OPENRAYNEO_TOKEN="ag-tok")
            started = time.monotonic()
            proc = subprocess.run([sys.executable, NOTIFY_SCRIPT, "--hook", "antigravity"],
                                  input=json.dumps(payload), capture_output=True, text=True,
                                  env=env, timeout=10)
            exited = time.monotonic()
            post = local.wait_for_post()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout, "{}")
        self.assertLess(exited - started, 2.0)
        self.assertIsNotNone(post, "detached child never delivered the notification")
        self.assertGreater(post["time"], exited)
        self.assertEqual(post["headers"]["Authorization"], "Bearer ag-tok")
        self.assertEqual(post["json"]["title"], "Antigravity \u00b7 OpenRayneo")
        self.assertEqual(post["json"]["body"], "Done: Fix the failing unit test")
        self.assertEqual(post["json"]["appName"], "Antigravity")

    def test_antigravity_hook_spawns_detached_session_without_blocking(self):
        popen = mock.Mock()
        stdout = io.StringIO()
        config = {"primary_url": "http://127.0.0.1:1", "primary_token": "t",
                  "fallback_url": "http://127.0.0.1:8766", "fallback_token": "fb"}
        code = rayneo_notify.run_hook("antigravity", config, stdin=io.StringIO("{garbage"),
                                      stdout=stdout, popen=popen)
        self.assertEqual((code, stdout.getvalue()), (0, "{}"))
        argv, kwargs = popen.call_args
        self.assertTrue(kwargs["start_new_session"])
        for stream in ("stdin", "stdout", "stderr"):
            self.assertIs(kwargs[stream], subprocess.DEVNULL)
        for secret_flag in ("--primary-token", "--fallback-token"):  # tokens stay off argv
            self.assertNotIn(secret_flag, argv[0])
        self.assertNotIn("fb", argv[0])
        self.assertEqual(kwargs["env"]["OPENRAYNEO_TOKEN"], "t")
        self.assertEqual(kwargs["env"]["OPENRAYNEO_FALLBACK_TOKEN"], "fb")
        self.assertIn("--fallback-url", argv[0])
        # User-cancelled turns are skipped but still answer {} immediately.
        popen.reset_mock()
        stdout = io.StringIO()
        rayneo_notify.run_hook("antigravity", config,
                               stdin=io.StringIO('{"terminationReason":"USER_CANCELED"}'),
                               stdout=stdout, popen=popen)
        self.assertEqual(stdout.getvalue(), "{}")
        popen.assert_not_called()

    def test_claude_and_codex_hook_stdin_payload_parsing(self):
        parse = rayneo_notify.parse_hook_payload
        stop = parse("claude", {"hook_event_name": "Stop", "cwd": "/home/u/proj",
                                "session_id": "s", "stop_hook_active": False,
                                "last_assistant_message": "All tests pass."})
        self.assertEqual(stop["title"], "Claude Code \u00b7 proj")
        self.assertEqual(stop["body"], "All tests pass.")
        note = parse("claude", {"hook_event_name": "Notification", "cwd": "/x/y",
                                "message": "Claude needs your permission to use Bash"})
        self.assertEqual(note["body"], "Claude needs your permission to use Bash")
        self.assertEqual(note["title"], "Claude Code \u00b7 y")
        self.assertIsNone(parse("claude", {"hook_event_name": "SubagentStop"}))
        codex = parse("codex", {"hook_event_name": "Stop", "cwd": "/r/app", "turn_id": "t",
                                "last_assistant_message": "x" * 500})
        self.assertEqual(codex["title"], "Codex \u00b7 app")
        self.assertEqual(len(codex["body"]), rayneo_notify.MAX_BODY_CHARS)
        legacy = parse("codex", {"type": "agent-turn-complete", "last-assistant-message": "ok"})
        self.assertEqual(legacy["body"], "ok")
        self.assertEqual(parse("codex", {})["body"], "Turn finished")
        self.assertEqual(rayneo_notify.read_hook_stdin(io.StringIO("[1,2]")), {})
        # End to end: real hook process delivering to a real local bridge.
        local = self.bridge(notify_routes(health(data_ready=True)))
        with tempfile.TemporaryDirectory() as home:
            env = hook_env(home, OPENRAYNEO_PRIMARY_URL=local.url, OPENRAYNEO_TOKEN="tok")
            for kind, data in (("claude", {"hook_event_name": "Notification", "message": "hi"}),
                               ("codex", {"hook_event_name": "Stop", "cwd": "/r/app",
                                          "last_assistant_message": "done"})):
                proc = subprocess.run([sys.executable, NOTIFY_SCRIPT, "--hook", kind],
                                      input=json.dumps(data), capture_output=True, text=True,
                                      env=env, timeout=10)
                self.assertEqual((proc.returncode, proc.stdout), (0, ""), proc.stderr)
        bodies = [(p["json"]["appName"], p["json"]["body"]) for p in local.posts()]
        self.assertEqual(bodies, [("Claude Code", "hi"), ("Codex", "done")])


class FakeClient:
    def __init__(self, snapshots=()):
        self.calls = []
        self.snapshots = list(snapshots)

    def get_native_assistant(self):
        self.calls.append(("get_native_assistant",))
        return self.snapshots.pop(0) if len(self.snapshots) > 1 else self.snapshots[0]

    def start_virtual_mic(self, duration=3600, language="en-US", sid=None):
        active_sid = sid or "sid-1"
        self.calls.append(("start_virtual_mic", language, active_sid))
        return virtual_mic(True, active_sid)

    def stop_virtual_mic(self, sid=None):
        self.calls.append(("stop_virtual_mic", sid))
        return virtual_mic(False)

    def start_native_assistant(self, wake_id, duration=60):
        self.calls.append(("start_native_assistant", wake_id, duration))
        return native(active=True, capturing=True, wake_id=wake_id)

    def stop_native_assistant(self, wake_id=None):
        self.calls.append(("stop_native_assistant", wake_id))
        return native()


class FakeRecorder:
    def __init__(self):
        self.started = threading.Event()
        self.stopped_by_event = []

    def record(self, stop_event):
        self.started.set()
        self.stopped_by_event.append(stop_event.wait(5))
        self.started.clear()
        return b"\x10\x00" * 16000


class FakeTranscriber:
    def __init__(self, text="hello world"):
        self.text, self.inputs = text, []

    def transcribe(self, pcm):
        self.inputs.append(len(pcm))
        return self.text


def make_dictator(client, terminal=False):
    pasted = []
    dictator = rayneo_dictate.Dictator(
        client, FakeRecorder(), FakeTranscriber(),
        paster=lambda text, term: pasted.append((text, term)),
        terminal_detector=lambda: terminal)
    return dictator, pasted


class DictateTests(unittest.TestCase):
    def test_crown_250ms_poller_sequence_wake_and_exit(self):
        old = event(3, "wake", "w1", rc=1)
        wake = event(4, "wake", "w2", rc=1)
        snapshots = [
            native(3, [old], active=True, wake_id="w1", rc=1),        # baseline: no replay
            native(3, [old], active=True, wake_id="w1", rc=1),        # unchanged sequence
            native(4, [old, wake], active=True, wake_id="w2", rc=1),  # new wake -> start
            native(4, [old, wake], active=True, capturing=True, wake_id="w2", rc=1),
            native(5, [wake, event(5, "exit", "w2")]),                # exit -> stop
            native(6, [event(6, "wake", "w3", rc=9)], active=True, wake_id="w3", rc=9),
            native(7, [event(7, "wake", "w4", rc=2)], active=True, capturing=True,
                   wake_id="w4", rc=2),
        ]
        client = FakeClient(snapshots)
        dictator, pasted = make_dictator(client, terminal=True)
        wakes, exits = [], []

        def on_wake(evt):
            wakes.append(evt["wakeID"])
            dictator.start_crown(evt)

        def on_exit(evt):
            exits.append(evt["wakeID"])
            dictator.on_crown_exit(evt)

        poller = rayneo_dictate.CrownPoller(client, on_wake, on_exit)
        self.assertEqual(rayneo_dictate.POLL_INTERVAL_S, 0.25)
        poller.poll_once()
        poller.poll_once()
        self.assertEqual((wakes, exits), ([], []))
        poller.poll_once()
        self.assertEqual(wakes, ["w2"])
        self.assertTrue(dictator.recorder.started.wait(2))
        self.assertIn(("start_native_assistant", "w2", 60), client.calls)
        poller.poll_once()
        poller.poll_once()
        self.assertEqual(exits, ["w2"])
        dictator.wait(5)
        self.assertFalse(dictator.busy)
        self.assertIn(("stop_native_assistant", "w2"), client.calls)
        self.assertEqual(pasted, [("hello world", True)])
        poller.poll_once()
        poller.poll_once()
        self.assertEqual(wakes, ["w2"])  # rc out of range / already capturing ignored
        self.assertEqual(poller.last_sequence, 7)

    def test_hotkey_ptt_start_stop_toggle_lifecycle(self):
        client = FakeClient()
        dictator, pasted = make_dictator(client)
        self.assertEqual(dictator.toggle_ptt(), "started")
        self.assertTrue(dictator.recorder.started.wait(2))
        self.assertTrue(dictator.busy)
        self.assertEqual(len(client.calls), 1)
        self.assertEqual(client.calls[0][:2], ("start_virtual_mic", "en-US"))
        started_sid = client.calls[0][2]
        self.assertTrue(started_sid)
        self.assertFalse(dictator.start_ptt())  # second session refused while busy
        self.assertEqual(dictator.toggle_ptt(), "stopping")
        dictator.wait(5)
        self.assertFalse(dictator.busy)
        self.assertEqual(client.calls[-1], ("stop_virtual_mic", started_sid))
        self.assertEqual(dictator.recorder.stopped_by_event, [True])
        self.assertEqual(pasted, [("hello world", False)])
        # Same lifecycle through the daemon control socket used by --toggle-ptt.
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "ctl.sock")
            ready, stop = threading.Event(), threading.Event()
            server = threading.Thread(target=rayneo_dictate.serve_control,
                                      args=(dictator, path, ready, stop), daemon=True)
            server.start()
            self.assertTrue(ready.wait(2))
            self.assertEqual(rayneo_dictate.send_control("toggle", path), "started")
            self.assertTrue(dictator.recorder.started.wait(2))
            self.assertEqual(rayneo_dictate.send_control("status", path), "busy")
            self.assertEqual(rayneo_dictate.send_control("toggle", path), "stopping")
            dictator.wait(5)
            self.assertEqual(rayneo_dictate.send_control("status", path), "idle")
            stop.set()
            server.join(2)
        self.assertEqual(len(pasted), 2)
        self.assertEqual([c[0] for c in client.calls].count("stop_virtual_mic"), 2)

    def test_terminal_vs_standard_wayland_paste_keystrokes(self):
        issued = []
        runner = lambda cmd, input=None: issued.append((cmd, input))  # noqa: E731
        cmds = rayneo_dictate.paste_text("héllo", is_terminal=True, runner=runner)
        self.assertEqual(cmds[0][0], "wl-copy")
        self.assertEqual(issued[0][1], "héllo".encode("utf-8"))
        self.assertEqual(cmds[1], ["ydotool", "key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"])
        cmds = rayneo_dictate.paste_text("x", is_terminal=False, runner=runner)
        self.assertEqual(cmds[1], ["ydotool", "key", "29:1", "47:1", "47:0", "29:0"])
        self.assertEqual(rayneo_dictate.paste_text("", runner=runner), [])
        self.assertEqual(len(issued), 4)

        def window_list(wm_class):
            data = [{"wm_class": "firefox", "focus": False}, {"wm_class": wm_class, "focus": True}]
            return lambda cmd, input=None: "('%s',)" % json.dumps(data)

        detect = rayneo_dictate.focused_window_is_terminal
        self.assertTrue(detect(window_list("org.gnome.Ptyxis"), env={}))
        self.assertTrue(detect(window_list("gnome-terminal-server"), env={}))
        self.assertFalse(detect(window_list("Code"), env={}))
        self.assertTrue(detect(window_list("Code"), env={"RAYNEO_PASTE_MODE": "terminal"}))

        def broken(cmd, input=None):
            raise subprocess.CalledProcessError(1, cmd)

        self.assertFalse(detect(broken, env={}))

    def test_recorder_stops_on_silence_after_speech(self):
        recorder = rayneo_dictate.PipeWireRecorder(silence_s=0.3, backend="pw-record")
        self.assertIn("openrayneo.channel1", recorder.command())
        self.assertIn("--raw", recorder.command())
        self.assertIn("--device=openrayneo.channel1",
                      rayneo_dictate.PipeWireRecorder(backend="parecord").command())
        loud, quiet = b"\x00\x40" * 1600, b"\x00\x00" * 1600
        chunks = [quiet, quiet, loud, loud, quiet, quiet, quiet, quiet, loud, loud]
        reads = []

        def read(n):
            reads.append(n)
            return chunks.pop(0) if chunks else b""

        pcm = recorder.record_stream(read, threading.Event())
        self.assertEqual(len(pcm), 7 * 3200)  # 2 leading silence + 2 speech + 3 trailing
        self.assertEqual(len(chunks), 3)
        stopped = threading.Event()
        stopped.set()
        self.assertEqual(recorder.record_stream(read, stopped), b"")

    def test_json_schema_compatibility_with_frozen_http_contract(self):
        mic_on, mic_off = virtual_mic(True, "sid-1"), virtual_mic(False)
        capturing = native(4, [event(4, "wake", "w1", rc=1)], active=True, capturing=True,
                           wake_id="w1", rc=1)
        server = MockBridge({
            ("GET", "/health"): (200, health(data_ready=True), 0),
            ("POST", "/v1/notifications"): (202, {"ok": True, "sent": "notification"}, 0),
            ("POST", "/v1/virtual-mic/start"): (200, mic_on, 0),
            ("POST", "/v1/virtual-mic/stop"): (200, mic_off, 0),
            ("GET", "/v1/assistant/native"): (200, native(), 0),
            ("POST", "/v1/assistant/native/start"): (200, capturing, 0),
            ("POST", "/v1/assistant/native/stop"): (409, {"error": "wakeID mismatch"}, 0),
        })
        try:
            self.assertEqual(rayneo_notify.route_notification(
                "T", "B", app_id="a", subtitle=None, primary_url=server.url,
                primary_token="tok"), "local")
            client = rayneo_dictate.BridgeClient(server.url, "tok", timeout_s=2)
            self.assertEqual(set(client.health()), HEALTH_KEYS)
            started_vm = client.start_virtual_mic(sid="sid-schema")
            self.assertEqual(set(started_vm), VIRTUAL_MIC_KEYS)
            self.assertEqual(set(client.stop_virtual_mic("sid-schema")), VIRTUAL_MIC_KEYS)
            self.assertEqual(set(client.stop_virtual_mic()), VIRTUAL_MIC_KEYS)
            self.assertEqual(set(client.get_native_assistant()), NATIVE_KEYS)
            self.assertEqual(client.start_native_assistant("w1")["captureID"], "w1")
            with self.assertRaises(rayneo_dictate.BridgeHTTPError) as ctx:
                client.stop_native_assistant("w9")
            self.assertEqual((ctx.exception.status, ctx.exception.payload),
                             (409, {"error": "wakeID mismatch"}))
            server.routes[("POST", "/v1/assistant/native/stop")] = (200, native(), 0)
            self.assertFalse(client.stop_native_assistant()["capturing"])
        finally:
            server.close()
        bodies = {}
        port = server.url.rsplit(":", 1)[1]
        for req in server.requests:
            self.assertIn(req["headers"]["Host"], (f"127.0.0.1:{port}", f"localhost:{port}"))
            if req["path"].startswith("/v1/"):
                self.assertEqual(req["headers"]["Authorization"], "Bearer tok")
            if req["method"] == "POST":
                self.assertIsInstance(req["json"], dict)
                bodies.setdefault(req["path"], []).append(req["json"])
        notif = bodies["/v1/notifications"][0]
        self.assertLessEqual(set(notif), NOTIFICATION_KEYS)
        self.assertTrue(isinstance(notif["title"], str) and isinstance(notif["body"], str))
        start = bodies["/v1/virtual-mic/start"][0]
        self.assertEqual(start, {"duration": 3600, "language": "en-US", "sid": "sid-schema"})
        self.assertTrue(10 <= start["duration"] <= 21600)
        self.assertEqual(bodies["/v1/virtual-mic/stop"], [{"sid": "sid-schema"}, {}])
        self.assertEqual(bodies["/v1/assistant/native/start"], [{"wakeID": "w1", "duration": 60}])
        self.assertEqual(bodies["/v1/assistant/native/stop"], [{"wakeID": "w9"}, {}])

    def test_hook_snippets_valid_and_scripts_stdlib_only(self):
        hooks = {p.name: json.loads(p.read_text()) for p in (GLUE_DIR / "hooks").glob("*.json")}
        self.assertEqual(set(hooks), {"antigravity-hooks.json", "claude-settings.json",
                                      "codex-hooks.json"})
        ag = hooks["antigravity-hooks.json"]["openrayneo-hud"]["Stop"][0]
        self.assertIn("--hook antigravity", ag["command"])
        claude = hooks["claude-settings.json"]["hooks"]
        self.assertEqual(set(claude), {"Stop", "Notification"})
        self.assertIn("--hook claude", claude["Notification"][0]["hooks"][0]["command"])
        self.assertIn("--hook codex",
                      hooks["codex-hooks.json"]["hooks"]["Stop"][0]["hooks"][0]["command"])
        probe = ("import sys; sys.path.insert(0, %r); import rayneo_notify, rayneo_dictate; "
                 "bad = {'faster_whisper', 'numpy'} & set(sys.modules); "
                 "sys.exit(1 if bad else 0)" % str(GLUE_DIR))
        proc = subprocess.run([sys.executable, "-c", probe], capture_output=True, text=True,
                              timeout=20)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        for script, needle in (("rayneo_notify.py", "ssh -N -R 8766:127.0.0.1:8765"),
                               ("rayneo_dictate.py", "80-uinput.rules")):
            proc = subprocess.run([sys.executable, str(GLUE_DIR / script), "--help"],
                                  capture_output=True, text=True, timeout=20)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn(needle, proc.stdout)
        self.assertIn("systemctl --user enable --now ydotool", rayneo_dictate.__doc__)


if __name__ == "__main__":
    unittest.main()
