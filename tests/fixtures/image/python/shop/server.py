import os
import signal
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import numpy

from shop import _fast


class Shop(BaseHTTPRequestHandler):
    def do_GET(self):
        text = f"Ada's shop, uid={os.getuid()} pid={os.getpid()} cwd={os.getcwd()}\n"
        if self.path == "/c":
            text = f"c={_fast.answer()} numpy={numpy.array([1, 2, 3]).sum()}\n"
        self.send_response(200)
        self.end_headers()
        self.wfile.write(text.encode())


def main():
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    ThreadingHTTPServer(("", 8080), Shop).serve_forever()
