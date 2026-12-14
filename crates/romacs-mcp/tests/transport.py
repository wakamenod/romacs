"""Real OS pipes/sockets; fixture peer is transport-only, not MCP proof.
Run: python3 transport.py /absolute/path/to/romacs-mcp
(cargo test -p romacs-mcp runs it, against that build, from transport.rs.)
"""
import concurrent.futures
import errno
import io
import json
import os
import pathlib
import select
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

BINARY = pathlib.Path(os.environ["ROMACS_MCP_TEST_BINARY"]).resolve() if os.environ.get("ROMACS_MCP_TEST_BINARY") else None
BUDGET = 300
MODERN = {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}}}


class Lines:
    """One end of a line-framed stream, read a message at a time; SEEN keeps
    every message read, RAW its line's bytes, the LF aside."""

    def __init__(self, read, write=None):
        self.read, self.write, self.buffer, self.seen, self.raw = read, write, b"", [], []

    def next(self, seconds):
        deadline = time.monotonic() + seconds
        while b"\n" not in self.buffer:
            left = deadline - time.monotonic()
            if left <= 0:
                return None
            part = self.read(left)
            if part == b"":
                return None
            self.buffer += part or b""
        line, self.buffer = self.buffer.split(b"\n", 1)
        self.raw.append(line)
        self.seen.append(json.loads(line))
        return self.seen[-1]

    def wait(self, method=None, id=None, seconds=5):
        deadline = time.monotonic() + seconds
        while (message := self.next(deadline - time.monotonic())) is not None:
            if (method is None or message.get("method") == method) and (id is None or message.get("id") == id):
                return message
        raise AssertionError(f"no {method or ''} {id if id is not None else ''}")

    def quiet(self, method, seconds=.5):
        """Nothing of METHOD comes within SECONDS."""
        deadline = time.monotonic() + seconds
        while (message := self.next(deadline - time.monotonic())) is not None:
            assert message.get("method") != method, message

    def send(self, message):
        self.write(json.dumps(message).encode() + b"\n")


def half_close(peer):
    """End PEER's writing.  The relay may have closed its end first, which
    macOS answers with ENOTCONN and Linux does not."""
    try:
        peer.shutdown(socket.SHUT_WR)
    except OSError as e:
        if e.errno != errno.ENOTCONN:
            raise


def editor_end(peer):
    """The fixture editor's end of a relay's connection."""
    peer.setblocking(True)

    def read(left):
        ready, _, _ = select.select([peer], [], [], min(left, .1))
        return peer.recv(1 << 16) if ready else None
    return Lines(read, peer.sendall)


def harness_end(child):
    """The harness's end of a relay: its stdin and stdout."""
    def read(left):
        ready, _, _ = select.select([child.stdout], [], [], min(left, .1))
        return os.read(child.stdout.fileno(), 1 << 16) if ready else None

    def write(data):
        child.stdin.write(data)
        child.stdin.flush()
    return Lines(read, write)




