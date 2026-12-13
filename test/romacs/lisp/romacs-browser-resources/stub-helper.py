#!/usr/bin/env python3
"""A stand-in for the browser helper (romacs-browser), for romacs-browser-tests.el.

It speaks the control records of crates/romacs-browser-proto/src/lib.rs on
the socket --control-fd names, with no CEF: a page's load reads a file://
URL's <title>, `Runtime.evaluate' answers "1+1" with 2 and never answers a
promise it is told to await, a reload loads the page's URL again, a move
to a new fragment ends at once with no load, `Stub.crash' says the
page's renderer crashed, `Stub.exit' ends it at once, as a crash would,
and `Stub.hang-up' closes its socket and lingers three seconds before it
exits, as a helper slow to die does.  `Stub.confirm' asks a script's
confirm (Sure?) and, like the real one, answers its call never;
`Stub.download' asks where to save download 7 (data.bin), answers its
call, and says the download completed at /tmp/data.bin.  `Stub.popup'
opens a page of the page's own, as `window.open' does, at its params'
:url (the page's own when they give none), with the disposition
`Stub.popup-tab' names instead (a foreground tab), and answers with its
id, counted past the base `PopupIds' gave; `Stub.close-self' closes the
page, as its `window.close()' does, saying it closed itself.  Its hello is the session's own, echoed, so it
needs no copy of the framing hash.  Started with --frames-fd it wants the
display (`Display') first, as the helper does, and writes on the frame socket
the line "display NODE FOURCC:MODIFIER ..." it was told, and its CEF version
says so ("0.0.0+stub-framed"); started with neither that nor --headless, it
exits.

What it finds in the directory it runs from (the staged runtime, whose files
are links to the runtime's) changes how it starts: STUB-ABI exits as a
mismatched libcef does, STUB-LOCKED as a locked profile does unless the
profile is temporary, and STUB-SLOW takes two seconds to be ready.

With STUB-LOG there, holding a file's name, it appends to that file a
line for each open, resize, hidden, focus and mouse request: `open PAGE
WIDTH HEIGHT SCALE', `resize PAGE WIDTH HEIGHT SCALE', `hidden PAGE 0|1',
`focus PAGE 0|1', `mouse PAGE ACTION X Y' (ACTION move, down, up, wheel
or leave); and for each prompt's answer and each download action, `answer
PROMPT 0|1 VALUE...' and `download ID ACTION'.
"""
import json
import os
import re
import signal
import struct
import sys
import time
import urllib.parse

CLASS = 3
OPEN, NAVIGATE, GO, RESIZE, HIDDEN, FOCUS, CALL, CLOSE, SHUTDOWN = range(1, 10)
DISPLAY = 10
MOUSE = 13
PROMPT_REPLY, DOWNLOAD, POPUP_IDS = 14, 15, 16
READY, STATE, EVENT, REPLY, CLOSED = range(20, 25)
PROMPT, PROMPT_GONE, DOWNLOAD_STATE, POPUP_OPENED = 25, 26, 27, 28
POPUP_BASE = 1 << 32
POPUPS = [POPUP_BASE, 0]
PAGES = {}
DOWNLOAD_ACTIONS = {0: 'cancel', 1: 'pause', 2: 'resume'}
PROMPTS = [0]
LOAD_FINISHED, LOAD_FAILED, CRASHED = 0, 1, 2
RELOAD = 2
MOUSE_ACTIONS = {0: 'move', 1: 'down', 2: 'up', 3: 'wheel', 4: 'leave'}


def u8(v): return struct.pack('<B', v)
def u16(v): return struct.pack('<H', v)
def u32(v): return struct.pack('<I', v)
def u64(v): return struct.pack('<Q', v)
def i64(v): return struct.pack('<q', v)
def text(s):
    b = s.encode()
    return u32(len(b)) + b


class Reader:
    def __init__(self, data): self.data, self.at = data, 0
    def take(self, n):
        chunk = self.data[self.at:self.at + n]
        self.at += n
        return chunk
    def u8(self): return self.take(1)[0]
    def u16(self): return struct.unpack('<H', self.take(2))[0]
    def u32(self): return struct.unpack('<I', self.take(4))[0]
    def i32(self): return struct.unpack('<i', self.take(4))[0]
    def u64(self): return struct.unpack('<Q', self.take(8))[0]
    def f32(self): return struct.unpack('<f', self.take(4))[0]
    def str(self):
        n = struct.unpack('<I', self.take(4))[0]
        return self.take(n).decode()


def record(sock, cls, kind, payload, seq=[0]):
    seq[0] += 1
    os.write(sock, u64(seq[0]) + struct.pack('<HHI', cls, kind, len(payload)) + payload)


def records(sock):
    buf = b''
    while True:
        while len(buf) >= 16:
            _, cls, kind, n = struct.unpack('<QHHI', buf[:16])
            if len(buf) < 16 + n:
                break
            yield cls, kind, buf[16:16 + n]
            buf = buf[16 + n:]
        chunk = os.read(sock, 65536)
        if not chunk:
            return
        buf += chunk


