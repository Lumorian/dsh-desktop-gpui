"""Aggregate compare.py's machine-readable results without requiring a display."""
import argparse
import json
from pathlib import Path
from statistics import mean


def intervals(times):
    return [round(b - a, 3) for a, b in zip(times, times[1:])]


def quantile(samples, percentile):
    if samples:
        return round(sorted(samples)[(len(samples) * percentile + 99) // 100 - 1], 2)
    return None


def summarize(data):
    runs = data['rounds']
    wheel = [v for run in runs for v in run.get('wheel_ms', [])]
    latencies = [v for v in wheel if v is not None]
    gaps = [v for run in runs for v in intervals(run['change_ms'])]
    inputs = [v for run in runs for v in intervals(run['input_ms'])]
    cpu = [run['cpu_percent'] for run in runs]
    return {
        'wheel_count': len(wheel),
        'wheel_timeouts': len(wheel) - len(latencies),
        'wheel_p50_ms': quantile(latencies, 50),
        'wheel_p95_ms': quantile(latencies, 95),
        'input_count': sum(len(r['input_ms']) for r in runs),
        'input_interval_p95_ms': quantile(inputs, 95),
        'changes': sum(len(r['change_ms']) for r in runs),
        'change_p50_ms': quantile(gaps, 50),
        'change_p95_ms': quantile(gaps, 95),
        'change_p99_ms': quantile(gaps, 99),
        'max_gap_ms': max(gaps),
        'gaps_over_50_ms': sum(gap > 50 for gap in gaps),
        'cpu_percent': round(mean(cpu), 2) if None not in cpu else None,
        'initial_pss_mib': data['memory']['pss_mib'],
        'final_pss_mib': data['after_memory']['pss_mib'],
        'worst_sample_p95_ms': max(r['sample_p95_ms'] for r in runs),
    }


def report(source):
    meta = json.loads((source / 'meta.json').read_text())
    results = {}
    for key in meta['turns']:
        for path in sorted(source.glob(f'{key}-*/result.json')):
            raw = json.loads(path.read_text())
            assert len(raw['rounds']) == meta['rounds'], 'Incomplete measurement'
            results[path.parent.name] = summarize(raw)
    assert len(results) == 2, 'Missing client'
    return results


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('directories', type=Path, nargs='+')
    args = parser.parse_args()
    print(json.dumps({p.name: report(p) for p in args.directories}, indent=2))