class Transport(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mcp-relay-", dir=os.environ["TMPDIR"])
        self.root = pathlib.Path(self.tmp.name)
        self.path = str(self.root / "peer")
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(self.path)
        self.listener.listen(4)
        self.listener.settimeout(3)
        self.children = []
        self.sockets = []
        self.threads = []
        self.errors = []

    def tearDown(self):
        for p in self.children:
            if p.poll() is None:
                p.kill()
            p.wait(timeout=3)
            for f in [p.stdin, p.stdout, p.stderr]:
                if f and not f.closed:
                    f.close()
        # The relay has exited. Let its peers finish reading EOF before closing them.
        for t in self.threads:
            t.join(3)
        for s in self.sockets:
            s.close()
        self.listener.close()
        for t in self.threads:
            self.assertFalse(t.is_alive(), "fixture worker leaked")
        self.tmp.cleanup()
        if self.errors:
            raise self.errors[0]

    def launch(self, path=None, **kwargs):
        p = subprocess.Popen([str(BINARY), "--socket", path or self.path,
                              "--timeout-ms", str(BUDGET)], stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, **kwargs)
        self.children.append(p)
        return p

    def accept(self):
        peer, _ = self.listener.accept()
        peer.settimeout(3)
        self.sockets.append(peer)
        return peer

    def thread(self, fn):
        def wrapped():
            try:
                fn()
            except Exception as e:
                self.errors.append(e)
        t = threading.Thread(target=wrapped)
        t.start()
        self.threads.append(t)
        return t

    def finish(self, p, success=True, needle=None):
        start = time.monotonic()
        code = p.wait(timeout=2)
        self.assertLess(time.monotonic() - start, 1.2)
        self.assertEqual(code, 0 if success else 1)
        err = p.stderr.read()
        if needle:
            self.assertIn(needle, err)
        elif success:
            self.assertEqual(err, b"")
        return p.stdout.read()

    def test_utf8_ndjson_fragmented_and_coalesced_blind(self):
        payload = ('{"x":"γειά 👋","escaped":"a\\nb"}\n'
                   '{"not":"a protocol request"}\n\n').encode() + b'\xff\x00not-json\r\n'
        p = self.launch()
        peer = self.accept()
        received = bytearray()
        def server():
            while True:
                data = peer.recv(7)
                if not data:
                    break
                received.extend(data)
                # Deliberately split UTF8 sequences and framing both ways.
                for byte in data:
                    peer.sendall(bytes([byte]))
            half_close(peer)
        self.thread(server)
        for chunk in [payload[:1], payload[1:8], payload[8:]]:
            p.stdin.write(chunk)
            p.stdin.flush()
        p.stdin.close()
        self.assertEqual(self.finish(p), payload)
        self.assertEqual(bytes(received), payload)

    def test_large_duplex_exact_bytes(self):
        payload = bytes(range(256)) * 8192
        p = self.launch()
        peer = self.accept()
        def server():
            while data := peer.recv(16384):
                peer.sendall(data)
            half_close(peer)
        self.thread(server)
        out, err = p.communicate(payload, timeout=6)
        self.assertEqual(p.returncode, 0)
        self.assertEqual(out, payload)
        self.assertEqual(err, b"")

    def test_eof_drains_delayed_response_and_keeps_listener(self):
        # A client that writes its requests and closes its input at once (a
        # shell pipe) still gets the replies: the relay does not pass the
        # EOF on, which would end the server's side before it answered, and
        # closes once the server has been quiet for its timeout.
        p = self.launch()
        peer = self.accept()
        def server():
            request = b""
            while not request.endswith(b"second\n"):
                request += peer.recv(1024)
            self.assertEqual(request, b"request\nsecond\n")
            time.sleep(0.2)
            peer.sendall(b"final outstanding\n")
            time.sleep(0.2)
            peer.sendall(b"and the second\n")
            self.assertEqual(peer.recv(1), b"")
        self.thread(server)
        p.stdin.write(b"request\nsecond\n")
        p.stdin.close()
        start = time.monotonic()
        code = p.wait(timeout=3)
        self.assertEqual(code, 0)
        self.assertGreater(time.monotonic() - start, 0.4 + BUDGET / 1000 * 0.9)
        self.assertEqual(p.stdout.read(), b"final outstanding\nand the second\n")
        # Relay closes only its connection; it neither unlinks nor kills server.
        self.assertTrue(pathlib.Path(self.path).exists())
        next_client = socket.socket(socket.AF_UNIX)
        self.sockets.append(next_client)
        next_client.connect(self.path)
        self.accept()

    def test_eof_no_peer_eof_deadline_and_peer_recovers(self):
        p = self.launch()
        peer = self.accept()
        p.stdin.close()
        # Quiet for the timeout after the input ended: the relay closes.
        self.assertEqual(self.finish(p), b"")
        self.assertEqual(peer.recv(1), b"")
        q = self.launch()
        successor = self.accept()
        successor.sendall(b"recovered\n")
        successor.close()
        self.assertEqual(self.finish(q), b"recovered\n")

    def test_peer_close_exits_with_stdin_still_open_blocked(self):
        p = self.launch()
        self.accept().close()
        self.assertEqual(self.finish(p), b"")
        self.assertFalse(p.stdin.closed)

    def test_stdout_broken_cleanup(self):
        p = self.launch()
        peer = self.accept()
        p.stdout.close()
        peer.sendall(b"response\n")
        p.wait(timeout=2)
        self.assertEqual(p.returncode, 1)
        self.assertIn(b"socket to stdout", p.stderr.read())
        self.assertEqual(peer.recv(1), b"")

    def test_unread_stdout_backpressure_bounded_and_exit(self):
        p = self.launch()
        peer = self.accept()
        peer.setblocking(False)
        sent = 0
        deadline = time.monotonic() + 2
        block = b"x" * 16384
        while time.monotonic() < deadline and p.poll() is None:
            try:
                sent += peer.send(block)
            except BlockingIOError:
                select.select([], [peer], [], 0.03)
            except (BrokenPipeError, ConnectionResetError):
                break
        self.assertGreater(sent, 16384)
        # No stdout reader until after deadline: this genuinely blocks its worker.
        out = self.finish(p, False, b"stdout write deadline")
        self.assertLess(len(out), sent)
        self.assertLess(sent, 2 * 1024 * 1024, "transport did not backpressure")

    def test_unread_upstream_deadline_closes_own_connection(self):
        p = self.launch()
        peer = self.accept()
        os.set_blocking(p.stdin.fileno(), False)
        sent = 0
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline and p.poll() is None:
            try:
                sent += os.write(p.stdin.fileno(), b"x" * 16384)
            except BlockingIOError:
                select.select([], [p.stdin], [], 0.03)
            except BrokenPipeError:
                break
        self.assertGreater(sent, 16384)
        self.assertEqual(self.finish(p, False, b"upstream write deadline"), b"")
        self.assertLess(sent, 2 * 1024 * 1024)
        total = 0
        while data := peer.recv(65536):
            total += len(data)
        self.assertLess(total, sent)

    def test_saturated_stderr_cannot_hang_diagnostic_exit(self):
        read, write = os.pipe()
        try:
            os.set_blocking(write, False)
            while True:
                try:
                    os.write(write, b"x" * 4096)
                except BlockingIOError:
                    break
            os.set_blocking(write, True)
            p = subprocess.Popen([str(BINARY), "--socket", str(self.root / "absent")],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=write)
            self.children.append(p)
            p.wait(timeout=1)
            self.assertEqual(p.returncode, 1)
            self.assertEqual(p.stdout.read(), b"")
        finally:
            os.close(write)
            os.close(read)

    def test_explicit_selection_no_fallback_or_automatic_reconnect(self):
        p = self.launch()
        original = self.accept()
        # Replace the pathname while connection is live: original inode stays bound.
        os.unlink(self.path)
        successor = socket.socket(socket.AF_UNIX)
        self.sockets.append(successor)
        successor.bind(self.path)
        successor.listen(4)
        successor.settimeout(0.15)
        original.sendall(b"original\n")
        self.assertEqual(p.stdout.readline(), b"original\n")
        original.close()
        self.assertEqual(self.finish(p), b"")
        with self.assertRaises(TimeoutError):
            successor.accept()
        q = self.launch()
        new_peer, _ = successor.accept()
        self.sockets.append(new_peer)
        new_peer.sendall(b"successor\n")
        new_peer.close()
        self.assertEqual(self.finish(q), b"successor\n")
        missing = self.launch(str(self.root / "missing"))
        self.assertEqual(self.finish(missing, False, b"connect:"), b"")
        self.assertTrue(pathlib.Path(self.path).exists())

    def test_full_connect_backlog_deadline(self):
        self.listener.close()
        os.unlink(self.path)
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(self.path)
        self.listener.listen(0)
        if sys.platform == "darwin":
            # macOS gives listen(0) the full backlog, and refuses a connect
            # to a full one at once: the relay's connect fails without
            # waiting for its deadline.
            while self.fill_backlog():
                pass
            p = self.launch()
            self.assertEqual(self.finish(p, False, b"connect:"), b"")
        else:
            filler = socket.socket(socket.AF_UNIX)
            self.sockets.append(filler)
            filler.connect(self.path)
            p = self.launch()
            self.assertEqual(self.finish(p, False, b"connect deadline/worker"), b"")
        self.assertTrue(pathlib.Path(self.path).exists())

    def fill_backlog(self):
        """Queue one more connection on the listener; false once its
        backlog refuses it."""
        filler = socket.socket(socket.AF_UNIX)
        self.sockets.append(filler)
        filler.setblocking(False)
        try:
            filler.connect(self.path)
        except (ConnectionRefusedError, BlockingIOError):
            return False
        return True

    # The reconnect relay, against a session that accepts and goes silent.
    def relay(self, timeout="30"):
        child = subprocess.Popen([str(BINARY), "--socket", self.path, "--reconnect", "--session", "s",
                                  "--reply-timeout", timeout],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.children.append(child)
        peer, _ = self.listener.accept()
        self.sockets.append(peer)
        return child, peer

    def say(self, child, message):
        child.stdin.write((json.dumps(message) + "\n").encode())
        child.stdin.flush()

    def drain(self, child):
        while select.select([child.stdout], [], [], 0)[0]:
            if not os.read(child.stdout.fileno(), 1 << 16):
                break

    def hear(self, child, wanted, seconds=5):
        deadline = time.monotonic() + seconds
        buffer = b""
        while time.monotonic() < deadline:
            ready, _, _ = select.select([child.stdout], [], [], .1)
            if not ready:
                continue
            buffer += os.read(child.stdout.fileno(), 1 << 16)
            while b"\n" in buffer:
                line, buffer = buffer.split(b"\n", 1)
                message = json.loads(line)
                if message.get("id") == wanted:
                    return message
        self.fail(f"no reply to {wanted}")

    def endpoint(self, answer=b'{"status":"ok"}\n'):
        server = socket.socket(socket.AF_UNIX)
        server.bind(str(self.root / "inspect.sock"))
        server.listen(4)
        self.sockets.append(server)

        def serve():
            while True:
                try:
                    peer, _ = server.accept()
                except OSError:
                    return
                peer.recv(16)
                peer.sendall(answer)
                peer.close()
        threading.Thread(target=serve, daemon=True).start()

    def test_reconnect_discovery_and_inspection_with_a_silent_session(self):
        self.endpoint()
        child, _ = self.relay()
        self.say(child, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "v"}})
        reply = self.hear(child, 1)
        self.assertEqual(reply["result"]["protocolVersion"], "v")
        self.say(child, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        names = [tool["name"] for tool in self.hear(child, 2)["result"]["tools"]]
        self.assertEqual(names, ["romacs_debug_inspect"])
        self.say(child, {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "romacs_debug_inspect"}})
        reply = self.hear(child, 3, 2)
        self.assertIs(reply["result"]["isError"], False)
        self.assertIn("ok", reply["result"]["content"][0]["text"])

    def test_reconnect_inspection_past_a_full_session_socket(self):
        self.endpoint()
        child, _ = self.relay()
        big = "x" * 120_000
        for n in range(100, 180):
            self.say(child, {"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": "romacs_eval", "arguments": {"code": big}}})
            self.drain(child)
        self.say(child, {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "romacs_debug_inspect"}})
        self.assertIs(self.hear(child, 3, 2)["result"]["isError"], False)

    def test_reconnect_outcomes_of_written_and_queued_calls(self):
        child, peer = self.relay("1")
        self.say(child, {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "t"}})
        peer.settimeout(3)
        received = b""
        while b'"id":1' not in received:
            received += peer.recv(1 << 16)
        reply = self.hear(child, 1, 15)
        self.assertIn("outcome unknown", reply["result"]["content"][0]["text"])

    def test_reconnect_a_call_queued_behind_a_stuck_socket_is_withdrawn(self):
        # Lines the editor frames, a socket's worth and more.
        child, _ = self.relay("1")
        big = "x" * 120_000
        for n in range(100, 160):
            self.say(child, {"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": "t", "arguments": {"code": big}}})
        reply = self.hear(child, 159)
        self.assertIn("withdrawn before it ran", reply["result"]["content"][0]["text"])

    def test_reconnect_a_session_that_answers_lists_both(self):
        child, peer = self.relay()
        self.say(child, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        peer.settimeout(3)
        received = b""
        while b"tools/list" not in received:
            received += peer.recv(1 << 16)
        peer.sendall(b'{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"romacs_eval"}]}}\n')
        names = [tool["name"] for tool in self.hear(child, 2)["result"]["tools"]]
        self.assertEqual(names, ["romacs_eval", "romacs_debug_inspect"])

    def hear_method(self, child, method, seconds=5):
        deadline = time.monotonic() + seconds
        buffer = b""
        while time.monotonic() < deadline:
            ready, _, _ = select.select([child.stdout], [], [], .1)
            if not ready:
                continue
            buffer += os.read(child.stdout.fileno(), 1 << 16)
            if method.encode() in buffer:
                return
        self.fail(f"no {method}")

    def test_reconnect_inspects_through_a_route(self):
        self.endpoint()
        route = self.root / "agents"
        route.mkdir()
        (route / "route").symlink_to(self.path)
        self.path, real = str(route / "route"), self.path
        child, _ = self.relay()
        self.path = real
        self.say(child, {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "romacs_debug_inspect"}})
        self.assertIs(self.hear(child, 3, 2)["result"]["isError"], False)

    def test_reconnect_backs_off_a_refusing_session_until_its_route_is_relinked(self):
        # A Romacs its session is not attached to closes the relay at once:
        # the relay asks again less and less often, and at once when the
        # route is relinked (rename(2)) to the process that attached it.
        route = self.root / "route"
        route.symlink_to(self.path)
        self.path, real = str(route), self.path
        child, peer = self.relay()
        self.path = real
        peer.close()
        self.listener.settimeout(.2)
        accepted, deadline = 0, time.monotonic() + 4
        while time.monotonic() < deadline:
            try:
                again, _ = self.listener.accept()
            except socket.timeout:
                continue
            again.close()
            accepted += 1
        self.assertLessEqual(accepted, 4, "a refused relay reconnects every tick")
        self.assertGreaterEqual(accepted, 1)
        relinked = self.root / "route.new"
        relinked.symlink_to(self.path)
        os.rename(relinked, route)
        self.listener.settimeout(1)
        back, _ = self.listener.accept()
        self.sockets.append(back)
        self.assertIn(b"romacs/hello", back.recv(1 << 16))

    def serve_call(self, peer, wanted, answer):
        """Read PEER until the call WANTED (its JSON id text) comes, then answer it."""
        peer.settimeout(5)
        received = b""
        def came():
            return any(json.loads(line).get("id") == json.loads(wanted)
                       for line in received.split(b"\n") if line.strip())
        while not came():
            data = peer.recv(1 << 16)
            if not data:
                self.fail(f"the call {wanted} never came")
            received += data
        peer.sendall((json.dumps({"jsonrpc": "2.0", "id": json.loads(wanted), "result": answer}) + "\n").encode())
        return received

    def test_reconnect_holds_a_call_until_a_session_listens(self):
        # romacs#264: a tool call made before any server listens (a harness
        # started, or a restart, ahead of its Romacs) waits for one, and
        # gets its real answer, not "not executed".
        later = str(self.root / "later")
        child = subprocess.Popen([str(BINARY), "--socket", later, "--reconnect", "--session", "s", "--reply-timeout", "30"],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.children.append(child)
        self.say(child, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "v"}})
        self.hear(child, 1)
        self.say(child, {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "romacs_identity"}})
        time.sleep(2.5)
        server = socket.socket(socket.AF_UNIX)
        server.bind(later)
        server.listen(4)
        server.settimeout(5)
        self.sockets.append(server)
        peer, _ = server.accept()
        self.sockets.append(peer)
        received = self.serve_call(peer, "7", {"content": [{"type": "text", "text": "here"}], "isError": False})
        self.assertIn(b"romacs/hello", received)
        reply = self.hear(child, 7)
        self.assertEqual(reply["result"]["content"][0]["text"], "here")

    def test_reconnect_holds_a_call_across_a_restart(self):
        # The Romacs a relay reached goes away (a restart): a call made before
        # its successor listens is held, and answered by the successor.
        child, peer = self.relay()
        # Gone first: no connection can be made to it meanwhile.
        self.listener.close()
        os.unlink(self.path)
        peer.close()
        time.sleep(.3)
        self.say(child, {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "romacs_identity"}})
        # Long enough for the relay to know the connection is gone (it may
        # take a second or two): the call is held, not refused.
        time.sleep(3)
        successor = socket.socket(socket.AF_UNIX)
        successor.bind(self.path)
        successor.listen(4)
        successor.settimeout(10)
        self.listener = successor
        back, _ = successor.accept()
        self.sockets.append(back)
        self.serve_call(back, "8", {"content": [{"type": "text", "text": "restarted"}], "isError": False})
        self.assertEqual(self.hear(child, 8, 10)["result"]["content"][0]["text"], "restarted")

    def test_reconnect_a_held_call_is_not_executed_past_the_reply_timeout(self):
        # With no server at all, the call is answered "not executed" once the
        # reply timeout passes: safe to repeat.
        child = subprocess.Popen([str(BINARY), "--socket", str(self.root / "never"), "--reconnect", "--session", "s",
                                  "--reply-timeout", "1"],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.children.append(child)
        self.say(child, {"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "romacs_identity"}})
        reply = self.hear(child, 9, 5)
        self.assertIn("not executed", reply["result"]["content"][0]["text"])

    def held(self, socket_path, reply_timeout, *extra):
        child = subprocess.Popen([str(BINARY), "--socket", socket_path, "--reconnect", "--session", "s",
                                  "--reply-timeout", reply_timeout, *extra],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.children.append(child)
        return child

    def test_reconnect_with_no_restart_a_held_call_waits_its_hold_alone(self):
        # No server and no restart under way (a Romacs that crashed or never
        # started): "not executed" after the hold, not after the reply timeout.
        child = self.held(str(self.root / "never"), "3600", "--restart-pending", str(self.root / "pending"))
        start = time.monotonic()
        self.say(child, {"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": "romacs_identity"}})
        reply = self.hear(child, 10, 45)
        self.assertIn("not executed", reply["result"]["content"][0]["text"])
        self.assertLess(time.monotonic() - start, 40)

    def test_reconnect_a_restart_under_way_holds_a_call_past_its_hold(self):
        # A restart's pending record: the call waits for the successor
        # however long the restart takes, then gets its answer.
        pending = self.root / "pending"
        pending.write_text("image")
        later = str(self.root / "successor")
        child = self.held(later, "3600", "--restart-pending", str(pending))
        self.say(child, {"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {"name": "romacs_identity"}})
        ready, _, _ = select.select([child.stdout], [], [], 34)
        self.assertFalse(ready, "a call answered while a restart was under way")
        # The successor claims the record a moment before it listens.
        pending.unlink()
        time.sleep(2)
        server = socket.socket(socket.AF_UNIX)
        server.bind(later)
        server.listen(4)
        server.settimeout(10)
        self.sockets.append(server)
        peer, _ = server.accept()
        self.sockets.append(peer)
        self.serve_call(peer, "11", {"content": [{"type": "text", "text": "restored"}], "isError": False})
        self.assertEqual(self.hear(child, 11, 10)["result"]["content"][0]["text"], "restored")

    def calls_received(self, peer, wanted, seconds=10):
        """The tool calls' ids PEER receives, in order, until WANTED of them came."""
        peer.settimeout(seconds)
        received, ids = b"", []
        while len(ids) < wanted:
            data = peer.recv(1 << 20)
            if not data:
                break
            received += data
            lines = received.split(b"\n")
            received = lines.pop()
            ids += [m["id"] for m in map(json.loads, filter(None, lines)) if m.get("method") == "tools/call"]
        return ids

    def test_reconnect_held_calls_keep_their_order_across_a_lost_connection(self):
        # A server that takes the first call and stops reading, then goes:
        # the calls queued behind it reach its successor in the order made.
        child, peer = self.relay()
        big = "x" * 120_000
        for n in range(10, 26):
            self.say(child, {"jsonrpc": "2.0", "id": n, "method": "tools/call",
                             "params": {"name": "t", **({"arguments": {"code": big}} if n < 20 else {})}})
        time.sleep(.5)
        self.listener.close()
        os.unlink(self.path)
        peer.close()
        again = self.successor()
        # The calls it took are asked after (`outcome`): they ran, it says.
        deadline = time.monotonic() + 10
        while not any(m.get("id") == 25 for m in again.seen):
            message = again.next(deadline - time.monotonic())
            self.assertIsNotNone(message, "call 25 never came")
            if self.is_question(message):
                self.answer_question(again, message, {"outcome": "unknown", "reason": "it was running"})
        self.assertIn("outcome unknown", self.hear(child, 10, 10)["result"]["content"][0]["text"])
        ids = [m["id"] for m in again.seen if m.get("method") == "tools/call" and not self.is_question(m)]
        self.assertEqual(ids, sorted(ids))
        self.assertEqual(ids[-5:], [21, 22, 23, 24, 25])

    def successor(self):
        """A server listening again at the relay's path: its end of the relay's connection."""
        successor = socket.socket(socket.AF_UNIX)
        successor.bind(self.path)
        successor.listen(4)
        successor.settimeout(10)
        self.listener = successor
        back, _ = successor.accept()
        self.sockets.append(back)
        return editor_end(back)

    @staticmethod
    def is_question(message):
        return message.get("method") == "tools/call" and message["params"].get("name") == "romacs_call_outcome"

    def question(self, editor, seconds=10):
        """The relay's romacs_call_outcome question, as EDITOR receives it."""
        deadline = time.monotonic() + seconds
        while (message := editor.next(deadline - time.monotonic())) is not None:
            if self.is_question(message):
                return message
        self.fail("no question came")

    @staticmethod
    def answer_question(editor, question, outcome, failed=False):
        editor.send({"jsonrpc": "2.0", "id": question["id"],
                     "result": {"content": [{"type": "text", "text": json.dumps(outcome)}], "isError": failed}})

    def lost_call(self, timeout="30", id=1):
        """A relay whose server took the tool call ID and went away."""
        child, peer = self.relay(timeout)
        harness, editor = harness_end(child), editor_end(peer)
        harness.send({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                      "params": {"name": "romacs_eval", "arguments": {"code": "(x)"}, "_meta": {"m": 1}}})
        editor.wait("tools/call", id)
        self.listener.close()
        os.unlink(self.path)
        peer.close()
        return harness

    def test_reconnect_a_lost_call_that_never_ran_is_sent_again(self):
        # romacs#235: the next server says it never ran: sent once more,
        # its real answer the harness's.
        harness = self.lost_call()
        editor = self.successor()
        asked = self.question(editor)
        self.assertEqual(asked["params"], {"name": "romacs_call_outcome", "arguments": {"id": 1}, "_meta": {"m": 1}})
        self.answer_question(editor, asked, {"outcome": "not executed"})
        again = editor.wait("tools/call", 1)
        self.assertEqual(again["params"]["arguments"], {"code": "(x)"})
        editor.send({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": "ran"}], "isError": False}})
        self.assertEqual(harness.wait(id=1)["result"]["content"][0]["text"], "ran")
        editor.quiet("tools/call")

    def outcome_given(self, outcome, failed=False):
        """A lost call, the next server's answer to the question about it
        OUTCOME: the harness's answer, the call never sent again."""
        harness = self.lost_call()
        editor = self.successor()
        self.answer_question(editor, self.question(editor), outcome, failed)
        reply = harness.wait(id=1)
        editor.quiet("tools/call")
        return reply["result"]

    def test_reconnect_a_lost_call_that_ran_is_answered_its_outcome(self):
        done = self.outcome_given({"outcome": "done", "failed": False, "result": "42"})
        self.assertIs(done["isError"], False)
        self.assertIn("do not repeat it", done["content"][0]["text"])
        self.assertTrue(done["content"][0]["text"].endswith("42"))
        self.assertNotIn("resultType", done)
        failed = self.outcome_given({"outcome": "done", "failed": True, "result": "boom"})
        self.assertIs(failed["isError"], True)

    def test_reconnect_a_lost_modern_call_is_answered_in_the_modern_envelope(self):
        # The question carries the call's own protocol metadata, and its
        # answer's envelope is the call's.
        child, peer = self.relay()
        harness, editor = harness_end(child), editor_end(peer)
        harness.send({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "romacs_eval", **MODERN}})
        editor.wait("tools/call", 1)
        self.listener.close()
        os.unlink(self.path)
        peer.close()
        editor = self.successor()
        asked = self.question(editor)
        self.assertEqual(asked["params"]["_meta"], MODERN["_meta"])
        editor.send({"jsonrpc": "2.0", "id": asked["id"],
                     "result": {"content": [{"type": "text", "text": json.dumps({"outcome": "done", "result": "7"})}],
                                "isError": False, "resultType": "complete"}})
        reply = harness.wait(id=1)["result"]
        self.assertEqual(reply["resultType"], "complete")
        self.assertIn("do not repeat it", reply["content"][0]["text"])

    def test_reconnect_a_lost_call_of_unknown_outcome_is_said_so(self):
        unknown = self.outcome_given({"outcome": "unknown", "reason": "it was running when Romacs stopped"})
        self.assertIs(unknown["isError"], True)
        self.assertIn("outcome unknown", unknown["content"][0]["text"])
        self.assertIn("it was running", unknown["content"][0]["text"])

    def test_reconnect_a_lost_call_is_never_sent_again_on_a_guess(self):
        # An error, or an answer the relay cannot read, is no `not executed'.
        for outcome, failed in [({"outcome": "not executed"}, True), ("not executed", False)]:
            text = self.outcome_given(outcome, failed)["content"][0]["text"]
            self.assertIn("outcome unknown: Romacs stopped while this call ran", text)

    def test_reconnect_a_lost_call_is_asked_again_of_the_server_after(self):
        harness = self.lost_call()
        editor = self.successor()
        self.question(editor)
        self.listener.close()
        os.unlink(self.path)
        self.sockets[-1].close()
        editor = self.successor()
        self.answer_question(editor, self.question(editor), {"outcome": "not executed"})
        editor.wait("tools/call", 1)
        editor.send({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": "ran"}], "isError": False}})
        self.assertEqual(harness.wait(id=1)["result"]["content"][0]["text"], "ran")

    def test_reconnect_a_lost_call_cancelled_is_never_asked_about(self):
        harness = self.lost_call()
        # Long enough for the relay to know its server is gone: the call it
        # cancels is a lost one, no longer a written one.
        time.sleep(3)
        harness.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}})
        time.sleep(.5)
        editor = self.successor()
        editor.quiet("tools/call", 1.5)
        self.assertIsNone(harness.next(.5))

    def test_reconnect_a_lost_call_with_no_server_after_is_unknown_in_its_time(self):
        harness = self.lost_call("3")
        start = time.monotonic()
        reply = harness.wait(id=1, seconds=10)
        self.assertIn("outcome unknown: Romacs stopped while this call ran", reply["result"]["content"][0]["text"])
        self.assertLess(time.monotonic() - start, 6)

    def test_reconnect_a_question_unanswered_leaves_the_outcome_unknown(self):
        harness = self.lost_call()
        editor = self.successor()
        self.question(editor)
        start = time.monotonic()
        reply = harness.wait(id=1, seconds=15)
        self.assertIn("outcome unknown: Romacs stopped while this call ran", reply["result"]["content"][0]["text"])
        self.assertGreater(time.monotonic() - start, 8)
        editor.quiet("tools/call")

    def test_reconnect_a_held_call_cancelled_is_never_sent(self):
        later = str(self.root / "later")
        child = self.held(later, "30")
        self.say(child, {"jsonrpc": "2.0", "id": 30, "method": "tools/call", "params": {"name": "t"}})
        self.say(child, {"jsonrpc": "2.0", "id": 31, "method": "tools/call", "params": {"name": "t"}})
        self.say(child, {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 30}})
        # Answered by the relay itself, no server there: every line before it
        # was taken while disconnected, the calls held and 30 let go.
        self.say(child, {"jsonrpc": "2.0", "id": 32, "method": "tools/list", "params": {}})
        self.hear(child, 32, 10)
        server = socket.socket(socket.AF_UNIX)
        server.bind(later)
        server.listen(4)
        server.settimeout(10)
        self.sockets.append(server)
        peer, _ = server.accept()
        self.sockets.append(peer)
        self.assertEqual(self.calls_received(peer, 1), [31])

    def test_reconnect_a_session_lost_during_discovery_settles_it(self):
        child, peer = self.relay()
        self.say(child, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "v"}})
        time.sleep(.2)
        peer.close()
        self.assertEqual(self.hear(child, 1, 2)["result"]["protocolVersion"], "v")

    def test_reconnect_the_list_changes_when_the_session_returns(self):
        child, peer = self.relay()
        peer.close()
        time.sleep(.2)
        # A stateless client: its protocol metadata comes with each request,
        # and the probe asks as the client asked.
        params = {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
                            "io.modelcontextprotocol/clientCapabilities": {}}}
        self.say(child, {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": params})
        self.assertEqual(len(self.hear(child, 2)["result"]["tools"]), 1)
        back, _ = self.listener.accept()
        self.sockets.append(back)
        back.settimeout(5)
        received = b""
        while b"romacs-relay-probe" not in received:
            received += back.recv(1 << 16)
        line = next(l for l in received.split(b"\n") if b"romacs-relay-probe" in l)
        self.assertEqual(json.loads(line).get("params"), params)
        back.sendall(json.dumps({"jsonrpc": "2.0", "id": json.loads(line)["id"], "result": {"tools": []}}).encode() + b"\n")
        self.hear_method(child, "notifications/tools/list_changed")

    def test_reconnect_a_withdrawn_call_stays_unsent_when_its_id_returns(self):
        child, peer = self.relay("1")
        big = "x" * (1 << 20)
        for n in range(100, 109):
            self.say(child, {"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": "t", "arguments": {"code": big}}})
        self.say(child, {"jsonrpc": "2.0", "id": 109, "method": "tools/call", "params": {"name": "first"}})
        self.assertIn("not executed", self.hear(child, 109)["result"]["content"][0]["text"])
        self.say(child, {"jsonrpc": "2.0", "id": 109, "method": "tools/call", "params": {"name": "second"}})
        peer.settimeout(.5)
        received = b""
        try:
            while True:
                part = peer.recv(1 << 20)
                if not part:
                    break
                received += part
        except socket.timeout:
            pass
        self.assertIn(b'"second"', received)
        self.assertNotIn(b'"first"', received)

    def test_reconnect_inspections_are_bounded(self):
        silent = socket.socket(socket.AF_UNIX)
        silent.bind(str(self.root / "inspect.sock"))
        silent.listen(32)
        self.sockets.append(silent)
        child, _ = self.relay()
        for n in range(1, 21):
            self.say(child, {"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": "romacs_debug_inspect"}})
        reply = self.hear(child, 20, 2)
        self.assertIn("too many", reply["result"]["content"][0]["text"])

    def answer_probes(self, peer, seconds=6):
        """Read what the relay sends, and answer each probe at once."""
        peer.settimeout(.1)
        deadline = time.monotonic() + seconds
        buffer = b""
        while time.monotonic() < deadline:
            try:
                part = peer.recv(1 << 20)
            except socket.timeout:
                continue
            if not part:
                return
            buffer += part
            while b"\n" in buffer:
                line, buffer = buffer.split(b"\n", 1)
                if b"romacs-relay-probe" in line:
                    peer.sendall(json.dumps({"jsonrpc": "2.0", "id": json.loads(line)["id"], "result": {"tools": []}}).encode() + b"\n")
                    return

    def test_reconnect_the_change_follows_the_list_it_replaces(self):
        child, peer = self.relay()
        self.say(child, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        threading.Thread(target=self.answer_probes, args=(peer,), daemon=True).start()
        lines = []
        buffer = b""
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline and not any(b"list_changed" in line for line in lines):
            ready, _, _ = select.select([child.stdout], [], [], .1)
            if ready:
                buffer += os.read(child.stdout.fileno(), 1 << 16)
                *complete, buffer = buffer.split(b"\n")
                lines += complete
        self.assertEqual(len(lines), 2, lines)
        self.assertEqual(json.loads(lines[0])["id"], 2)
        self.assertIn(b"list_changed", lines[1])

    def test_reconnect_a_probe_refused_by_a_full_queue_is_retried(self):
        child, peer = self.relay("60")
        big = "x" * 120_000
        for n in range(100, 180):
            self.say(child, {"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": "t", "arguments": {"code": big}}})
            self.drain(child)
        self.say(child, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        self.assertEqual(len(self.hear(child, 2)["result"]["tools"]), 1)
        threading.Thread(target=self.answer_probes, args=(peer, 20), daemon=True).start()
        self.hear_method(child, "notifications/tools/list_changed", 20)

    # The relay's own answer to ping, against a fixture standing for the editor.
    def ends(self):
        child, peer = self.relay()
        return harness_end(child), editor_end(peer)

    def ping(self, harness, id, params=None):
        harness.send({"jsonrpc": "2.0", "id": id, "method": "ping", **({"params": params} if params is not None else {})})

    def local(self, harness, editor, id, params=None):
        """ping ID's answer, given here: the editor, if any, is never asked."""
        self.ping(harness, id, params)
        answer = harness.wait(id=id, seconds=1)
        if editor:
            editor.quiet("ping")
        return answer

    def forwarded(self, harness, editor, id, params=None, answer=None):
        """ping ID goes to the editor, which answers it ANSWER."""
        self.ping(harness, id, params)
        asked = editor.wait("ping", id)
        editor.send({"jsonrpc": "2.0", "id": asked["id"], **(answer or {"result": {}})})
        return harness.wait(id=id)

    def offer(self, harness, editor, id="i", name="t", params=None, taken=True):
        """The harness's initialize, answered by the editor: TAKEN, or refused."""
        harness.send({"jsonrpc": "2.0", "id": id, "method": "initialize",
                      "params": params or {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": name}}})
        asked = editor.wait("initialize", id)
        editor.send({"jsonrpc": "2.0", "id": asked["id"],
                     **({"result": {"protocolVersion": "2025-06-18"}} if taken else
                        {"error": {"code": -32602, "message": "Expected fresh legacy initialization"}})})
        harness.wait(id=id)

    def initialized(self, harness, editor, params=None):
        harness.send({"jsonrpc": "2.0", "method": "notifications/initialized", **({"params": params} if params else {})})
        editor.wait("notifications/initialized")

    def test_reconnect_ping_is_answered_here_at_each_stage_the_editor_confirmed(self):
        harness, editor = self.ends()
        self.assertEqual(self.local(harness, editor, 1)["error"]["code"], -32602)
        self.assertEqual(self.local(harness, editor, 2, MODERN)["result"], {"resultType": "complete"})
        # An offer the editor has not answered: its stage is the editor's to say.
        harness.send({"jsonrpc": "2.0", "id": "i", "method": "initialize",
                      "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t"}}})
        asked = editor.wait("initialize")
        self.ping(harness, 3)
        pinged = editor.wait("ping", 3)
        self.assertEqual(self.local(harness, editor, 4, MODERN)["result"], {"resultType": "complete"})
        editor.send({"jsonrpc": "2.0", "id": asked["id"], "result": {}})
        editor.send({"jsonrpc": "2.0", "id": pinged["id"], "error": {"code": -32600, "message": "from the editor"}})
        self.assertEqual(harness.wait(id=3)["error"]["message"], "from the editor")
        self.assertEqual(self.local(harness, editor, 5)["error"],
                         {"code": -32600, "message": "Legacy initialization is incomplete"})
        self.initialized(harness, editor)
        # Sent is not taken: the editor's result to a plain request says so.
        self.assertEqual(self.forwarded(harness, editor, 6)["result"], {})
        self.assertEqual(self.local(harness, editor, 7)["result"], {})
        self.assertEqual(self.local(harness, editor, 8, {"_meta": {"progressToken": "p"}})["result"], {})

    def test_reconnect_an_initialized_the_editor_refuses_leaves_ping_incomplete(self):
        # Sol's MCP3-01: an unsupported explicit version, refused by the editor.
        harness, editor = self.ends()
        self.offer(harness, editor)
        self.initialized(harness, editor, {"_meta": {"io.modelcontextprotocol/protocolVersion": "1900-01-01",
                                                     "io.modelcontextprotocol/clientCapabilities": {}}})
        self.assertEqual(self.local(harness, editor, 1)["error"]["code"], -32600)
        self.initialized(harness, editor, MODERN)
        self.forwarded(harness, editor, 2)
        self.assertEqual(self.local(harness, editor, 3)["result"], {})

    def test_reconnect_with_no_editor_plain_ping_waits_for_the_replay(self):
        harness, editor = self.ends()
        self.offer(harness, editor)
        self.initialized(harness, editor)
        self.listener.close()
        os.unlink(self.path)
        self.sockets[-1].close()
        time.sleep(.3)
        self.assertEqual(self.local(harness, None, 1, MODERN)["result"], {"resultType": "complete"})
        self.ping(harness, 2)
        self.assertIsNone(harness.next(1), "a plain ping answered with no editor to confirm its stage")
        successor = socket.socket(socket.AF_UNIX)
        successor.bind(self.path)
        successor.listen(4)
        successor.settimeout(10)
        self.listener = successor
        back, _ = successor.accept()
        self.sockets.append(back)
        again = editor_end(back)
        replay = again.wait("initialize")
        again.wait("notifications/initialized")
        held = again.wait("ping", 2)
        again.send({"jsonrpc": "2.0", "id": held["id"], "result": {"from": "successor"}})
        self.assertEqual(harness.wait(id=2)["result"], {"from": "successor"})
        again.send({"jsonrpc": "2.0", "id": replay["id"], "result": {}})
        time.sleep(.2)
        self.assertEqual(self.local(harness, again, 3)["result"], {})

    def test_reconnect_a_refused_offer_is_never_replayed(self):
        harness, editor = self.ends()
        self.offer(harness, editor)
        self.initialized(harness, editor)
        self.offer(harness, editor, "m", params={"protocolVersion": "v"}, taken=False)
        self.offer(harness, editor, "d", name="duplicate", taken=False)
        self.forwarded(harness, editor, 1)
        self.assertEqual(self.local(harness, editor, 11)["result"], {})
        self.sockets[-1].close()
        back, _ = self.listener.accept()
        self.sockets.append(back)
        again = editor_end(back)
        replay = again.wait("initialize")
        self.assertEqual(replay["params"]["clientInfo"], {"name": "t"})
        again.wait("notifications/initialized")
        # Until the editor answers the replay, a plain ping is its own.
        self.forwarded(harness, again, 2, answer={"result": {"from": "editor"}})
        again.send({"jsonrpc": "2.0", "id": replay["id"], "result": {}})
        time.sleep(.2)
        self.assertEqual(self.local(harness, again, 3)["result"], {})

    def test_reconnect_an_oversized_ping_goes_to_the_editor(self):
        # Which ends the connection unanswered: the relay says it never ran.
        harness, editor = self.ends()
        self.offer(harness, editor)
        self.initialized(harness, editor)
        self.forwarded(harness, editor, 0)
        self.ping(harness, 1, {"pad": "x" * 131072})
        editor.wait("ping", 1)
        self.assertIn("not executed", harness.wait(id=1)["error"]["message"])
        editor.send({"jsonrpc": "2.0", "id": 1, "result": {"from": "nowhere"}})
        self.assertEqual(self.local(harness, editor, 2, {"pad": "x" * 131000})["result"], {})

    def test_reconnect_ids_up_to_the_editor_s_limit_are_answered_here(self):
        harness, editor = self.ends()
        for id in ["", "é" * 511, 2 ** 63]:
            self.assertEqual(self.local(harness, editor, id, MODERN)["id"], id)
        # Past the limit the editor answers under no id.
        self.ping(harness, "é" * 511 + "x", MODERN)
        editor.wait("ping", "é" * 511 + "x")
        editor.send({"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "Request ID is too long"}})
        self.assertEqual(harness.next(2)["error"]["message"], "Request ID is too long")
        self.forwarded(harness, editor, "a\nb", MODERN)

    def test_reconnect_an_offer_under_an_id_the_editor_may_take_is_never_guessed(self):
        # An id with an escape: the editor takes the offer; the relay cannot
        # say so, and leaves plain pings to the editor until a replay.
        harness, editor = self.ends()
        self.offer(harness, editor, id='a"b')
        self.initialized(harness, editor)
        self.forwarded(harness, editor, 1, answer={"result": {"from": "editor"}})
        self.sockets[-1].close()
        back, _ = self.listener.accept()
        self.sockets.append(back)
        again = editor_end(back)
        replay = again.wait("initialize")
        again.wait("notifications/initialized")
        again.send({"jsonrpc": "2.0", "id": replay["id"], "result": {}})
        self.forwarded(harness, again, 2)
        self.assertEqual(self.local(harness, again, 3)["result"], {})

    def test_reconnect_a_retired_initialized_is_never_taken_for_ready(self):
        # Sol's MCP3-01a: a cancellation naming no request retires the
        # queued initialized; the editor stays initializing.
        harness, editor = self.ends()
        self.offer(harness, editor)
        self.initialized(harness, editor)
        harness.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {}})
        editor.wait("notifications/cancelled")
        incomplete = {"error": {"code": -32600, "message": "Legacy initialization is incomplete"}}
        self.assertEqual(self.forwarded(harness, editor, 1, answer=incomplete)["error"]["code"], -32600)
        self.assertEqual(self.forwarded(harness, editor, 2, answer=incomplete)["error"]["code"], -32600)
        # A modern list's result says nothing of the legacy handshake.
        harness.send({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": MODERN})
        editor.send({"jsonrpc": "2.0", "id": editor.wait("tools/list", 3)["id"], "result": {"tools": []}})
        harness.wait(id=3)
        self.forwarded(harness, editor, 4, answer=incomplete)
        # A plain one's does: ping is answered here from then on.
        harness.send({"jsonrpc": "2.0", "id": 5, "method": "tools/list", "params": {}})
        editor.send({"jsonrpc": "2.0", "id": editor.wait("tools/list", 5)["id"], "result": {"tools": []}})
        harness.wait(id=5)
        for id in range(6, 9):
            self.assertEqual(self.local(harness, editor, id)["result"], {})

    def test_reconnect_overlapping_offers_replay_the_one_taken(self):
        # Sol's MCP3-01b: B, refused, never displaces A, taken.
        harness, editor = self.ends()
        for id, name in [("a", "A"), ("b", "B")]:
            harness.send({"jsonrpc": "2.0", "id": id, "method": "initialize",
                          "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": name}}})
        editor.wait("initialize", "a")
        editor.wait("initialize", "b")
        editor.send({"jsonrpc": "2.0", "id": "a", "result": {"protocolVersion": "2025-06-18"}})
        editor.send({"jsonrpc": "2.0", "id": "b", "error": {"code": -32602, "message": "Expected fresh legacy initialization"}})
        self.assertIn("result", harness.wait(id="a"))
        self.assertIn("error", harness.wait(id="b"))
        self.sockets[-1].close()
        back, _ = self.listener.accept()
        self.sockets.append(back)
        self.assertEqual(editor_end(back).wait("initialize")["params"]["clientInfo"], {"name": "A"})

    def test_reconnect_a_waiting_id_s_duplicate_is_refused_here(self):
        # Sol's Round 3: one call per id on the wire, so a reply under it,
        # however the editor orders its answers, is that call's.
        harness, editor = self.ends()
        self.offer(harness, editor)
        self.initialized(harness, editor)
        harness.send({"jsonrpc": "2.0", "id": 7, "method": "tools/list", "params": {}})
        editor.wait("tools/list", 7)
        for method, params in [("ping", {}), ("notifications/foo", {}), ("romacs/cancel", {"id": 7}), ("tools/list", {}),
                               ("tools/call", {"name": "romacs_debug_inspect"})]:
            harness.send({"jsonrpc": "2.0", "id": 7, "method": method, "params": params})
            self.assertEqual(harness.wait(id=7)["error"], {"code": -32600, "message": "Duplicate in-flight request id"})
        editor.send({"jsonrpc": "2.0", "id": 7, "result": {"tools": [{"name": "romacs_eval"}]}})
        names = [tool["name"] for tool in harness.wait(id=7)["result"]["tools"]]
        self.assertEqual(names, ["romacs_eval", "romacs_debug_inspect"])
        self.assertEqual([m["method"] for m in editor.seen if m.get("id") == 7], ["tools/list"])
        harness.send({"jsonrpc": "2.0", "id": 7, "method": "tools/list", "params": {}})
        self.assertEqual(editor.wait("tools/list", 7)["id"], 7)

    def test_reconnect_a_withdrawn_call_s_id_reused_goes_under_the_relay_s(self):
        # Sol's Round 3: call 1, withdrawn but running, may never answer;
        # call 2 under its id gets its own reply, and call 1's is dropped.
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)

        def withdrawn(wire):
            asked = editor.wait("romacs/cancel", seconds=5)
            self.assertEqual(asked["params"], {"id": wire})
            editor.send({"jsonrpc": "2.0", "id": asked["id"], "result": {"cancelled": False}})
            return harness.wait(id=1)["result"]["content"][0]["text"]
        harness.send({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "first"}})
        editor.wait("tools/call", 1)
        self.assertIn("(request id 1)", withdrawn(1))
        harness.send({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "second"}})
        second = editor.wait("tools/call")
        self.assertTrue(second["id"].startswith("romacs-relay-u-"), second)
        self.assertIn(json.dumps(second["id"]), withdrawn(second["id"]))
        harness.send({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "third"}})
        third = editor.wait("tools/call")
        self.assertNotIn(third["id"], [1, second["id"]])
        editor.send({"jsonrpc": "2.0", "id": 1, "result": {"from": "first"}})
        editor.send({"jsonrpc": "2.0", "id": second["id"], "result": {"from": "second"}})
        editor.send({"jsonrpc": "2.0", "id": third["id"], "result": {"from": "third"}})
        self.assertEqual(harness.wait(id=1), {"jsonrpc": "2.0", "id": 1, "result": {"from": "third"}})
        self.assertIsNone(harness.next(.5))

    def withdrawn_running(self, harness, editor, ids):
        """Calls IDS, sent and withdrawn as they ran: the relay sends the
        calls after them under ids of its own."""
        for id in ids:
            harness.send({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "t"}})
            editor.wait("tools/call", id)
        for _ in ids:
            asked = editor.wait("romacs/cancel", seconds=5)
            editor.send({"jsonrpc": "2.0", "id": asked["id"], "result": {"cancelled": False}})
        for id in ids:
            self.assertIn("outcome unknown", harness.wait(id=id)["result"]["content"][0]["text"])

    def test_reconnect_a_line_the_editor_refuses_goes_as_written(self):
        # Sol's Round 4: never rewired, so the editor refuses it as it would.
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)
        self.withdrawn_running(harness, editor, [1, 2])
        crlf = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "t"}}).encode() + b"\r"
        harness.write(crlf + b"\n")
        editor.wait("tools/call", 1)
        self.assertEqual(editor.raw[-1], crlf)
        big = json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "t"}}).encode()
        big += b" " * (131073 - len(big))
        harness.write(big + b"\n")
        editor.wait("tools/call", 2)
        self.assertEqual(editor.raw[-1], big)
        harness.send({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "t"}})
        self.assertTrue(editor.wait("tools/call")["id"].startswith("romacs-relay-u-"))

    def test_reconnect_a_cancellation_the_editor_would_refuse_cancels_nothing(self):
        # Sol's Round 4: a 1.0 one, and one with an id, null or not.
        harness, editor = self.ends()
        harness.send({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "t"}})
        editor.wait("tools/call", 3)
        lines = [{"jsonrpc": "1.0", "method": "notifications/cancelled", "params": {"requestId": 3}},
                 {"jsonrpc": "2.0", "id": None, "method": "notifications/cancelled", "params": {"requestId": 3}}]
        for line in lines:
            harness.send(line)
            self.assertEqual(editor.wait("notifications/cancelled"), line)
        editor.send({"jsonrpc": "2.0", "id": 3, "result": {"from": "editor"}})
        self.assertEqual(harness.wait(id=3)["result"], {"from": "editor"})

    def test_reconnect_an_initialize_answered_here_is_cancellable_until_sent(self):
        # Sol's Round 4: the writer stuck behind a call the editor does not read.
        harness, editor = self.ends()
        harness.send({"jsonrpc": "2.0", "id": 20, "method": "tools/call", "params": {"name": "t", "arguments": {"code": "x" * (1 << 21)}}})
        harness.send({"jsonrpc": "2.0", "id": "i", "method": "initialize",
                      "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t"}}})
        self.assertEqual(harness.wait(id="i", seconds=5)["result"]["serverInfo"]["name"], "Romacs")
        harness.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "i"}})
        time.sleep(.3)
        while editor.next(1) is not None:
            pass
        self.assertIn(20, [m.get("id") for m in editor.seen])
        self.assertNotIn("initialize", [m.get("method") for m in editor.seen])
        self.assertNotIn("notifications/cancelled", [m.get("method") for m in editor.seen])
        self.sockets[-1].close()
        back, _ = self.listener.accept()
        self.sockets.append(back)
        again = editor_end(back)
        again.wait("romacs/hello")
        again.quiet("initialize", 1)

    def test_reconnect_a_late_withdrawal_answer_is_its_own_call_s(self):
        # Sol's Round 5: call 1 answered before its withdrawal was, its id
        # reused by call 2.
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)
        harness.send({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "first"}})
        editor.wait("tools/call", 1)
        withdrawal = editor.wait("romacs/cancel", seconds=5)
        editor.send({"jsonrpc": "2.0", "id": 1, "result": {"from": "first"}})
        self.assertEqual(harness.wait(id=1)["result"], {"from": "first"})
        harness.send({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "second"}})
        self.assertEqual(editor.wait("tools/call", 1)["params"]["name"], "second")
        editor.send({"jsonrpc": "2.0", "id": withdrawal["id"], "result": {"cancelled": True}})
        self.assertIsNone(harness.next(.3))
        editor.send({"jsonrpc": "2.0", "id": 1, "result": {"from": "second"}})
        self.assertEqual(harness.wait(id=1)["result"], {"from": "second"})

    def test_reconnect_a_call_with_no_fresh_id_to_go_under_is_refused(self):
        # Sol's Round 5: 131072 bytes, compact, has no room for one.
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)
        self.withdrawn_running(harness, editor, [1])

        def request(pad):
            return json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "t", "pad": "x" * pad}},
                              separators=(",", ":")).encode()
        line = request(131072 - len(request(0)))
        self.assertEqual(len(line), 131072)
        harness.write(line + b"\n")
        self.assertEqual(harness.wait(id=1)["error"]["code"], -32600)
        editor.quiet("tools/call")

    def test_reconnect_an_offer_the_editor_refuses_as_framed_is_never_replayed(self):
        # Sol's Round 5: a CR before the LF.
        harness, editor = self.ends()
        offer = json.dumps({"jsonrpc": "2.0", "id": "i", "method": "initialize",
                            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t"}}})
        harness.write(offer.encode() + b"\r\n")
        editor.wait("initialize", "i")
        editor.send({"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "Parse error"}})
        harness.wait(seconds=2)
        self.sockets[-1].close()
        back, _ = self.listener.accept()
        self.sockets.append(back)
        again = editor_end(back)
        again.wait("romacs/hello")
        again.quiet("initialize", 1)

    def test_reconnect_a_line_the_editor_refuses_waits_on_nothing(self):
        # Sol's Round 6: a retired call's late result is no CRLF ping's,
        # and says nothing of the handshake.
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)
        self.withdrawn_running(harness, editor, [1])
        harness.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "ping"}).encode() + b"\r\n")
        editor.wait("ping", 1)
        editor.send({"jsonrpc": "2.0", "id": 1, "result": {"from": "the retired call"}})
        self.assertIsNone(harness.next(.5))
        self.assertEqual(self.local(harness, editor, 2)["error"]["code"], -32602)

    def test_reconnect_an_offer_under_an_id_the_editor_refuses_is_never_replayed(self):
        # Sol's Round 6.
        harness, editor = self.ends()
        harness.send({"jsonrpc": "2.0", "id": True, "method": "initialize",
                      "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t"}}})
        editor.wait("initialize", True)
        self.sockets[-1].close()
        back, _ = self.listener.accept()
        self.sockets.append(back)
        again = editor_end(back)
        again.wait("romacs/hello")
        again.quiet("initialize", 1)

    def test_reconnect_an_offer_under_a_float_id_is_never_replayed(self):
        # Sol's Round 7: 1e30 is a float to the editor, whatever it rounds to.
        harness, editor = self.ends()
        harness.write(b'{"jsonrpc":"2.0","id":1e30,"method":"initialize","params":{"protocolVersion":"2025-06-18",'
                      b'"capabilities":{},"clientInfo":{"name":"t"}}}\n')
        editor.wait("initialize", 1e30)
        self.sockets[-1].close()
        back, _ = self.listener.accept()
        self.sockets.append(back)
        again = editor_end(back)
        again.wait("romacs/hello")
        again.quiet("initialize", 1)

    def test_reconnect_ids_past_64_bits_are_calls_of_their_own(self):
        # Sol's Round 7: 2^64 and 2^64 + 1, both waiting, each answered with
        # its own reply, under the harness's ids and then under the relay's.
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)
        ids = [2**64, 2**64 + 1]

        def both(relayed):
            for id in ids:
                harness.send({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": str(id)}})
            asked = {editor.wait("tools/call")["params"]["name"]: editor.seen[-1]["id"] for _ in ids}
            self.assertEqual(sorted(asked), sorted(map(str, ids)))
            self.assertEqual(all(isinstance(wire, str) for wire in asked.values()), relayed, asked)
            for id in reversed(ids):
                editor.send({"jsonrpc": "2.0", "id": asked[str(id)], "result": {"from": str(id)}})
            answers = {answer["id"]: answer for answer in (harness.next(5), harness.next(5))}
            self.assertEqual({id: answers[id]["result"] for id in ids}, {id: {"from": str(id)} for id in ids})
        both(False)
        self.withdrawn_running(harness, editor, [1])
        both(True)
        self.assertIsNone(harness.next(.5))

    def test_reconnect_a_cancellation_and_a_withdrawal_name_ids_past_64_bits(self):
        # Sol's Round 7: the harness's cancellation and the relay's
        # withdrawal name the very call, its outcome its own id.
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)
        a, b = 2**64, 2**64 + 1
        for id in (a, b):
            harness.send({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "t"}})
            editor.wait("tools/call", id)
        harness.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": a}})
        self.assertEqual(editor.wait("notifications/cancelled")["params"]["requestId"], a)
        asked = editor.wait("romacs/cancel", seconds=5)
        self.assertEqual(asked["params"], {"id": b})
        editor.send({"jsonrpc": "2.0", "id": asked["id"], "result": {"cancelled": False}})
        self.assertIn(f"(request id {b})", harness.wait(id=b)["result"]["content"][0]["text"])
        editor.send({"jsonrpc": "2.0", "id": a, "result": {}})
        self.assertIsNone(harness.next(.5))

    def test_reconnect_an_id_past_a_float_s_range_waits_as_one_call(self):
        # An integer of 400 digits, which the editor reads whole.
        child, peer = self.relay()
        harness, editor = harness_end(child), editor_end(peer)
        id = int("9" * 400)
        harness.send({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "t"}})
        editor.wait("tools/call", id)
        harness.send({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "again"}})
        self.assertEqual(harness.wait(id=id)["error"]["code"], -32600)
        editor.send({"jsonrpc": "2.0", "id": id, "result": {"from": "first"}})
        self.assertEqual(harness.wait(id=id)["result"], {"from": "first"})
        editor.quiet("tools/call")

    def rewired_call(self, id):
        """A relay whose calls go under ids of its own, and call ID, sent:
        the ends, and the id the editor knows the call by."""
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)
        self.withdrawn_running(harness, editor, [1])
        harness.send({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "t"}})
        wire = editor.wait("tools/call")["id"]
        self.assertTrue(wire.startswith("romacs-relay-u-"), wire)
        return harness, editor, wire

    def again(self, harness, editor, id):
        """Call ID is waited on no longer: a call under it is the editor's."""
        harness.send({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "again"}})
        editor.send({"jsonrpc": "2.0", "id": editor.wait("tools/call")["id"], "result": {"from": "again"}})
        self.assertEqual(harness.wait(id=id)["result"], {"from": "again"})
        self.assertIsNone(harness.next(.5))

    def test_reconnect_a_cancellation_naming_an_id_past_a_float_s_range_cancels_it(self):
        # Sol's Round 8: 10^309, which the editor reads whole.
        huge = 10**309
        harness, editor, wire = self.rewired_call(huge)
        harness.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": huge, "reason": "x"}})
        self.assertEqual(editor.wait("notifications/cancelled")["params"], {"requestId": wire, "reason": "x"})
        editor.send({"jsonrpc": "2.0", "id": wire, "result": {"from": "cancelled"}})
        self.again(harness, editor, huge)

    def test_reconnect_a_reply_past_a_float_s_range_is_its_call_s(self):
        # Sol's Round 8: 10^309 in the result, as written, under the
        # harness's id.
        huge = 10**309
        harness, editor, wire = self.rewired_call(7)
        editor.send({"jsonrpc": "2.0", "id": wire, "result": {"n": huge}})
        self.assertEqual(harness.wait(id=7)["result"], {"n": huge})
        self.assertIn(str(huge).encode(), harness.raw[-1])
        self.again(harness, editor, 7)

    # Params the editor refuses as a parse error: a float past its range,
    # alone or as a duplicate key's first value (Sol's Rounds 9 and 10).
    UNPARSED = [b'"n":1e400', b'"n":1e400,"n":0']

    def test_reconnect_a_ping_with_a_float_past_its_range_is_the_editor_s(self):
        # Never a local pong: the editor's parse error.
        for pad in self.UNPARSED:
            with self.subTest(pad=pad):
                harness, editor = self.ends()
                editor.wait("romacs/hello")
                line = b'{"jsonrpc":"2.0","id":5,"method":"ping","params":' + json.dumps(MODERN)[:-1].encode() + b',' + pad + b'}}'
                harness.write(line + b"\n")
                editor.wait("ping")
                self.assertEqual(editor.raw[-1], line)
                editor.send({"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "Parse error"}})
                self.assertEqual(harness.wait()["error"]["code"], -32700)

    def test_reconnect_a_cancellation_with_a_float_past_its_range_cancels_nothing(self):
        # The editor's parse error; the call still waits.
        for pad in self.UNPARSED:
            with self.subTest(pad=pad):
                harness, editor, wire = self.rewired_call(3)
                line = b'{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3,' + pad + b'}}'
                harness.write(line + b"\n")
                editor.wait("notifications/cancelled")
                self.assertEqual(editor.raw[-1], line)
                editor.send({"jsonrpc": "2.0", "id": wire, "result": {"from": "the call"}})
                self.assertEqual(harness.wait(id=3)["result"], {"from": "the call"})
                self.again(harness, editor, 3)

    def test_reconnect_a_line_the_editor_cannot_parse_leaves_its_stage(self):
        # Sol's Round 10: refused before dispatch, it moves no handshake.
        for pad in self.UNPARSED:
            with self.subTest(pad=pad):
                harness, editor = self.ends()
                editor.wait("romacs/hello")
                unparsed = b'{"jsonrpc":"2.0","id":9,"method":"initialize","params":{' + pad + b'}}\n'
                harness.write(unparsed)
                editor.wait("initialize", 9)
                self.assertEqual(self.local(harness, editor, 1)["error"]["code"], -32602)
                self.offer(harness, editor)
                harness.write(unparsed)
                editor.wait("initialize", 9)
                self.assertEqual(self.local(harness, editor, 2)["error"]["code"], -32600)

    def test_reconnect_a_cancellation_rewritten_stays_within_the_frame_limit(self):
        # Sol's Round 9: a compact cancellation of 131072 bytes, its reason
        # the pad, under a wire id longer than the harness's.
        harness, editor, wire = self.rewired_call(1)
        line = lambda reason: json.dumps({"jsonrpc": "2.0", "method": "notifications/cancelled",
                                          "params": {"requestId": 1, "reason": reason}}, separators=(",", ":"))
        full = line("x" * (131072 - len(line(""))))
        self.assertEqual(len(full), 131072)
        harness.write(full.encode() + b"\n")
        self.assertEqual(editor.wait("notifications/cancelled")["params"], {"requestId": wire})
        self.assertLessEqual(len(editor.raw[-1]), 131072)
        editor.send({"jsonrpc": "2.0", "id": wire, "result": {"from": "cancelled"}})
        self.again(harness, editor, 1)

    def test_reconnect_the_relay_s_own_ids_are_its_own(self):
        harness, editor = self.ends()
        hello = editor.wait("romacs/hello")["id"]
        harness.send({"jsonrpc": "2.0", "id": hello, "method": "tools/list", "params": {}})
        self.assertEqual(harness.wait(id=hello)["error"]["message"], "Request ID is reserved by the relay")
        harness.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": hello}})
        editor.send({"jsonrpc": "2.0", "id": hello, "result": {}})
        self.assertIsNone(harness.next(.5))
        editor.quiet("tools/list")
        self.assertNotIn("notifications/cancelled", [m.get("method") for m in editor.seen])
        # Sol's Round 3: nor may it withdraw one of the relay's calls.
        harness.send({"jsonrpc": "2.0", "id": 5, "method": "romacs/cancel", "params": {"id": "romacs-relay-initialize-1"}})
        self.assertEqual(harness.wait(id=5)["error"]["code"], -32600)
        editor.quiet("romacs/cancel")

    def test_reconnect_a_line_with_a_cr_reaches_the_editor_as_written(self):
        # Sol's MCP3-05: the editor counts a CR toward its frame, and its
        # UTF-8 check refuses one at any length.
        harness, editor = self.ends()

        def ping(id, width):
            line = json.dumps({"jsonrpc": "2.0", "id": id, "method": "ping", "params": MODERN}).encode()
            return line + b" " * (width - len(line))
        for id, width in [(1, 131072), (2, 1000)]:
            harness.write(ping(id, width) + b"\r\n")
            self.assertEqual(editor.wait("ping", id)["id"], id)
            self.assertEqual(editor.raw[-1], ping(id, width) + b"\r")
        harness.write(ping(3, 131072) + b"\n")
        self.assertEqual(harness.wait(id=3)["result"], {"resultType": "complete"})
        editor.quiet("ping")

    def test_reconnect_a_sent_call_the_harness_cancels_is_no_longer_waited_on(self):
        # The editor never answers a cancelled call: the relay neither
        # withdraws it past the reply timeout nor answers it itself.
        child, peer = self.relay("1")
        harness, editor = harness_end(child), editor_end(peer)
        harness.send({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "t"}})
        editor.wait("tools/call", 9)
        harness.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 9}})
        editor.wait("notifications/cancelled")
        editor.quiet("romacs/cancel", 2.5)
        self.assertIsNone(harness.next(.2))

    def test_reconnect_a_last_line_with_no_lf_is_read(self):
        harness, editor = self.ends()
        harness.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": MODERN}).encode())
        self.children[-1].stdin.close()
        self.assertEqual(harness.wait(id=1)["result"], {"resultType": "complete"})

    def test_cli_requires_one_absolute_socket(self):
        for args in [["--socket", "relative"], ["--socket"], ["--server"], ["--server", "a/b"],
                     ["--socket", self.path, "--socket", self.path],
                     ["--socket", self.path, "--timeout-ms", "0"],
                     ["--socket", self.path, "--timeout-ms", "60001"],
                     ["--unknown"], ["--socket", self.path, "--start-editor"]]:
            p = subprocess.run([str(BINARY), *args], capture_output=True, timeout=2)
            self.assertEqual(p.returncode, 1)
            self.assertEqual(p.stdout, b"")
            self.assertIn(b"usage:", p.stderr)


