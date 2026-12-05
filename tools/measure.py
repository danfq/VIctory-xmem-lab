#!/usr/bin/env python3
"""
measure a play run window by window until it ends

per window: in-world fps and draws from the run log, gpu busy, how long the
game waited for a free core and how the main thread did; with
VICTORY_PRESENT_TIMING=1 also frame time percentiles, stutters and how even
the shown frames are

usage: measure.py ROOT [--window SECONDS] [--min-draws N]

writes ROOT/local/measure/<run log name>.txt and .json, prints the summary at the end
"""

import argparse
import glob
import json
import os
import re
import signal
import statistics
import subprocess
import time
from datetime import datetime

ANSI = re.compile(r"\x1b\[[0-9;]*[mK]")
STOP = False


def on_stop(*_):
    """
    finish the current window and write the summary
    """
    global STOP
    STOP = True


def find_scope():
    """
    cgroup folder of the running play scope

    @returns {str | None} path
    """
    found = glob.glob("/sys/fs/cgroup/user.slice/**/um-play-*.scope", recursive=True)
    return found[0] if found else None


def cpu_time(pid):
    """
    cpu ticks used so far by a process

    @param pid process id

    @returns {int} ticks, -1 when gone
    """
    try:
        fields = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
        return int(fields[11]) + int(fields[12])
    except (OSError, IndexError):
        return -1


def is_victory(pid):
    """
    @param pid process id

    @returns {bool} whether the process runs victory.exe
    """
    try:
        return "victory.exe" in open(f"/proc/{pid}/cmdline").read().lower()
    except OSError:
        return False


def game_pid(scope):
    """
    the busiest victory.exe process in the scope, the busiest one at all while it starts

    @param scope cgroup folder

    @returns {int | None} pid
    """
    try:
        pids = [int(p) for p in open(f"{scope}/cgroup.procs").read().split()]
    except OSError:
        return None
    return max([p for p in pids if is_victory(p)] or pids, key=cpu_time, default=None)


def schedstat(pid):
    """
    running and waiting time of every thread

    @param pid process id

    @returns {dict} tid to (running ns, waiting ns, name)
    """
    threads = {}
    for task in glob.glob(f"/proc/{pid}/task/*"):
        try:
            run, wait, _ = open(f"{task}/schedstat").read().split()
            name = open(f"{task}/comm").read().strip()
        except (OSError, ValueError):
            continue
        threads[os.path.basename(task)] = (int(run), int(wait), name)
    return threads


def settings(pid):
    """
    what the run was started with

    @param pid process id

    @returns {dict} exe, wine and VICTORY_* settings
    """
    try:
        env = dict(
            kv.split("=", 1) for kv in open(f"/proc/{pid}/environ").read().split("\0") if "=" in kv
        )
        cmd = open(f"/proc/{pid}/cmdline").read().split("\0")
    except OSError:
        return {}
    exe = next((c for c in cmd if c.lower().endswith("victory.exe")), "")
    return {
        "exe": exe.replace("Z:", "").replace("\\", "/"),
        "wine": env.get("PROTON_DIR", ""),
        "victory": {k: v for k, v in sorted(env.items()) if k.startswith("VICTORY_")},
    }


def gpu_busy_file():
    """
    @returns {str | None} the first gpu_busy_percent there is
    """
    found = sorted(glob.glob("/sys/class/drm/card*/device/gpu_busy_percent"))
    return found[0] if found else None


