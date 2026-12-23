import json
from pathlib import Path
from time import monotonic, sleep
import sys

CG = Path('/sys/fs/cgroup/vklite27.slice')

def sample():
    mem = {s.split(':')[0]: int(s.split()[1]) for s in Path('/proc/meminfo').read_text().splitlines()}
    result = {'t': round(monotonic(), 3), 'available': mem['MemAvailable'] * 1024,
              'swap': (mem['SwapTotal']-mem['SwapFree']) * 1024}
    if CG.is_dir():
        for path in [CG, *CG.glob('docker-*.scope')]:
            try:
                current, peak, swap = [int((path / ('memory.'+name)).read_text()) for name in ('current', 'peak', 'swap.current')]
                events = dict(line.split() for line in (path/'memory.events').read_text().splitlines())
                result['all' if path == CG else path.name[7:19]] = [current, peak, swap, int(events['oom_kill']), int(events['max'])]
            except FileNotFoundError:
                pass
    return result

if __name__ == '__main__':
    path = Path(sys.argv[1]+'.jsonl')
    end = monotonic() + (750 if sys.argv[1] == "soak" else 180)
    with path.open('x') as out:
        while monotonic() < end and not path.with_suffix('.stop').exists():
            print(json.dumps(sample()), file=out, flush=True)
            sleep(.2)