SLOW_FIRST = (
    "Transport.test_reconnect_a_restart_under_way_holds_a_call_past_its_hold",
    "Transport.test_reconnect_with_no_restart_a_held_call_waits_its_hold_alone",
)


def _run_case(args):
    test_id, binary = args
    global BINARY
    BINARY = pathlib.Path(binary)
    suite = unittest.defaultTestLoader.loadTestsFromName(test_id, sys.modules[__name__])
    stream = io.StringIO()
    result = unittest.TextTestRunner(stream=stream, verbosity=2).run(suite)
    return test_id, result.wasSuccessful(), result.testsRun, len(result.skipped), stream.getvalue()


def _iter_case_ids(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from _iter_case_ids(item)
        else:
            yield f"{type(item).__name__}.{item._testMethodName}"


def _main():
    global BINARY
    argv = sys.argv[1:]
    serial = False
    jobs = None
    rest = []
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--serial":
            serial = True
        elif arg == "--jobs" and i + 1 < len(argv):
            i += 1
            jobs = max(1, int(argv[i]))
        elif BINARY is None and not arg.startswith("-"):
            BINARY = pathlib.Path(arg).resolve()
        else:
            rest.append(arg)
        i += 1
    if BINARY is None:
        raise SystemExit("usage: transport.py /path/to/romacs-mcp [--serial] [--jobs N] [unittest args...]")
    os.environ["ROMACS_MCP_TEST_BINARY"] = str(BINARY)
    if serial or rest:
        unittest.main(argv=[sys.argv[0], *rest], verbosity=2)
        return
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    cases = list(_iter_case_ids(suite))
    priority = {name: idx for idx, name in enumerate(SLOW_FIRST)}
    cases.sort(key=lambda name: (priority.get(name, len(SLOW_FIRST)), name))
    workers = jobs or min(8, os.cpu_count() or 4)
    started = time.monotonic()
    total_run = total_skipped = 0
    failures = []
    with concurrent.futures.ProcessPoolExecutor(max_workers=workers) as pool:
        for test_id, ok, ran, skipped, output in pool.map(_run_case, [(c, str(BINARY)) for c in cases]):
            total_run += ran
            total_skipped += skipped
            if not ok or ran != 1:
                failures.append((test_id, output))
    elapsed = time.monotonic() - started
    for test_id, output in failures:
        sys.stderr.write(f"\n=== FAIL {test_id} ===\n{output}\n")
    if total_skipped:
        sys.stderr.write(f"Ran {total_run} tests in {elapsed:.3f}s (skipped={total_skipped})\n")
    else:
        sys.stderr.write(f"Ran {total_run} tests in {elapsed:.3f}s ({workers} workers)\n")
    if failures or total_run == 0 or total_skipped:
        sys.stderr.write(f"FAILED (failures={len(failures)})\n")
        raise SystemExit(1)
    sys.stderr.write("OK\n")


if __name__ == "__main__":
    _main()