def title_of(url):
    if url.startswith('file://'):
        try:
            with open(urllib.parse.unquote(document(url)[7:]), encoding='utf-8') as f:
                found = re.search(r'<title>(.*?)</title>', f.read(), re.S)
            return found.group(1) if found else ''
        except OSError:
            return ''
    return url


def state(sock, page, url, title, loading):
    flags = 1 if loading else 0
    record(sock, CLASS, STATE, u64(page) + text(url) + text(title) + struct.pack('<f', 1.0 if not loading else 0.1) + u8(flags))


def failure(url):
    """CEF's error code for a load of URL that fails before it commits:
    a missing file, a refused connection, a name that does not resolve."""
    if url.startswith('file://') and not os.path.exists(urllib.parse.unquote(url[7:])):
        return -6
    if url.startswith('http://127.0.0.1:1/'):
        return -102
    if '.invalid' in url:
        return -105
    return None


def document(url):
    return url.split('#', 1)[0]


def load(sock, page, url, serial, before=None):
    """Load URL in PAGE as the helper does: its states, the final one,
    then the end event echoing the load's SERIAL.  A move within the
    document BEFORE was at (a new fragment) loads nothing: it ends at once."""
    if before is not None and '#' in url and document(url) == document(before):
        state(sock, page, url, title_of(document(url)), False)
        record(sock, CLASS, EVENT, u64(page) + u8(LOAD_FINISHED) + i64(0) + u32(serial))
        return
    code = failure(url)
    if code is not None:
        state(sock, page, url, '', True)
        state(sock, page, url, '', False)
        record(sock, CLASS, EVENT, u64(page) + u8(LOAD_FAILED) + i64(code) + u32(serial))
        return
    state(sock, page, url, '', True)
    state(sock, page, url, title_of(url), True)
    state(sock, page, url, title_of(url), False)
    record(sock, CLASS, EVENT, u64(page) + u8(LOAD_FINISHED) + i64(200) + u32(serial))


def call(sock, page, request, method, params):
    if method == 'Stub.exit':
        os._exit(1)
    if method == 'Stub.stderr':
        print(params, file=sys.stderr, flush=True)
        record(sock, CLASS, REPLY, u64(request) + u8(1) + text('{}'))
        return
    if method == 'Stub.sigterm':
        os.kill(os.getpid(), signal.SIGTERM)
        return
    if method == 'Stub.crash':
        record(sock, CLASS, EVENT, u64(page) + u8(CRASHED) + i64(9) + u32(0))
        record(sock, CLASS, REPLY, u64(request) + u8(1) + text('{}'))
        return
    if method == 'Stub.hang-up':
        os.close(sock)
        time.sleep(3)
        os._exit(0)
    if method in ('Stub.confirm', 'Stub.download'):
        ask(sock, page, request, method)
        return
    if method in ('Stub.popup', 'Stub.popup-tab'):
        url = json.loads(params or '{}').get('url') or PAGES.get(page, '')
        popup(sock, page, request, url, method == 'Stub.popup-tab')
        return
    if method == 'Stub.close-self':
        record(sock, CLASS, REPLY, u64(request) + u8(1) + text('{}'))
        PAGES.pop(page, None)
        record(sock, CLASS, CLOSED, u64(page) + u8(1))
        return
    if method == 'Runtime.evaluate' and 'new Promise' in params:
        return
    if method == 'Runtime.evaluate' and '1+1' in params.replace(' ', ''):
        record(sock, CLASS, REPLY, u64(request) + u8(1) + text('{"result":{"type":"number","value":2,"description":"2"}}'))
        return
    record(sock, CLASS, REPLY, u64(request) + u8(0) + text(f"'{method}' wasn't found"))


def ask(sock, page, request, method):
    """Push the prompt METHOD names; a download's call is answered and its
    download said complete."""
    PROMPTS[0] += 1
    head = u64(page) + u64(PROMPTS[0])
    if method == 'Stub.confirm':
        record(sock, CLASS, PROMPT, head + u8(0) + u8(1) + text('file://') + text('Sure?') + text(''))
        return
    record(sock, CLASS, PROMPT, head + u8(5) + u32(7) + text('http://h/data.bin') + text('data.bin') + text('application/octet-stream') + i64(7))
    record(sock, CLASS, REPLY, u64(request) + u8(1) + text('{}'))
    done = u32(7) + text('http://h/data.bin') + text('/tmp/data.bin') + i64(7) + i64(7) + i64(0) + u8(2)
    record(sock, CLASS, DOWNLOAD_STATE, u64(page) + done)


