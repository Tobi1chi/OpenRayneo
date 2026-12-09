"""Hermetic regression tests for desktop-glue credential, transport, and IPC hardening."""

from __future__ import annotations

import http.client
import inspect
import io
import os
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_desktop_glue import (  # noqa: E402
    GLUE_DIR, NOTIFY_SCRIPT, FakeClient, MockBridge, event, health, hook_env, make_dictator,
    native, notify_routes, virtual_mic,
)
import rayneo_dictate  # noqa: E402
import rayneo_notify  # noqa: E402


class TruncatingServer:
    """Answers every request with a Content-Length larger than the body it sends."""

    def __init__(self):
        self.hits = 0
        server_self = self

        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                length = 0
                while True:
                    line = self.rfile.readline()
                    if line in (b"\r\n", b"\n", b""):
                        break
                    if line.lower().startswith(b"content-length:"):
                        length = int(line.split(b":", 1)[1])
                if length:
                    self.rfile.read(length)
                server_self.hits += 1
                self.wfile.write(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                                 b"Content-Length: 100\r\nConnection: close\r\n\r\n{\"ok\"")
                self.wfile.flush()

        socketserver.ThreadingTCPServer.allow_reuse_address = True
        self.server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class GlueHardeningBase(unittest.TestCase):
    def setUp(self):
        self.servers = []

    def tearDown(self):
        for server in self.servers:
            server.close()

    def bridge(self, routes):
        server = MockBridge(routes)
        self.servers.append(server)
        return server


