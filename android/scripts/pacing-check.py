#!/usr/bin/env python3
"""Count repeated pictures in saved `dumpsys SurfaceFlinger --latency <layer>` samples."""

import argparse
import statistics
import sys

NEVER_SHOWN = 2**63 - 1
LONGEST_HELD_REFRESHES = 30
PLAUSIBLE_RATE_ERROR = 0.05


def read_samples(lines):
    nominal_ns, samples = None, []
    for line in lines:
        fields = line.split()
        if not all(field.isdigit() for field in fields):
            continue
        numbers = [int(field) for field in fields]
        if len(numbers) == 1 and numbers[0] > 1_000_000:
            nominal_ns = nominal_ns or numbers[0]
            samples.append({})
        elif len(numbers) == 3 and samples and 0 < numbers[1] < NEVER_SHOWN:
            samples[-1][numbers[1]] = numbers[0]
    return nominal_ns, samples


def join_overlapping(samples):
    runs, newest = [], None
    for sample in filter(None, samples):
        if newest is None or newest not in sample:
            runs.append({})
        runs[-1].update(sample)
        newest = max(sample)
    return runs


def intervals(runs):
    for run in runs:
        times = sorted(run)
        yield from zip(times, times[1:])


def panel_period(pairs, nominal_ns):
    period = nominal_ns
    for _ in range(3):
        span = refreshes = 0
        for before, after in pairs:
            count = round((after - before) / period)
            if 1 <= count <= 4 and abs((after - before) / period - count) < 0.1:
                span += after - before
                refreshes += count
        if not refreshes or abs(span / refreshes / nominal_ns - 1) > PLAUSIBLE_RATE_ERROR:
            return nominal_ns
        period = span / refreshes
    return period


def percentile(ordered, percent):
    return ordered[round((len(ordered) - 1) * percent / 100)]


def check(lines, wanted=None):
    nominal_ns, samples = read_samples(lines)
    runs = join_overlapping(samples)
    pairs = list(intervals(runs))
    if not pairs:
        raise ValueError("no shown pictures in this file")
    period = panel_period(pairs, nominal_ns)
    held = [(before, round((after - before) / period)) for before, after in pairs]
    pauses = sum(count > LONGEST_HELD_REFRESHES for _, count in held)
    held = [(before, count) for before, count in held if count <= LONGEST_HELD_REFRESHES]
    if not held:
        raise ValueError("no continuous play in this file")
    wanted = wanted or max(1, statistics.mode(count for _, count in held))
    seconds = sum(count for _, count in held) * period / 1e9
    repeats = [(before, count - wanted) for before, count in held if count > wanted]
    spacing = [(b - a) / 1e9 for (a, _), (b, _) in zip(repeats, repeats[1:])]
    delays = sorted((shown - queued) / 1e6 for run in runs for shown, queued in run.items() if 0 < queued <= shown)
    return {
        "panel_hz": 1e9 / period,
        "queue_hz": len(held) / seconds,
        "wanted": wanted,
        "seconds": seconds,
        "pictures": len(held),
        "places": len(repeats),
        "repeated": sum(extra for _, extra in repeats),
        "spacing_s": statistics.median(spacing) if spacing else None,
        "same_refresh": sum(count == 0 for _, count in held),
        "delay_ms": [percentile(delays, percent) for percent in (5, 50, 95)] if delays else None,
        "sampling_gaps": len(runs) - 1,
        "pauses": pauses,
    }


def report(name, result):
    spacing = "-" if result["spacing_s"] is None else f"{result['spacing_s']:.1f} s"
    delays = "-" if result["delay_ms"] is None else "/".join(f"{delay:.1f}" for delay in result["delay_ms"])
    print(
        f"{name}: panel_hz={result['panel_hz']:.3f} queue_hz={result['queue_hz']:.2f} "
        f"refreshes_wanted={result['wanted']} seconds={result['seconds']:.1f} pictures={result['pictures']}\n"
        f"  repeated={result['repeated']} in {result['places']} places, "
        f"{result['repeated'] * 60 / result['seconds']:.1f} a minute, median spacing {spacing}\n"
        f"  same_refresh={result['same_refresh']} queued_to_shown_ms p5/p50/p95={delays} "
        f"sampling_gaps={result['sampling_gaps']} pauses={result['pauses']}"
    )


def self_test():
    period = 16_602_000

    def sample(refreshes):
        rows = [f"{at * period + 10**9 - 40_000_000} {at * period + 10**9} 1" for at in refreshes]
        return ["16666666", *rows, f"1 {NEVER_SHOWN} 1"]

    steady = [at for at in range(600) if at not in (200, 460, 461)]
    result = check(sample(steady[:400]) + sample(steady[300:]))
    assert abs(result["panel_hz"] - 1e9 / period) < 0.001, result
    assert (result["repeated"], result["places"], result["sampling_gaps"]) == (3, 2, 0), result
    assert abs(result["spacing_s"] - 260 * period / 1e9) < 0.05, result
    assert all(abs(delay - 40) < 0.001 for delay in result["delay_ms"]), result
    broken = check(sample(range(100)) + sample(range(110, 200)))
    assert (broken["repeated"], broken["sampling_gaps"]) == (0, 1), broken
    twice = check(sample(range(0, 400, 2)))
    assert (twice["wanted"], twice["repeated"]) == (2, 0), twice
    assert check(sample(range(0, 400, 2)), wanted=1)["repeated"] == 199
    paused = check(sample([*range(100), *range(300, 400)]))
    assert (paused["repeated"], paused["pauses"]) == (0, 1), paused
    print("ok")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="*", metavar="FILE")
    parser.add_argument("--wanted", type=int, help="refreshes each present should stay up; the usual count when left out")
    parser.add_argument("--self-test", action="store_true")
    options = parser.parse_args()
    if options.self_test:
        self_test()
    elif not options.files:
        parser.error("give a FILE or --self-test")
    failed = False
    for name in options.files:
        try:
            with open(name, encoding="utf-8", errors="replace") as lines:
                report(name, check(lines, options.wanted))
        except (OSError, ValueError) as error:
            print(f"{name}: {error}", file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
