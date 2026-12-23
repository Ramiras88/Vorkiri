"""Summarize sample.py + peers.py phase markers without including local IDs."""
import json
from pathlib import Path
from statistics import median


def mib(value):
    return round(value / 1048576, 1)


def stats(rows, start=0, stop=float('inf')):
    window = [r for r in rows if start <= r['t'] < stop]
    values = [r['all'] for r in window if 'all' in r]
    if not values:
        raise ValueError('no cgroup readings')
    return {
        'samples': len(values),
        'median_MiB': mib(median(v[0] for v in values)),
        'sample_max_MiB': mib(max(v[0] for v in values)),
        'lifetime_peak_MiB': mib(max(v[1] for v in values)),
        'min_host_available_MiB': mib(min(r['available'] for r in window)),
        'host_swap_max_MiB': mib(max(r['swap'] for r in window)),
        'stack_swap_max_MiB': mib(max(v[2] for v in values)),
        'oom_kill': max(v[3] for v in values),
        'memory_max_events': max(v[4] for v in values),
    }


def validate_windows(windows, seconds, peers):
    if len(windows) != seconds // 10 or any(
            len(w) != peers * (peers - 1) or any(type(v) is not int or v < 900 for v in w)
            for w in windows):
        raise ValueError('missing or quiet voice direction')


def report(soak=False):
    output = {}
    for name in (('soak',) if soak else ('boot2', 'idle2', 'voice2', 'voice3')):
        rows = [json.loads(line) for line in Path(name+'.jsonl').read_text().splitlines()]
        if any(not 0 < b['t']-a['t'] < 1 for a, b in zip(rows, rows[1:])):
            raise ValueError('sampling gap')
        output[name] = stats(rows)
        if name.startswith('voice') or soak:
            seconds = 600 if soak else 20
            peers = 3 if soak else int(name[-1])
            lines = Path(name+'.phases').read_text().splitlines()
            windows = [line.split(' ', 2) for line in lines if line.startswith('WINDOW ')]
            if [int(w[1]) for w in windows] != list(range(seconds // 10)):
                raise ValueError('window sequence')
            validate_windows([json.loads(w[2]) for w in windows], seconds, peers)
            if not lines or lines[-1] != 'PASS '+str(peers) or 'MUTE_RESUME_OK' not in lines:
                raise ValueError('incomplete voice test')
            phases = {s.split()[1]: float(s.split()[2]) for s in lines if s.startswith('PHASE ')}
            start, end = phases['voice'], phases['mute']
            if end - start < seconds - .1 or rows[0]['t'] > start or rows[-1]['t'] < end:
                raise ValueError('short or uncovered call')
            voice = stats(rows, start, end)
            if voice['samples'] < seconds * 4:
                raise ValueError('too few voice samples')
            output[name+'_audio'] = voice
    return output


if __name__ == '__main__':
    import sys
    summary = report(sys.argv[1:] == ['--soak'])
    print(json.dumps(summary, indent=2))
    if any(row['oom_kill'] or row['stack_swap_max_MiB'] or row['memory_max_events'] for row in summary.values()):
        raise SystemExit('Memory pressure: review limits')
