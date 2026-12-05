#!/usr/bin/env python3
"""
measure a play run window by window until it ends

per window: in-world fps and draws from the run log, gpu busy, how long the
game waited for a free core and how the main thread did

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
            if "stats: frame" not in line and "title yields" not in line:
                continue
            try:
                at = datetime.fromisoformat(line.split()[0]).timestamp()
            except (ValueError, IndexError):
                continue
            values = dict(kv.split("=", 1) for kv in line.split() if "=" in kv)
            try:
                if "stats: frame" in line:
                    self.frames.append((at, float(values["fps"]), float(values["draws"])))
                else:
                    self.yields.append((at, float(values["per_second"])))
            except (KeyError, ValueError):
                continue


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
    return {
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
        after_threads = before_threads
        gpu = []
        while not STOP and time.time() - start < args.window:
            time.sleep(1)
            if busy:
                try:
                    gpu.append(int(open(busy).read()))
                except (OSError, ValueError):
                    pass
            # the last look before the game is gone counts
            now = schedstat(pid) if pid else {}
            if now:
                after_threads = now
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