class Log:
    """
    reads the run log as it grows, following last.log to a restarted run
    """

    def __init__(self, link):
        self.link = link
        self.path = None
        self.offset = 0
        self.frames = []
        self.yields = []
        self.presents = []

    def read(self):
        path = os.path.realpath(self.link)
        if path != self.path:
            self.path, self.offset = path, 0
        try:
            with open(path, errors="replace") as f:
                f.seek(self.offset)
                text = f.read()
                self.offset = f.tell()
        except OSError:
            return
        for line in ANSI.sub("", text).splitlines():
            if "stats: frame" not in line and "title yields" not in line and "present timing" not in line:
                continue
            try:
                at = datetime.fromisoformat(line.split()[0]).timestamp()
            except (ValueError, IndexError):
                continue
            values = dict(kv.split("=", 1) for kv in line.split() if "=" in kv)
            try:
                if "stats: frame" in line:
                    self.frames.append((at, float(values["fps"]), float(values["draws"])))
                elif "present timing" in line:
                    # interval_us=Some(123) or None
                    interval = re.search(r"\d+", values.get("interval_us", ""))
                    # the swap chain's statistics: presents since the screen last changed and the time between
                    # the changes in 100 ns ticks, both None while the screen shows the same frame
                    count = re.search(r"\d+", values.get("displayed", ""))
                    ticks = re.search(r"\d+", values.get("display_interval_qpc", ""))
                    screen = (int(count.group()), int(ticks.group()) / 1e4) if count and ticks else None
                    self.presents.append(
                        (at, values["kind"].strip('"'), int(interval.group()) / 1000 if interval else None, screen)
                    )
                else:
                    self.yields.append((at, float(values["per_second"])))
            except (KeyError, ValueError):
                continue


def percentile(values, p):
    """
    @param values numbers
    @param p percentile, 1 to 99

    @returns {float} the value p percent of them stay under
    """
    if len(values) < 2:
        return values[0]
    return statistics.quantiles(values, n=100)[p - 1]


def pacing(presents):
    """
    smoothness from the presents of one window

    real frames are timed between their own presents, presented frames (generated ones too)
    by the interval the game logs, and what reached the screen by the swap chain's statistics;
    gaps over a second are pauses and left out

    @param presents (time, kind, interval ms, screen) of the window

    @returns {dict} frame time percentiles, stutters, how even the presents are and what the screen showed
    """
    real = [p[0] for p in presents if p[1] in ("real", "proxy")]
    frames = [(b - a) * 1000 for a, b in zip(real, real[1:]) if b - a < 1]
    shown = [p[2] for p in presents if p[2] is not None and p[2] < 1000]
    if len(frames) < 20 or len(shown) < 20:
        return {}
    p50 = percentile(frames, 50)
    mean = statistics.mean(shown)
    result = {
        "frame_ms_p50": p50,
        "frame_ms_p99": percentile(frames, 99),
        # a frame over twice the usual is felt as a hitch
        "stutters": sum(f > 2 * p50 for f in frames),
        "shown_fps": 1000 / mean,
        "shown_ms_p99": percentile(shown, 99),
        "shown_uneven_pct": 100 * statistics.pstdev(shown) / mean,
    }
    screen = [p[3] for p in presents if p[3] and p[3][1] < 1000]
    if len(screen) >= 20:
        changes = [s[1] for s in screen]
        result |= {
            "screen_fps": 1000 / statistics.mean(changes),
            "screen_ms_p99": percentile(changes, 99),
            # presents a later one replaced before the screen showed them
            "replaced_pct": 100 * sum(s[0] - 1 for s in screen) / sum(s[0] for s in screen),
        }
    return result


def window_line(w):
    """
    one window as text

    @param w window record

    @returns {str} line
    """
    start = time.strftime("%H:%M:%S", time.localtime(w["start"]))
    head = f"{start} {w['seconds']:3.0f}s"
    if not w["samples"]:
        return f"{head}  menu or loading  gpu {w['gpu_busy']:.0f}%"
    text = (
        f"{head}  fps {w['fps']:.1f} (min {w['fps_min']:.1f}, sd {w['fps_sd']:.1f})"
        f"  draws {w['draws']:.0f}  {w['ms_per_1000_draws']:.2f} ms/1000 draws"
        f"  gpu {w['gpu_busy']:.0f}%  core wait {w['core_wait_pct']:.1f}%"
        f"  main run {w['main_run_s']:.1f}s wait {w['main_wait_s']:.1f}s"
    )
    if w.get("yields_per_s"):
        text += f"  Sleep(0) {w['yields_per_s']:.0f}/s"
    if w.get("frame_ms_p50"):
        text += (
            f"\n    frames p50 {w['frame_ms_p50']:.0f} ms p99 {w['frame_ms_p99']:.0f} ms"
            f"  {w['stutters']} stutters"
            f"  presented {w['shown_fps']:.0f} fps p99 {w['shown_ms_p99']:.0f} ms uneven {w['shown_uneven_pct']:.0f}%"
        )
    if w.get("screen_fps"):
        text += (
            f"  on screen {w['screen_fps']:.0f} fps p99 {w['screen_ms_p99']:.0f} ms"
            f" ({w['replaced_pct']:.0f}% replaced unseen)"
        )
    return text


