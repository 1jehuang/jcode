"""One disposable Kitty screen, one real TUI. Launched inside an offline namespace."""
import errno
import fcntl
import hashlib
import json
import os
import pty
import re
import select
import signal
import socket
import struct
import subprocess
import sys
import termios
import time
from itertools import groupby
from pathlib import Path

from PIL import Image

DPI = 192
SESSION = 'session_wren_001'


class Terminal:
    def __init__(self, root, cols, rows, master, full=False):
        sys.path.insert(0, str(root))
        from kitty import fast_data_types as native
        from kitty.config import load_config
        from kitty.fonts.render import set_font_family
        from kitty.main import load_all_shaders
        from kitty.window import Window

        if Path(native.__file__).resolve().parent != root / 'kitty' or not hasattr(native, 'headless_cell_size'):
            raise RuntimeError('Build the pinned offscreen fork with build-kitty.sh first')
        # Use a high-contrast ANSI red on the dark terminal background.
        palette = ('color1 #ff8395', 'color9 #ff8395') if full else ()
        opts = load_config(overrides=(
            *palette, 'font_family Noto Sans Mono', 'font_size 12', 'background #11151c',
            'foreground #e4e9ef', 'color8 #9baabe', 'dim_opacity 0.85',
            'text_fg_override_threshold 6.5 ratio', 'cursor_blink_interval 0', 'enable_audio_bell no',
        ))
        native.set_options(opts, True, False, False)
        set_font_family(opts, add_builtin_nerd_font=True, threaded=False)
        self.cell = native.headless_cell_size(DPI)
        self.master = master
        self.screen = native.Screen(self, rows, cols, 0, *self.cell, 0, self)
        self.screen.track_activity = False
        # Use Kitty's own DA and OSC responses, including the configured palette.
        for method in ('on_da1', 'report_color', 'set_dynamic_color', 'set_color_table_color'):
            setattr(self, method, getattr(Window, method).__get__(self))
        self.render = lambda: native.render_screen_headless(
            str(root / 'kitty/opengl.so'), self.screen, load_all_shaders, cols, rows, DPI, DPI)

    def write(self, data):
        remaining = memoryview(data)
        while remaining:
            remaining = remaining[os.write(self.master, remaining):]

    def title_changed(self, *args):
        pass  # No OS window, title or desktop notifications.

    def icon_changed(self, *args):
        pass

    def feed(self, chunk):
        data = memoryview(chunk)
        while data:
            buf = self.screen.test_create_write_buffer()
            n = self.screen.test_commit_write_buffer(data[:len(buf)], buf)
            if not n:
                raise RuntimeError('Kitty parser stalled')
            self.screen.test_parse_written_data()
            data = data[n:]

    def lines(self):
        return [str(self.screen.line(y)).rstrip() for y in range(self.screen.lines)]

    def snapshot(self, dest):
        rgba, w, h = self.render()
        if (w, h) != (self.screen.columns * self.cell[0], self.screen.lines * self.cell[1]):
            raise RuntimeError('PTY and Kitty geometry differ')
        Image.frombytes('RGBA', (w, h), rgba).convert('RGB').save(dest)


class Session:
    """Reply to the native client's JSONL bootstrap. All view logic runs in Jcode."""

    def __init__(self, terminal, listener, scene):
        self.term = terminal
        self.listener = listener
        self.scene = scene
        self.clients = {}
        self.client = None
        self.requests = []

    def request(self, conn, req):
        kind = req['type']
        self.requests.append(kind)
        if kind == 'ping':
            self.send({'type': 'pong', 'id': req['id']}, conn=conn)
        elif kind == 'subscribe':
            self.send({'type': 'session', 'session_id': SESSION}, conn=conn)
        elif kind == 'get_history':
            self.client = conn
            self.send({'provider_name': 'openai', 'provider_model': 'gpt-5.4',
                       'server_name': 'atlas', 'messages': [], 'client_count': 1,
                       **self.scene['history'], 'type': 'history', 'session_id': SESSION, 'id': req['id']})

    def send(self, *events, conn=None):
        # Keep an already-complete receipt in one JSONL write. A scheduler
        # yield between ToolExec and ToolDone invents client-side latency.
        (conn or self.client).sendall(b''.join(json.dumps(e).encode() + b'\n' for e in events))

    def pump(self, timeout):
        ready, _, _ = select.select([self.term.master, self.listener, *self.clients], [], [], timeout)
        for fd in ready:
            if fd == self.term.master:
                try:
                    data = os.read(fd, 65536)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    data = b''
                if not data:
                    raise RuntimeError('Jcode exited before capture:\n' + '\n'.join(self.term.lines()))
                self.term.feed(data)
            elif fd == self.listener:
                conn, _ = fd.accept()
                self.clients[conn] = b''
            else:
                data = fd.recv(65536)
                if not data:
                    self.clients.pop(fd)
                    fd.close()
                    if fd == self.client:
                        raise RuntimeError('TUI disconnected from fixture')
                    continue
                lines = (self.clients[fd] + data).split(b'\n')
                self.clients[fd] = lines.pop()
                for line in lines:
                    self.request(fd, json.loads(line))

    def wait(self, pattern, settle=0.1):
        deadline = time.monotonic() + 8
        since = None
        while time.monotonic() < deadline:
            self.pump(0.02)
            view = '\n'.join(self.term.lines())
            if self.client is not None and re.search(pattern, view, re.MULTILINE):
                since = since or time.monotonic()
                if time.monotonic() - since >= settle:
                    return
            else:
                since = None
        raise TimeoutError(f'Waiting for {pattern!r}, requests: {self.requests[-12:]}\n{view}')

    def play(self, side):
        self.wait(self.scene['ready'])
        for server, group in groupby(self.scene.get('steps', []), key=lambda step: 'event' in step):
            if server:
                self.send(*(step['event'] for step in group))
                continue
            for step in group:
                match step:
                    case {'keys': text}:
                        self.term.write(text.encode())
                    case {'wait': pattern}:
                        self.wait(pattern)
                    case _:
                        raise ValueError(f'Unknown scene step: {step}')
        self.wait(self.scene['expect'][side], 0.25)
        if 'capture_when' in self.scene:
            # Synchronize to a real animation phase; never repaint or mask it.
            self.wait(self.scene['capture_when'], settle=0)


