#!/usr/bin/env python3
"""Sum up the shader work in saved game logs, one log per run, for either engine."""

import argparse
import pathlib
import re
import sys

NORMAL = "pipelines programs on_draw on_draw_ms looks look_ms general_draws waiting_batches late_frames worst_ms".split()
LOW = "programs waited waited_ms stand_in_draws left_out late_frames".split()
ENGINES = {"normal": NORMAL, "low": LOW}
SOURCES = {"normal": "crates/zakuro-android/src/pacing.rs", "low": "lowpower/frontend/src/lib.rs"}
LARGEST_NOT_SUM = "worst_ms"

COMPILES = re.compile(r"compiles\[([^\]]*)\]")
FORMAT = re.compile(r'"compiles\[([^\]]*)\]"')
HELD = re.compile(r"held the first frame ([\d.]+)(ns|µs|ms|s) for shader warm-up.*?( \(cap reached\))?$")
PREPARED = re.compile(r"prepared \d+ shaders in ([\d.]+) s")
CUT_SHORT = re.compile(r"shaders skipped with (\d+) of \d+ left, after ([\d.]+) s, by (.*)")
STAND_INS = re.compile(r"waited ([\d.]+) s for the stand-ins")
SECONDS = {"ns": 1e-9, "µs": 1e-6, "ms": 1e-3, "s": 1}


def values(text):
    return {name: float(value) for name, value in re.findall(r"([\w]+)=(-?[\d.]+)", text)}


def engine_of(fields):
    for engine, names in ENGINES.items():
        if list(fields) == names:
            return engine
    raise ValueError(f"unknown compile fields: {' '.join(fields)}")


def joined(windows, names):
    return {name: (max if name == LARGEST_NOT_SUM else sum)(window[name] for window in windows) for name in names}


def check(lines):
    engines, windows, session = set(), [], None
    slow, underruns, gpu_ms, starts = 0, 0, [], 0
    prepare_s, ended = None, "-"
    for line in map(str.rstrip, lines):
        if found := HELD.search(line):
            prepare_s = float(found[1]) * SECONDS[found[2]]
            ended = "cap" if found[3] else "all"
            starts += 1
        elif found := PREPARED.search(line):
            prepare_s, ended = float(found[1]), "all"
            starts += 1
        elif found := CUT_SHORT.search(line):
            prepare_s, ended = float(found[2]), f"{found[3]}, {found[1]} left"
            starts += 1
        elif (found := STAND_INS.search(line)) and prepare_s is not None:
            prepare_s += float(found[1])
        if not (found := COMPILES.search(line)):
            continue
        fields = values(found[1])
        engines.add(engine_of(fields))
        if "compiles this session:" in line:
            if session and any(fields[name] < session[name] for name in fields):
                starts += 1
            session = fields
            continue
        windows.append(fields)
        rest = values(line[: found.start()])
        slow += int(rest.get("slow", 0))
        underruns += int(rest.get("audio_underruns", 0))
        gpu_ms += [rest["gpu_ms"]] if "gpu_ms" in rest else []
    if not engines:
        raise ValueError("no compile fields in this log")
    if len(engines) > 1 or starts > 1:
        raise ValueError("more than one run in this log, save one log per run")
    engine = engines.pop()
    names = ENGINES[engine]
    total = joined(windows, names) if windows else session
    if session:
        total = {name: max(total[name], session[name]) for name in names}
    return {
        "engine": engine,
        "prepare_s": prepare_s,
        "ended": ended,
        "windows": len(windows),
        "work": total,
        "slow": slow if engine == "normal" else None,
        "underruns": underruns if engine == "normal" else None,
        "gpu_ms": sum(gpu_ms) / len(gpu_ms) if gpu_ms else None,
    }


def shown(value, digits=0):
    return "-" if value is None else f"{value:.{digits}f}"