def summary(windows, min_samples):
    """
    totals over the windows spent in the world

    @param windows window records
    @param min_samples samples a window needs to count

    @returns {dict | None} summary
    """
    # while the game boots there is no title main thread yet, only loading frames
    world = [
        w for w in windows if w["samples"] >= min_samples and w["main_thread"].startswith("title-m")
    ]
    if not world:
        return None
    samples = sum(w["samples"] for w in world)
    run = sum(w["cpu_s"] for w in world)
    wait = sum(w["core_wait_s"] for w in world)
    paced = [w for w in world if w.get("frame_ms_p50")]
    smooth = {}
    if paced:
        smooth = {
            "frame_ms_p50": statistics.mean(w["frame_ms_p50"] for w in paced),
            "frame_ms_p99": statistics.mean(w["frame_ms_p99"] for w in paced),
            "stutters_per_min": 60 * sum(w["stutters"] for w in paced) / sum(w["seconds"] for w in paced),
            "shown_fps": statistics.mean(w["shown_fps"] for w in paced),
            "shown_uneven_pct": statistics.mean(w["shown_uneven_pct"] for w in paced),
        }
        screened = [w for w in paced if w.get("screen_fps")]
        if screened:
            smooth |= {
                "screen_fps": statistics.mean(w["screen_fps"] for w in screened),
                "screen_ms_p99": statistics.mean(w["screen_ms_p99"] for w in screened),
                "replaced_pct": statistics.mean(w["replaced_pct"] for w in screened),
            }
    return smooth | {
        "windows": len(world),
        "fps": sum(w["fps"] * w["samples"] for w in world) / samples,
        "fps_min": min(w["fps_min"] for w in world),
        "draws": sum(w["draws"] * w["samples"] for w in world) / samples,
        "ms_per_1000_draws": statistics.mean(w["ms_per_1000_draws"] for w in world),
        "ms_per_1000_draws_sd": statistics.pstdev(w["ms_per_1000_draws"] for w in world),
        "gpu_busy": statistics.mean(w["gpu_busy"] for w in world),
        "core_wait_pct": 100 * wait / max(run + wait, 1e-9),
    }