class NotifyHardeningTests(GlueHardeningBase):
    def test_fallback_requires_both_url_and_token(self):
        local = self.bridge(notify_routes(health(data_ready=False)))
        fallback = self.bridge(notify_routes(health(rfcomm=True)))
        for token in (None, "", "   "):
            self.assertEqual(rayneo_notify.route_notification(
                "T", "secret prompt", primary_url=local.url, fallback_url=fallback.url,
                fallback_token=token), "dropped")
        self.assertEqual(fallback.requests, [])
        self.assertEqual(rayneo_notify.route_notification(
            "T", "B", primary_url=local.url, fallback_url=fallback.url, fallback_token="fb"),
            "fallback")
        self.assertEqual(len(fallback.posts()), 1)
        # Shipped hooks never point unconfigured users at the 8766 tunnel port.
        for path in (GLUE_DIR / "hooks").glob("*.json"):
            text = path.read_text()
            self.assertNotIn("8766", text, path.name)
            self.assertNotIn("OPENRAYNEO_FALLBACK_URL", text, path.name)
        self.assertIn("~/.config/openrayneo/fallback_token", rayneo_notify.__doc__)
        self.assertIn("~/.config/openrayneo/fallback_token", rayneo_notify.HELP_EPILOG)
        # A hook with a fallback URL but no token anywhere sends nothing there.
        fallback.requests.clear()
        with tempfile.TemporaryDirectory() as home:
            env = hook_env(home, OPENRAYNEO_PRIMARY_URL=local.url,
                           OPENRAYNEO_FALLBACK_URL=fallback.url)
            proc = subprocess.run([sys.executable, NOTIFY_SCRIPT, "--hook", "claude"],
                                  input='{"hook_event_name":"Stop"}', capture_output=True,
                                  text=True, env=env, timeout=20)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(fallback.requests, [])

    def test_http_proxy_environment_is_ignored(self):
        proxy = self.bridge(notify_routes(health(data_ready=True)))
        local = self.bridge({**notify_routes(health(data_ready=True)),
                             ("GET", "/v1/assistant/native"): (200, native(), 0)})
        overrides = {"http_proxy": proxy.url, "HTTP_PROXY": proxy.url}
        with mock.patch.dict(os.environ, overrides):
            for key in ("no_proxy", "NO_PROXY"):
                os.environ.pop(key, None)
            # Sanity: the default urllib opener would route loopback via the proxy.
            self.assertEqual(urllib.request.getproxies().get("http"), proxy.url)
            self.assertFalse(urllib.request.proxy_bypass("127.0.0.1"))
            self.assertEqual(rayneo_notify.route_notification(
                "T", "B", primary_url=local.url, primary_token="tok"), "local")
            client = rayneo_dictate.BridgeClient(local.url, "tok", timeout_s=2)
            self.assertEqual(client.get_native_assistant()["sequence"], 0)
        self.assertEqual(proxy.requests, [])
        self.assertEqual(len(local.posts()), 1)
        self.assertTrue(all(r["headers"].get("Authorization") == "Bearer tok"
                            for r in local.requests if r["path"] != "/health"))

    def test_redirects_are_refused_without_leaking_bearer(self):
        other = self.bridge(notify_routes(health(data_ready=True)))
        redirector = self.bridge({
            ("GET", "/health"): (302, {}, 0, {"Location": other.url + "/health"}),
            ("POST", "/v1/notifications"): (307, {}, 0, {"Location": other.url + "/v1/notifications"}),
            ("POST", "/v1/virtual-mic/stop"): (307, {}, 0, {"Location": other.url + "/x"}),
        })
        self.assertFalse(rayneo_notify.health_ready(redirector.url, 1.0))
        self.assertFalse(rayneo_notify.post_notification(redirector.url, "tok", {"title": "T"}, 1.0))
        client = rayneo_dictate.BridgeClient(redirector.url, "tok", timeout_s=2)
        with self.assertRaises(rayneo_dictate.BridgeHTTPError) as ctx:
            client.stop_virtual_mic()
        self.assertEqual(ctx.exception.status, 307)
        self.assertEqual(other.requests, [])
        self.assertEqual(len(redirector.requests), 3)

    def test_xdg_config_home_token_lookup(self):
        with tempfile.TemporaryDirectory() as xdg, tempfile.TemporaryDirectory() as home:
            cfg = Path(xdg, "openrayneo")
            cfg.mkdir()
            cfg.joinpath("token").write_text("xdg-tok\n")
            cfg.joinpath("fallback_token").write_text("xdg-fb\n")
            Path(home, ".config/openrayneo").mkdir(parents=True)
            Path(home, ".config/openrayneo/token").write_text("home-tok\n")
            for module in (rayneo_notify, rayneo_dictate):
                self.assertEqual(module.config_dir({"XDG_CONFIG_HOME": xdg, "HOME": home}), cfg)
                self.assertEqual(module.config_dir({"XDG_CONFIG_HOME": "", "HOME": home}),
                                 Path(home, ".config/openrayneo"))
                self.assertEqual(module.config_dir({"HOME": home}), Path(home, ".config/openrayneo"))
            config = rayneo_notify.resolve_config(None, {"XDG_CONFIG_HOME": xdg, "HOME": home})
            self.assertEqual((config["primary_token"], config["fallback_token"]),
                             ("xdg-tok", "xdg-fb"))
            self.assertEqual(rayneo_dictate._read_token({"XDG_CONFIG_HOME": xdg, "HOME": home}),
                             "xdg-tok")
            self.assertEqual(rayneo_dictate._read_token({"HOME": home}), "home-tok")
            self.assertEqual(rayneo_dictate._read_token(
                {"XDG_CONFIG_HOME": xdg, "OPENRAYNEO_TOKEN": "env-tok"}), "env-tok")

    def test_truncated_response_fails_open(self):
        trunc = TruncatingServer()
        self.servers.append(trunc)
        with self.assertRaises(http.client.IncompleteRead):  # the failure being guarded
            urllib.request.urlopen(trunc.url + "/health", timeout=2).read()
        self.assertFalse(rayneo_notify.health_ready(trunc.url, 1.0))
        self.assertEqual(rayneo_notify.route_notification(
            "T", "B", primary_url=trunc.url, fallback_url=trunc.url, fallback_token="fb"),
            "dropped")
        with tempfile.TemporaryDirectory() as home:
            env = hook_env(home, OPENRAYNEO_PRIMARY_URL=trunc.url,
                           OPENRAYNEO_FALLBACK_URL=trunc.url, OPENRAYNEO_FALLBACK_TOKEN="fb")
            proc = subprocess.run([sys.executable, NOTIFY_SCRIPT, "--hook", "codex"],
                                  input="{}", capture_output=True, text=True, env=env, timeout=20)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertNotIn("Traceback", proc.stderr)
        self.assertGreaterEqual(trunc.hits, 5)

    def test_non_loopback_urls_are_rejected_without_network_io(self):
        bad_urls = (
            "http://example.com:8765",
            "https://127.0.0.1:8765",
            "http://192.168.1.50:8765",
            "http://127.0.0.1@example.com:8765",
            "http://127.0.0.1",
            "http://127.0.0.1:8765/prefix",
            "http://127.0.0.1:8765?x=1",
            "http://127.0.0.1:8765#frag",
            "http://127.0.0.1:99999",
            "file:///etc/passwd",
            "http://127.0.0.1:8765 ",
        )
        for bad in bad_urls:
            with self.assertRaises(ValueError, msg=bad):
                rayneo_notify.validate_loopback_base_url(bad)
            with self.assertRaises(ValueError, msg=bad):
                rayneo_dictate.validate_loopback_base_url(bad)
            with self.assertRaises(ValueError, msg=bad):
                rayneo_dictate.BridgeClient(bad, "secret-token")

        # Valid loopback targets (including local SSH tunnel ports and IPv6 ::1) pass.
        self.assertEqual(rayneo_notify.validate_loopback_base_url("http://127.0.0.1:8765/"),
                         "http://127.0.0.1:8765")
        self.assertEqual(rayneo_notify.validate_loopback_base_url("http://localhost:8766"),
                         "http://localhost:8766")
        self.assertEqual(rayneo_notify.validate_loopback_base_url("http://[::1]:8766"),
                         "http://[::1]:8766")

        # Rejected URLs never reach urllib opener (no bearer token or body leaves loopback).
        with mock.patch.object(rayneo_notify._OPENER, "open",
                               side_effect=AssertionError("must not open non-loopback URL")):
            self.assertFalse(rayneo_notify.health_ready("http://192.168.1.50:8765", 1.0))
            self.assertFalse(rayneo_notify.post_notification(
                "http://evil.example:8765", "secret-tok", {"title": "T", "body": "secret"}, 1.0))
            self.assertEqual(
                rayneo_notify.route_notification(
                    "T", "secret",
                    primary_url="http://evil.example:8765", primary_token="p-tok",
                    fallback_url="https://127.0.0.1:8766", fallback_token="fb-tok",
                ),
                "dropped",
            )
        # Mutating BridgeClient.base_url after init is also blocked before network I/O.
        client = rayneo_dictate.BridgeClient("http://127.0.0.1:8765", "secret-tok")
        client.base_url = "http://evil.example:8765"
        with mock.patch.object(rayneo_dictate._OPENER, "open",
                               side_effect=AssertionError("must not open non-loopback URL")):
            with self.assertRaises(ValueError):
                client.get_native_assistant()


