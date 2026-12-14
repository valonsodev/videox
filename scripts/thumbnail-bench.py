"""Run each CPU thumbnail workload in a separate process on Linux."""
from pathlib import Path
import os
import subprocess
import sys
import tempfile

os.chdir(Path(__file__).resolve().parents[1])
clip = sys.argv[1] if len(sys.argv) > 1 else 'fixtures/bench-24.mkv'
subprocess.run(['cargo', 'build', '--locked', '--release', '-p', 'wgpu-video',
                '--example', 'thumbnail_bench'], check=True)
with tempfile.TemporaryDirectory() as directory:
    preview = Path(directory) / 'preview.mkv'
    subprocess.run(['scripts/thumbnail-track.sh', clip, preview], check=True)
    print(f'Preview track {preview.stat().st_size} bytes')
    for mode in ['single', 'fast', 'worker', 'same', 'cached', 'preview', 'accurate',
                 'reopen', 'player', 'play', 'both']:
        with subprocess.Popen(['target/release/examples/thumbnail_bench', clip, mode, preview],
                              stdout=subprocess.PIPE, text=True) as child:
            output = child.stdout.read().strip()
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            if child.returncode:
                sys.exit(child.returncode)
            cpu = usage.ru_utime + usage.ru_stime
            print(f'{mode:9} {output} cpu_s={cpu:.3f} peak_MiB={usage.ru_maxrss/1024:.1f}', flush=True)
