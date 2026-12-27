import os
import signal
import sys
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Shop(BaseHTTPRequestHandler):
    def do_GET(self):
        text = f"Ada's shop, uid={os.getuid()} pid={os.getpid()} cwd={os.getcwd()}\n"
        if self.path == "/tls":
            text = urllib.request.urlopen("https://cache.nixos.org/nix-cache-info").read().decode()
        self.send_response(200)
        self.end_headers()
        self.wfile.write(text.encode())


signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
ThreadingHTTPServer(("", 8080), Shop).serve_forever()