def main():
    parser = argparse.ArgumentParser(description="measure a play run window by window")
    parser.add_argument("root", help="the VIctory checkout the run plays from")
    parser.add_argument("--window", type=float, default=60)
    parser.add_argument("--min-draws", type=float, default=1500)
    parser.add_argument("--since", type=float, help="unix time the run was started at")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, on_stop)
    signal.signal(signal.SIGINT, on_stop)

    link = os.path.join(args.root, "local/run/last.log")
    since = args.since or time.time()
    busy = gpu_busy_file()

    def started():
        try:
            return os.lstat(link).st_mtime >= since - 1
        except OSError:
            return False

    # the run points last.log at its new log before it opens its scope
    scope = None
    while not STOP and not (scope and started()):
        time.sleep(1)
        scope = find_scope()
    if STOP:
        print("measure: the run never started, nothing measured")
        return

    log = Log(link)
    pid = game_pid(scope)
    config = settings(pid)
    name = os.path.basename(os.path.realpath(link)).removesuffix(".log")
    out = os.path.join(args.root, "local/measure")
    os.makedirs(out, exist_ok=True)
    text = os.path.join(out, f"{name}.txt")
    with open(text, "w") as f:
        f.write(f"run {name}\nexe {config.get('exe')}\nwine {config.get('wine') or 'default'}\n")
        for k, v in config.get("victory", {}).items():
            f.write(f"  {k}={v}\n")
        f.write("\n")
    print(f"measure: {args.window:.0f}s windows into {text}")

    windows = []
    gone = 0
    while not STOP and gone < 15:
        start = time.time()
        pid = game_pid(scope) if os.path.isdir(scope) else None
        before_threads = schedstat(pid) if pid else {}
        after_threads = dict(before_threads)
        gpu = []
        while not STOP and time.time() - start < args.window:
            time.sleep(1)
            if busy:
                try:
                    gpu.append(int(open(busy).read()))
                except (OSError, ValueError):
                    pass
            # a thread that ends keeps its last numbers, also when the whole game closes
            after_threads.update(schedstat(pid) if pid else {})
            if not os.path.isdir(scope):
                break
        end = time.time()

        if not os.path.isdir(scope):
            # a restarted run comes back in a new scope
            scope = find_scope() or scope
            gone = 0 if os.path.isdir(scope) else gone + end - start + 1
            if end - start < 20:
                continue
        if end - start < 20:
            break

        # the last samples of the window land in the log a moment later
        time.sleep(1)
        log.read()
        frames = [f for f in log.frames if start <= f[0] < end and f[2] >= args.min_draws]
        yields = [y[1] for y in log.yields if start <= y[0] < end]
        delta = {
            t: (after_threads[t][0] - r, after_threads[t][1] - w, n)
            for t, (r, w, n) in before_threads.items()
            if t in after_threads
        }
        title = [d for d in delta.values() if d[2].startswith("title-m")] or list(delta.values())
        main_thread = max(title, key=lambda d: d[0], default=(0, 0, ""))
        run = sum(d[0] for d in delta.values()) / 1e9
        wait = sum(d[1] for d in delta.values()) / 1e9
        w = {
            "start": start,
            "seconds": end - start,
            "samples": len(frames),
            "gpu_busy": statistics.mean(gpu) if gpu else 0,
            "cpu_s": run,
            "core_wait_s": wait,
            "core_wait_pct": 100 * wait / max(run + wait, 1e-9),
            "main_thread": main_thread[2],
            "main_run_s": main_thread[0] / 1e9,
            "main_wait_s": main_thread[1] / 1e9,
        }
        if frames:
            fps = [f[1] for f in frames]
            w.update(
                fps=statistics.mean(fps),
                fps_min=min(fps),
                fps_sd=statistics.pstdev(fps),
                draws=statistics.mean(f[2] for f in frames),
                ms_per_1000_draws=statistics.mean(1e6 / f[1] / f[2] for f in frames),
            )
        if yields:
            w["yields_per_s"] = statistics.mean(yields)
        if frames:
            w.update(pacing([p for p in log.presents if start <= p[0] < end]))
        log.presents = [p for p in log.presents if p[0] >= end]
        windows.append(w)
        line = window_line(w)
        print(f"measure: {line}")
        with open(text, "a") as f:
            f.write(line + "\n")

    total = summary(windows, min_samples=3)
    whole = ""
    session_fps = os.path.join(args.root, "tools/session-fps.sh")
    if os.path.isfile(session_fps):
        result = subprocess.run([session_fps, log.path or link], capture_output=True, text=True)
        whole = result.stdout.strip().splitlines()[-1] if result.stdout.strip() else ""
    lines = ["", f"== {name}"]
    if total:
        lines.append(
            f"in world, {total['windows']} windows: fps {total['fps']:.1f} (lowest {total['fps_min']:.1f})"
            f", draws {total['draws']:.0f}, {total['ms_per_1000_draws']:.2f} ms/1000 draws"
            f" (sd {total['ms_per_1000_draws_sd']:.2f}), gpu {total['gpu_busy']:.0f}%"
            f", core wait {total['core_wait_pct']:.1f}%"
        )
        if total.get("frame_ms_p50"):
            lines.append(
                f"smoothness: frames p50 {total['frame_ms_p50']:.0f} ms p99 {total['frame_ms_p99']:.0f} ms"
                f", {total['stutters_per_min']:.1f} stutters/min"
                f", presented {total['shown_fps']:.0f} fps uneven {total['shown_uneven_pct']:.0f}%"
                + (
                    f", on screen {total['screen_fps']:.0f} fps p99 {total['screen_ms_p99']:.0f} ms"
                    f" ({total['replaced_pct']:.0f}% replaced unseen)"
                    if total.get("screen_fps")
                    else ""
                )
            )
    else:
        lines.append("in world: no full window, nothing to compare")
    if whole:
        lines.append(f"whole run: {whole}")
    with open(text, "a") as f:
        f.write("\n".join(lines) + "\n")
    with open(os.path.join(out, f"{name}.json"), "w") as f:
        json.dump({"run": name, "settings": config, "windows": windows, "summary": total}, f, indent=1)
    print("\n".join(lines))
    print(f"saved {text}")


if __name__ == "__main__":
    main()
