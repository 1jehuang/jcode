"""Drop only an upgraded worker transport while the provider is busy."""
import contextlib
import select
import socket
import socketserver
import threading
import time


class CutWorker(socketserver.ThreadingTCPServer):
    daemon_threads = True

    def __init__(self, address, outage=0):
        self.outage = outage
        self.reopen_at = None
        self.rejected = 0
        self.gateway = address
        self.worker = None
        self.repairs = 0
        self.lock = threading.Lock()
        super().__init__(('127.0.0.1', 0), Relay)
        self.url = 'http://127.0.0.1:' + str(self.server_address[1])
        threading.Thread(target=self.serve_forever, daemon=True).start()

    def interrupt(self):
        with self.lock:
            assert self.worker is not None, 'no upgraded worker'
            self.reopen_at = time.monotonic() + self.outage
            for peer in self.worker:
                with contextlib.suppress(OSError):
                    peer.shutdown(socket.SHUT_RDWR)
            self.worker = None

    def close(self):
        self.shutdown()
        self.server_close()


class Relay(socketserver.BaseRequestHandler):
    def handle(self):
        client = self.request
        with contextlib.suppress(OSError), socket.create_connection(self.server.gateway, 10) as host:
            headers = b''
            while b'\r\n\r\n' not in headers:
                data = client.recv(8192)
                if not data or len(headers) > 65536:
                    return
                headers += data
            head = headers.split(b'\r\n\r\n', 1)[0].lower()
            if head.split(b'\r\n', 1)[0].endswith(b'/worker http/1.1'):
                with self.server.lock:
                    if self.server.reopen_at is not None:
                        assert b'\r\nx-jcode-turn-id:' in head, 'ordinary replacement after disconnect'
                        if time.monotonic() < self.server.reopen_at:
                            self.server.rejected += 1
                            client.sendall(b'HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
                            return
                        self.server.repairs += 1
                    self.server.worker = client, host
            host.sendall(headers)
            while True:
                ready, _, _ = select.select([client, host], [], [], 60)
                if not ready:
                    return
                for peer in ready:
                    data = peer.recv(65536)
                    if not data:
                        return
                    (client if peer is host else host).sendall(data)