def controlling_terminal():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


def capture(kitty_root, binary, scene, side, dest):
    work = Path.cwd()
    for name in ('home', 'data', 'tmp', 'runtime', 'project'):
        (work / name).mkdir(mode=0o700, exist_ok=True)
    os.chmod(work / 'runtime', 0o700)
    (work / 'data/setup_hints.json').write_text(json.dumps({'launch_count': 10, 'onboarding_start_choice_shown': True}))
    (work / 'data/no_telemetry').touch()
    display = ['[display]', 'prompt_entry_animation = false', 'keybinding_hints = false', 'auto_server_reload = false']
    if scene.get('queue_mode'):
        display.append('queue_mode = true')
    (work / 'data/config.toml').write_text('\n'.join(display) + '\n')
    sock = str(work / 'runtime/jcode.sock')
    env = {
        'PATH': os.defpath, 'LANG': 'C.UTF-8', 'TZ': 'UTC', 'SHELL': '/bin/sh',
        'TERM': 'xterm-kitty', 'COLORTERM': 'truecolor', 'KITTY_WINDOW_ID': '1',
        'HOME': str(work / 'home'), 'JCODE_HOME': str(work / 'data'), 'TMPDIR': str(work / 'tmp'),
        'XDG_RUNTIME_DIR': str(work / 'runtime'), 'JCODE_RUNTIME_DIR': str(work / 'runtime'),
        'JCODE_SOCKET': sock, 'JCODE_TEST_SESSION': '1', 'JCODE_NO_TELEMETRY': '1',
        'JCODE_NO_AUTO_UPDATE': '1', 'JCODE_MEMORY_ENABLED': '0', 'JCODE_MEMORY_SIDECAR_ENABLED': '0',
        'OPENAI_API_KEY': 'offline-visual-fixture',
    }
    with open(binary, 'rb') as f:
        digest = hashlib.file_digest(f, 'sha256').hexdigest()
    version = subprocess.check_output([binary, '--version'], env=env, timeout=5, text=True).strip()
    match = re.fullmatch(r'jcode ' + re.escape(scene[side]) + r'(?: \(([a-f0-9]+)\))?', version)
    if not match:
        raise ValueError(f'Expected {scene[side]} for {side}, got {version!r}')
    project = work / 'project'
    if 'focus' in scene:
        # Keep the performance badge independent of the host's current load.
        env['JCODE_PERF_TIER'] = 'full'
        # Give both TUIs a real, empty ~/atlas under their disposable HOME.
        project = work / 'home/atlas'
        project.mkdir()
        # A returning user has already seen this build's unrelated Updates.
        if match[1]:
            (work / 'home/.jcode').mkdir(exist_ok=True)
            (work / 'home/.jcode/last_seen_changelog').write_text(match[1])
    cols, rows = scene['size']
    if not (20 <= cols <= 240 and 6 <= rows <= 120):
        raise ValueError('Invalid scene geometry')
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(sock)
        listener.listen()
        master, slave = pty.openpty()
        try:
            term = Terminal(kitty_root, cols, rows, master, full='focus' in scene)
            px, py = term.cell
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', rows, cols, cols*px, rows*py))
            args = [binary, '--no-update', '--no-selfdev', '--no-serverless', '--socket', sock]
            # This standalone capture process is single-threaded. The child
            # must own the PTY before exec so Jcode can open /dev/tty.
            proc = subprocess.Popen(args, cwd=project, env=env, stdin=slave, stdout=slave,
                                    stderr=slave, preexec_fn=controlling_terminal)  # noqa: PLW1509
        finally:
            os.close(slave)
        session = Session(term, listener, scene)
        try:
            session.play(side)
            if not os.path.samefile(binary, f'/proc/{proc.pid}/exe'):
                raise RuntimeError('Jcode re-executed a different binary')
            term.snapshot(dest)
            return {'lines': term.lines(), 'cell': term.cell, 'version': version, 'sha256': digest}
        finally:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGKILL)
            proc.wait(timeout=5)
            for conn in session.clients:
                conn.close()
            os.close(master)


if __name__ == '__main__':
    if os.getpid() != 1:
        raise SystemExit('Use render.py to start the offline capture namespace')
    root, exe, side, png = sys.argv[1:]
    print(json.dumps(capture(Path(root), exe, json.load(sys.stdin), side, png)))
