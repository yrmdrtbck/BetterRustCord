#!/usr/bin/env python3
"""Run the Rust inline-video regression against a local HTTP media fixture."""
import http.server
import os
import re
import subprocess
import sys
import tempfile
import threading
from pathlib import Path
from typing import cast


class FixtureServer(http.server.ThreadingHTTPServer):
    payload: bytes


class MediaServer(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != '/video.mp4?ex=offline&hm=fixture':
            self.send_error(404)
            return
        payload = cast(FixtureServer, self.server).payload
        requested_range = self.headers.get('Range')
        lo, hi = 0, len(payload) - 1
        if requested_range:
            match = re.fullmatch(r'bytes=(\d+)-(\d*)', requested_range)
            if not match or int(match[1]) > hi:
                self.send_error(416)
                return
            lo = int(match[1])
            hi = min(hi, int(match[2])) if match[2] else hi
            if lo > hi:
                self.send_error(416)
                return
        self.send_response(206 if requested_range else 200)
        self.send_header('Content-Type', 'video/mp4')
        self.send_header('Accept-Ranges', 'bytes')
        self.send_header('Content-Length', str(hi - lo + 1))
        if requested_range:
            self.send_header('Content-Range', f'bytes {lo}-{hi}/{len(payload)}')
        self.end_headers()
        try:
            self.wfile.write(payload[lo:hi + 1])
        except (BrokenPipeError, ConnectionResetError):
            pass


def main():
    with tempfile.TemporaryDirectory(prefix='rustcord-inline-video-') as tmp:
        fixture = Path(tmp) / 'video.mp4'
        subprocess.run([
            'ffmpeg', '-hide_banner', '-loglevel', 'error', '-f', 'lavfi',
            '-i', 'testsrc2=size=160x90:rate=24', '-f', 'lavfi',
            '-i', 'sine=frequency=440:sample_rate=48000', '-t', '4',
            '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-c:a', 'aac',
            '-movflags', '+faststart', str(fixture),
        ], check=True)
        with FixtureServer(('127.0.0.1', 0), MediaServer) as server:
            server.payload = fixture.read_bytes()
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                url = f'http://127.0.0.1:{server.server_port}/video.mp4?ex=offline&hm=fixture'
                command = sys.argv[1:] or [
                    'cargo', 'test', '--locked', '-p', 'rustcord',
                    'linux_inline_player_decodes_http_video', '--', '--ignored', '--nocapture',
                ]
                return subprocess.call(command, env={
                    **os.environ, 'RUSTCORD_TEST_VIDEO_URL': url,
                    'NO_PROXY': '127.0.0.1', 'no_proxy': '127.0.0.1',
                    'XDG_CACHE_HOME': tmp, 'XDG_CONFIG_HOME': tmp,
                })
            finally:
                server.shutdown()
                thread.join()


if __name__ == '__main__':
    raise SystemExit(main())