class RaisingClient(FakeClient):
    def __init__(self, stop, failures):
        super().__init__([native()])
        self.stop, self.failures = stop, failures

    def get_native_assistant(self):
        self.calls.append(("get_native_assistant",))
        if len(self.calls) > self.failures:
            self.stop.set()
        raise http.client.IncompleteRead(b"{\"seq")


class DictateHardeningTests(GlueHardeningBase):
    def test_start_timeout_releases_late_accepted_session(self):
        default = inspect.signature(rayneo_dictate.BridgeClient).parameters["timeout_s"].default
        self.assertGreaterEqual(default, 8.0)
        self.assertEqual(rayneo_dictate.BridgeClient().timeout_s, default)
        bridge = self.bridge({
            ("POST", "/v1/virtual-mic/start"): (200, virtual_mic(True, "sid"), 1.0),
            ("POST", "/v1/virtual-mic/stop"): (200, virtual_mic(False), 0),
            ("POST", "/v1/assistant/native/start"): (200, native(active=True), 1.0),
            ("POST", "/v1/assistant/native/stop"): (200, native(), 0),
        })
        client = rayneo_dictate.BridgeClient(bridge.url, "tok", timeout_s=0.3)
        with self.assertRaises(OSError) as ctx:
            client.start_virtual_mic(sid="ptt-sid-timeout")
        self.assertTrue(rayneo_dictate.is_timeout(ctx.exception))
        start_req = bridge.wait_for_post("/v1/virtual-mic/start", timeout=2)
        self.assertEqual(start_req["json"]["sid"], "ptt-sid-timeout")
        stop_req = bridge.wait_for_post("/v1/virtual-mic/stop", timeout=2)
        self.assertIsNotNone(stop_req)
        self.assertEqual(stop_req["json"], {"sid": "ptt-sid-timeout"})
        with self.assertRaises(OSError):
            client.start_native_assistant("w1")
        stop = bridge.wait_for_post("/v1/assistant/native/stop", timeout=2)
        self.assertEqual(stop["json"], {"wakeID": "w1"})
        # Non-timeout failures do not trigger a release.
        bridge.routes[("POST", "/v1/virtual-mic/start")] = (409, {"error": "busy"}, 0)
        before = len(bridge.posts("/v1/virtual-mic/stop"))
        with self.assertRaises(rayneo_dictate.BridgeHTTPError):
            client.start_virtual_mic()
        self.assertEqual(len(bridge.posts("/v1/virtual-mic/stop")), before)
        # Wrapped URLError(TimeoutError) via Dictator.start_ptt sends a sid-scoped stop (never global).
        fake = FakeClient()
        fake.start_virtual_mic = mock.Mock(
            side_effect=rayneo_dictate.urllib.error.URLError(TimeoutError("late accept")))
        dictator, _ = make_dictator(fake)
        with self.assertRaises(rayneo_dictate.urllib.error.URLError):
            dictator.start_ptt()
        sent_sid = fake.start_virtual_mic.call_args.kwargs["sid"]
        self.assertTrue(isinstance(sent_sid, str) and sent_sid)
        self.assertEqual(fake.calls, [("stop_virtual_mic", sent_sid)])
        # If ownership is unknown (_end_session with None), Dictator refuses to issue a blind global stop.
        fake.calls.clear()
        dictator._end_session("ptt", None)
        self.assertEqual(fake.calls, [])

    def test_busy_wake_is_retried_and_next_round_starts(self):
        wake = event(2, "wake", "w2", rc=1)
        next_round = {"sequence": 3, "kind": "next_round", "wakeID": "w3", "receivedAt": 1.0,
                      "body": {"sid": "s1"}}
        snapshots = [native(1, [], active=True, wake_id="w1", rc=1),
                     native(2, [wake], active=True, wake_id="w2", rc=1),
                     native(2, [wake], active=True, wake_id="w2", rc=1),
                     native(3, [wake, next_round], active=True, wake_id="w3", rc=1),
                     native(4, [event(4, "exit", "w3")])]
        replies, seen, exits = [False, True, None], [], []

        def on_wake(evt):
            seen.append(evt["wakeID"])
            return replies.pop(0)

        poller = rayneo_dictate.CrownPoller(FakeClient(snapshots), on_wake, exits.append)
        poller.poll_once()
        poller.poll_once()
        self.assertEqual((seen, poller.last_sequence), (["w2"], 1))  # busy: not consumed
        poller.poll_once()
        self.assertEqual((seen, poller.last_sequence), (["w2", "w2"], 2))
        poller.poll_once()
        self.assertEqual((seen, poller.last_sequence), (["w2", "w2", "w3"], 3))
        poller.poll_once()
        self.assertEqual(([e["wakeID"] for e in exits], poller.last_sequence), (["w3"], 4))

    def test_daemon_retries_round_that_arrives_while_busy(self):
        wake = event(2, "wake", "w2", rc=1)
        next_round = {"sequence": 3, "kind": "next_round", "wakeID": "w3", "receivedAt": 1.0,
                      "body": None}
        client = FakeClient([native(1, [], wake_id=None),
                             native(2, [wake], active=True, wake_id="w2", rc=1),
                             native(3, [wake, next_round], active=True, wake_id="w3", rc=1)])
        dictator, pasted = make_dictator(client)
        stop = threading.Event()
        with tempfile.TemporaryDirectory() as tmp:
            daemon = threading.Thread(target=rayneo_dictate.run_daemon, daemon=True,
                                      args=(dictator, client, os.path.join(tmp, "c.sock"), stop,
                                            0.05))
            daemon.start()
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and ("start_native_assistant", "w3", 60) \
                    not in client.calls:
                time.sleep(0.02)
            stop.set()
            dictator.stop()
            daemon.join(2)
        starts = [c for c in client.calls if c[0] == "start_native_assistant"]
        self.assertEqual(starts, [("start_native_assistant", "w2", 60),
                                  ("start_native_assistant", "w3", 60)])
        self.assertIn(("stop_native_assistant", "w2"), client.calls)
        self.assertFalse(daemon.is_alive())
        self.assertGreaterEqual(len(pasted), 1)

    def test_silent_recorder_pipe_is_interruptible_and_reaped(self):
        procs = []

        def popen(cmd, **kwargs):
            proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"], **kwargs)
            procs.append(proc)
            return proc

        recorder = rayneo_dictate.PipeWireRecorder(backend="pw-record", popen=popen)
        stop_event = threading.Event()
        threading.Timer(0.3, stop_event.set).start()
        started = time.monotonic()
        self.assertEqual(recorder.record(stop_event), b"")
        self.assertLess(time.monotonic() - started, 2.5)
        recorder = rayneo_dictate.PipeWireRecorder(backend="pw-record", popen=popen, max_s=0.3)
        started = time.monotonic()
        self.assertEqual(recorder.record(threading.Event()), b"")
        self.assertLess(time.monotonic() - started, 2.5)
        self.assertTrue(all(p.returncode is not None for p in procs))  # reaped, no zombies
        # A child that ignores SIGTERM is killed and then waited for.
        proc = mock.Mock()
        proc.wait.side_effect = [subprocess.TimeoutExpired("pw-record", 2), 0]
        rayneo_dictate.stop_process(proc)
        proc.kill.assert_called_once()
        self.assertEqual(proc.wait.call_count, 2)
        # Test doubles without a file descriptor keep working.
        self.assertEqual(rayneo_dictate.pipe_reader(io.BytesIO(b"ab"))(2), b"ab")

    def test_control_socket_survives_stalled_and_vanished_clients(self):
        dictator, _ = make_dictator(FakeClient())
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "ctl.sock")
            ready, stop = threading.Event(), threading.Event()
            server = threading.Thread(target=rayneo_dictate.serve_control,
                                      args=(dictator, path, ready, stop), daemon=True)
            server.start()
            self.assertTrue(ready.wait(2))
            self.assertEqual(rayneo_dictate.CONTROL_CLIENT_TIMEOUT_S, 1.0)
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stalled:
                stalled.connect(path)  # never sends a command
                time.sleep(0.1)
                started = time.monotonic()
                self.assertEqual(rayneo_dictate.send_control("status", path), "idle")
                self.assertLess(time.monotonic() - started, 3.0)
            handled = threading.Event()

            def huge_reply(_dictator, _command):
                handled.set()
                time.sleep(0.1)  # let the client vanish before the reply
                return "x" * (1 << 22)

            with mock.patch.object(rayneo_dictate, "_handle_control_command", huge_reply):
                gone = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                gone.connect(path)
                gone.sendall(b"status")
                gone.close()
                self.assertTrue(handled.wait(2))
                time.sleep(0.3)
            self.assertTrue(server.is_alive())
            self.assertTrue(os.path.exists(path))
            self.assertEqual(rayneo_dictate.send_control("status", path), "idle")
            stop.set()
            server.join(2)

    def test_daemon_crown_loop_survives_incomplete_read(self):
        stop = threading.Event()
        client = RaisingClient(stop, failures=3)
        dictator, _ = make_dictator(client)
        with tempfile.TemporaryDirectory() as tmp:
            rayneo_dictate.run_daemon(dictator, client, os.path.join(tmp, "c.sock"), stop, 0.01)
        self.assertGreater(len(client.calls), 3)
        self.assertTrue(issubclass(http.client.IncompleteRead, rayneo_dictate.BRIDGE_ERRORS))
        trunc = TruncatingServer()
        self.servers.append(trunc)
        with self.assertRaises(rayneo_dictate.BRIDGE_ERRORS):  # real wire truncation
            rayneo_dictate.BridgeClient(trunc.url, timeout_s=2).get_native_assistant()

    def test_daemon_retries_crown_wake_after_transient_503(self):
        stop = threading.Event()
        w = {"sequence": 1, "kind": "wake", "wakeID": "w503", "body": {"rc": 1}}

        class FlakyStartClient(FakeClient):
            def __init__(self):
                super().__init__()
                self.polls = 0
                self.attempts = 0

            def get_native_assistant(self):
                self.polls += 1
                if self.polls == 1:
                    return {"sequence": 0, "active": False, "capturing": False, "wakeID": None, "wake": {}, "events": []}
                return {"sequence": 1, "active": True, "capturing": False, "wakeID": "w503", "wake": {"rc": 1}, "events": [w]}

            def start_native_assistant(self, wake_id, duration=60):
                self.attempts += 1
                if self.attempts == 1:
                    raise rayneo_dictate.BridgeHTTPError(503, {"error": "pipewire restarting"})
                stop.set()
                return super().start_native_assistant(wake_id, duration)

        client = FlakyStartClient()
        dictator, _ = make_dictator(client)
        with tempfile.TemporaryDirectory() as tmp:
            rayneo_dictate.run_daemon(dictator, client, os.path.join(tmp, "c.sock"), stop, 0.01)
        dictator.wait(2)
        self.assertEqual(client.attempts, 2)
        self.assertEqual(
            [c[1] for c in client.calls if c[0] == "start_native_assistant"],
            ["w503"],
        )


if __name__ == "__main__":
    unittest.main()