def report(name, result):
    work = " ".join(f"{key}={value:.{1 if key.endswith('_ms') else 0}f}" for key, value in result["work"].items())
    print(
        f"{name}: engine={result['engine']} prepare_s={shown(result['prepare_s'], 1)} ended_by={result['ended']} "
        f"frames={result['windows'] * 300}\n"
        f"  {work}\n"
        f"  over_budget={shown(result['slow'])} underruns={shown(result['underruns'])} gpu_ms={shown(result['gpu_ms'], 2)}"
    )


def fields_in_source(path):
    formats = FORMAT.findall(path.read_text(encoding="utf-8"))
    return [re.findall(r"(\w+)=", text) for text in formats if "={" in text]


def self_test():
    root = pathlib.Path(__file__).resolve().parents[2]
    for engine, source in SOURCES.items():
        assert ENGINES[engine] in fields_in_source(root / source), f"{source} logs other fields"

    def normal(*numbers):
        return "compiles[" + " ".join(f"{name}={number}" for name, number in zip(NORMAL, numbers)) + "]"

    def low(*numbers):
        return "compiles[" + " ".join(f"{name}={number}" for name, number in zip(LOW, numbers)) + "]"

    first = normal(3, 2, 1, 200.5, 4, 3.0, 50, 6, 2, 180.0)
    second = normal(1, 0, 0, 0.0, 0, 0.0, 5, 0, 0, 0.7)
    run = [
        "I Zakuro: held the first frame 1.25s for shader warm-up: programs 3/3 warmed, fallbacks 8/8 made",
        f"I Zakuro: benchmark frames=300 fps=59.80 slow=3 audio_underruns=1 gpu_ms=4.000 lock=off {first}",
        f"I Zakuro: benchmark frames=300 fps=60.00 slow=1 audio_underruns=0 gpu_ms=6.000 lock=off {second}",
    ]
    result = check(run)
    assert (result["engine"], result["prepare_s"], result["ended"], result["windows"]) == ("normal", 1.25, "all", 2), result
    assert (result["slow"], result["underruns"], result["gpu_ms"]) == (4, 1, 5), result
    assert (result["work"]["pipelines"], result["work"]["late_frames"], result["work"]["worst_ms"]) == (4, 2, 180), result
    tail = check([*run, "compiles this session: " + normal(5, 2, 1, 200.5, 4, 3.0, 60, 6, 3, 180.0)])
    assert (tail["work"]["pipelines"], tail["work"]["late_frames"]) == (5, 3), tail
    capped = check(["held the first frame 30.01s for shader warm-up: programs 1/9 warmed (cap reached)", run[1]])
    assert capped["ended"] == "cap", capped

    slow_start = [
        "shaders skipped with 40 of 300 left, after 60.0 s, by the time limit",
        "waited 2.5 s for the stand-ins, 0 still building",
        f"speed 98%, rendered 290 of 300 frames, 3 shown, lock=off audio_low_ms=40 {low(4, 1, 35.5, 20, 3, 1)}",
        f"speed 100%, rendered 300 of 300 frames, 3 shown, lock=off audio_low_ms=41 {low(1, 0, 0.0, 2, 0, 0)}",
    ]
    result = check(slow_start)
    assert (result["engine"], result["prepare_s"], result["ended"]) == ("low", 62.5, "the time limit, 40 left"), result
    assert result["work"] == dict(zip(LOW, (5, 1, 35.5, 22, 3, 1))), result
    assert (result["slow"], result["gpu_ms"]) == (None, None), result
    assert check(["prepared 300 shaders in 12.3 s", slow_start[2]])["prepare_s"] == 12.3

    for broken in ([], ["benchmark frames=300"], [run[0], run[0], run[1]], [run[1], slow_start[2]], ["compiles[other=1]"]):
        try:
            check(broken)
        except ValueError:
            continue
        raise AssertionError(f"accepted {broken}")
    print("ok")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="*", metavar="FILE")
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
                report(name, check(lines))
        except (OSError, ValueError) as error:
            print(f"{name}: {error}", file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
