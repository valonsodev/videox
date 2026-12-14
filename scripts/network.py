"""Exercise VOD and a moving live window on loopback, without public URLs."""
import functools
from http.server import ThreadingHTTPServer, SimpleHTTPRequestHandler
import os
from pathlib import Path
import subprocess
import threading
import time

root = Path(__file__).resolve().parents[1]
folder = root / 'fixtures' / 'hls'
start = time.monotonic()

class Hls(SimpleHTTPRequestHandler):
    def send_playlist(self, data):
        data = data.encode()
        self.send_response(200)
        self.send_header('Content-type','application/vnd.apple.mpegurl')
        self.send_header('Content-Length',str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path.startswith('/protected/'):
            if self.headers.get('X-Preview') != 'allowed':
                self.send_error(403)
                return
            self.path = self.path.removeprefix('/protected')
            if self.path == '/movie.mp4':
                data = (folder/'norange.mp4').read_bytes()
                offset = int(self.headers.get('Range','bytes=0-')[6:].split('-')[0])
                self.send_response(206)
                self.send_header('Content-type','video/mp4')
                self.send_header('Accept-Ranges','bytes')
                self.send_header('Content-Range',f'bytes {offset}-{len(data)-1}/{len(data)}')
                self.send_header('Content-Length',str(len(data)-offset))
                self.end_headers()
                self.wfile.write(data[offset:])
                return
        if self.path=='/live.m3u8':
            self.send_playlist((folder/'master.m3u8').read_text().replace('variant','live'))
        elif self.path in ('/live0.m3u8','/live1.m3u8'):
            variant=self.path[5]
            first=min(int(time.monotonic()-start),6)
            data=f'#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n'
            for i in range(first,first+6):
                data+=f'#EXTINF:1.0,\nvariant{variant}{i}.ts\n'
            self.send_playlist(data)
        else:
            super().do_GET()

subprocess.run(['ffmpeg','-v','error','-y','-i','variant0.m3u8','-t','3',
                '-c','copy','-movflags','+faststart','norange.mp4'], cwd=folder, check=True)

with ThreadingHTTPServer(('127.0.0.1',0),functools.partial(Hls,directory=folder)) as server:
    threading.Thread(target=server.serve_forever,daemon=True).start()
    try:
        base = f'http://127.0.0.1:{server.server_port}'
        subprocess.run(['cargo','test','--locked','-p','wgpu-video','--test','thumbnail','thumbnail_network','--','--ignored'],
            cwd=root,env=dict(os.environ,VIDEO_TEST_THUMBNAIL=base),check=True,timeout=60)
        for name,case in [('master.m3u8','hls'),('norange.mp4','no_range'),('live.m3u8','live_window')]:
            url=f'http://127.0.0.1:{server.server_port}/{name}'
            start=time.monotonic()
            subprocess.run(['cargo','test','--locked','-p','wgpu-video','--test','play',case,'--','--ignored'],
                cwd=root,env=dict(os.environ,VIDEO_TEST_HLS=url),check=True,timeout=60)
    finally:
        server.shutdown()