def popup(sock, opener, request, url, tab):
    """OPENER opens a page of its own at URL, as a popup or a foreground
    TAB, which loads; the call's answer is its id."""
    POPUPS[1] += 1
    page = POPUPS[0] + POPUPS[1]
    PAGES[page] = url
    record(sock, CLASS, POPUP_OPENED, u64(opener) + u64(page) + text(url) + u8(1 if tab else 0))
    load(sock, page, url, 1)
    record(sock, CLASS, REPLY, u64(request) + u8(1) + text(f'{{"page":{page}}}'))


LOG = []


def log(line):
    path = LOG[0] if LOG else None
    if path:
        with open(path, 'a', encoding='utf-8') as f:
            f.write(line + '\n')


def serve(sock):
    pages = PAGES
    for cls, kind, payload in records(sock):
        r = Reader(payload)
        if kind == OPEN:
            page, url = r.u64(), r.str()
            log(f'open {page} {r.u32()} {r.u32()} {r.f32():g}')
            r.take(1)  # hidden
            pages[page] = url
            load(sock, page, url, r.u32())
        elif kind == NAVIGATE:
            page, url = r.u64(), r.str()
            before, pages[page] = pages.get(page), url
            load(sock, page, url, r.u32(), before)
        elif kind == GO:
            page, how, serial = r.u64(), r.u8(), r.u32()
            if how == RELOAD and page in pages:
                load(sock, page, pages[page], serial)
        elif kind == CALL:
            page, request, method, params = r.u64(), r.u64(), r.str(), r.str()
            call(sock, page, request, method, params)
        elif kind == RESIZE:
            log(f'resize {r.u64()} {r.u32()} {r.u32()} {r.f32():g}')
        elif kind == HIDDEN:
            log(f'hidden {r.u64()} {r.u8()}')
        elif kind == FOCUS:
            log(f'focus {r.u64()} {r.u8()}')
        elif kind == MOUSE:
            page, action = r.u64(), MOUSE_ACTIONS.get(r.u8(), '?')
            if action in ('down', 'up'):
                r.take(2)
            elif action == 'wheel':
                r.take(8)
            log(f'mouse {page} {action} {r.i32()} {r.i32()}')
        elif kind == PROMPT_REPLY:
            prompt, ok, count = r.u64(), r.u8(), r.u16()
            log(' '.join([f'answer {prompt} {ok}'] + [r.str() for _ in range(count)]))
        elif kind == DOWNLOAD:
            download = r.u32()
            log(f'download {download} {DOWNLOAD_ACTIONS.get(r.u8(), "?")}')
        elif kind == CLOSE:
            page = r.u64()
            pages.pop(page, None)
            record(sock, CLASS, CLOSED, u64(page) + u8(0))
        elif kind == POPUP_IDS:
            POPUPS[:] = [r.u64(), 0]
        elif kind == SHUTDOWN:
            return


def show_display(sock, frames):
    """Read the session's `Display', which comes first, and write it on FRAMES."""
    _, kind, payload = next(records(sock))
    if kind != DISPLAY:
        print(f'display-missing: request {kind} before the display', file=sys.stderr)
        sys.exit(2)
    r = Reader(payload)
    node, count = r.u64(), r.u32()
    formats = ' '.join(f'{r.u32():#x}:{r.u64():#x}' for _ in range(count))
    os.write(frames, f'display {node} {formats}\n'.encode())


def runtime_home(here):
    """Where the staged runtime's files, and so the test's marks, are:
    beside the helper on Linux, in the bundle's framework on macOS."""
    framework = os.path.join(here, '..', 'Frameworks', 'Chromium Embedded Framework.framework')
    return framework if os.path.isdir(framework) else here


def main():
    args = sys.argv[1:]
    sock = int(args[args.index('--control-fd') + 1])
    profile = args[args.index('--profile') + 1]
    here = runtime_home(os.path.dirname(os.path.abspath(sys.argv[0])))
    if os.path.exists(os.path.join(here, 'STUB-ABI')):
        print('cef_api_hash(15100) is NULL: libcef 0.0 does not serve API 15100', file=sys.stderr)
        sys.exit(3)
    if os.path.exists(os.path.join(here, 'STUB-LOG')):
        with open(os.path.join(here, 'STUB-LOG'), encoding='utf-8') as f:
            LOG.append(f.read().strip())
    hello = next(records(sock))
    record(sock, hello[0], hello[1], hello[2])
    if os.path.exists(os.path.join(here, 'STUB-LOCKED')) and 'romacs-browser-' not in os.path.basename(profile.rstrip('/')):
        print(f'profile-locked: {profile}', file=sys.stderr)
        sys.exit(4)
    if os.path.exists(os.path.join(here, 'STUB-SLOW')):
        time.sleep(2)
    if '--frames-fd' in args:
        show_display(sock, int(args[args.index('--frames-fd') + 1]))
    elif '--headless' not in args:
        print('neither --headless nor --frames-fd', file=sys.stderr)
        sys.exit(2)
    version = '0.0.0+stub-framed' if '--frames-fd' in args else '0.0.0+stub'
    record(sock, CLASS, READY, text(version) + text('0.0.0.0') + u32(15100))
    serve(sock)


main()
