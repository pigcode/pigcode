#!/usr/bin/env python3
"""知识库万行输入基准。使用临时测试库，显式指定 --workers 才会增加 CPU 负载。"""
from __future__ import annotations

import argparse
import collections
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
import zlib

ROOT = Path(__file__).resolve().parents[1]
DESKTOP_TEST = "kb_long_input_release_benchmark"
PANELS_TEST = "kb_expanded_sidebar_input_benchmark"
BURSTS_TEST = "kb_keyboard_burst_benchmark"
SUSTAINED_TESTS = {16: "kb_sustained_input_benchmark", 64: "kb_endurance_input_benchmark"}
MARKDOWN_TEST = "kb_markdown_boundaries_benchmark"


def sample_notes() -> bytes:
    return "\n".join(
        f"## 版本 {i} · An example {i}\n- [ ] 知识库中的任务分组，跳转到 [[提交记录#{i % 19}]] #发布\n"
        for i in range(3200)
    ).encode()


def compress_notes(payload: bytes, stop: threading.Event, timeout: int = 35) -> None:
    end = time.monotonic() + timeout
    while not stop.is_set() and time.monotonic() < end:
        zlib.compress(payload, 4)


def measure(
    command: list[str], cwd: Path, workers: int, payload: bytes, *, desktop: bool,
    panels: bool = False, sustained: int = 0
) -> tuple[list[dict], bool]:
    start = "running 1 test" if desktop else " +0: KB-INPUT:"
    marker = "[KB-RUNE] " if desktop else "[KB-INPUT] "
    expected = 2 if desktop and not panels else 1
    samples = sustained * 15 // 2 if sustained else 120
    # Keep the old hard stop for all short benchmarks. Only the explicit
    # one-minute run should allow the pressure workers to run longer.
    timeout = max(35, sustained + 18)
    stop = threading.Event()
    jobs: list[threading.Thread] = []
    rows = []
    log: collections.deque[str] = collections.deque(maxlen=16)
    with subprocess.Popen(
        command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
    ) as child:
        try:
            assert child.stdout
            for line in child.stdout:
                log.append(line)
                if workers and not jobs and start in line:
                    jobs = [
                        threading.Thread(target=compress_notes, args=(payload, stop, timeout), daemon=True)
                        for _ in range(workers)
                    ]
                    for job in jobs:
                        job.start()
                if marker in line:
                    if len(jobs) != workers or not all(job.is_alive() for job in jobs):
                        raise RuntimeError("后台负载没有覆盖整个测量区间，请重试。")
                    rows.append(json.loads(line.partition(marker)[2]))
                    if len(rows) == expected:
                        stop.set()
            code = child.wait()
        finally:
            stop.set()
            for job in jobs:
                job.join(timeout=0.2)
    if len(rows) != expected or any(row["n"] != samples for row in rows):
        raise RuntimeError("未取得完整的测量结果。\n" + "".join(log))
    return rows, code == 0


def run(app: Path, workers: int, payload: bytes) -> tuple[dict, bool]:
    command = ["flutter", "test", "--no-pub", "-r", "expanded", "test/kb/kb_input.dart"]
    (row,), verified = measure(command, app, workers, payload, desktop=False)
    passed = verified and row["verified"] and row["p99Us"] < 50000
    return dict(row, workers=workers, passed=passed), passed


def desktop_rows(
    root: Path, command: list[str], workers: int, payload: bytes, *,
    panels: bool = False, sustained: int = 0
) -> list[dict]:
    rows, verified = measure(
        command, root, workers, payload, desktop=True, panels=panels, sustained=sustained
    )
    if not verified:
        raise RuntimeError("桌面端输入后的原文或文件校验失败。")
    for row in rows:
        # Sustained runs measure from the scheduled arrival, including queue time.
        field = next(k for k in ("editUs", "responseUs", "frameUs") if k in row)
        values = sorted(row[field])
        if len(values) != row["n"]:
            raise RuntimeError("缺少帧测量值。")
        for percentile in (50, 95, 99):
            row[f"p{percentile}Us"] = values[math.ceil(percentile * len(values) / 100) - 1]
        row.update(
            verified=True, workers=workers, maxUs=values[-1],
            over50=sum(value >= 50000 for value in values),
            passed=(values[-1] if panels or sustained else row["p99Us"]) < 50000,
        )
    return rows


def duration(us: int) -> str:
    if us == 0:
        return "<1 µs"
    if us < 1000:
        return f"{us} µs"
    return f"{us/1000:.2f} ms"


def main() -> int:
    max_workers = min(24, 2 * (os.cpu_count() or 1))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--desktop", action="store_true", help="测量 Rune Release 版，默认测手机编辑器")
    scene = parser.add_mutually_exclusive_group()
    scene.add_argument("--markdown", action="store_true", help="只测文档模型中的代码块与连续双链编辑，不含界面")
    scene.add_argument("--sustained", type=int, nargs="?", const=16, default=0, choices=SUSTAINED_TESTS,
                       help="万行笔记每秒输入 15 次，含系统排队，默认 16 秒，可指定 64 秒")
    scene.add_argument("--bursts", action="store_true", help="多面板开启查找，每一帧投递 8 次文本按键，共 960 次")
    scene.add_argument("--panels", action="store_true", help="运行桌面端同时展开千个标签和五千个章节的场景")
    parser.add_argument("--workers", type=int, choices=range(max_workers + 1), default=0)
    parser.add_argument("--pacing", choices=("auto", "sleep", "kqueue"), default="auto",
                        help="固定节奏的定时方式。macOS 默认使用 kqueue，sleep 可复测历史数据")
    parser.add_argument("--runs", type=int, default=1, help="重复轮数，1 至 150")
    parser.add_argument("--output", type=Path, help="写入每次输入的微秒测量值")
    opts = parser.parse_args()
    if not 1 <= opts.runs <= 150:
        parser.error("--runs 需要在 1 至 150 之间")
    if opts.pacing != "auto" and not opts.sustained:
        parser.error("--pacing 只适用于 --sustained")
    if opts.pacing == "kqueue" and sys.platform != "darwin":
        parser.error("kqueue 定时目前只支持 macOS")
    if opts.sustained:
        os.environ["PIGCODE_KB_BENCH_PACING"] = opts.pacing
    payload = sample_notes()
    rows = []
    for i in range(opts.runs):
        if opts.markdown:
            command = [
                "cargo", "test", "--release", "--locked", "-p", "pigcode-kb",
                "--test", "markdown_pressure", MARKDOWN_TEST, "--", "--ignored", "--nocapture",
            ]
            batch = desktop_rows(ROOT, command, opts.workers, payload)
        elif opts.desktop or opts.panels or opts.bursts or opts.sustained:
            test = SUSTAINED_TESTS.get(opts.sustained, DESKTOP_TEST)
            if opts.panels or opts.bursts:
                test = BURSTS_TEST if opts.bursts else PANELS_TEST
            command = [
                "cargo", "test", "--release", "--locked", "-p", "pigcode-desktop",
                "--bin", "pigcode-desktop", test,
                "--", "--ignored", "--nocapture",
            ]
            batch = desktop_rows(
                ROOT, command, opts.workers, payload, panels=opts.panels or opts.bursts, sustained=opts.sustained
            )
        else:
            mobile, _ = run(ROOT / "apps/mobile/app", opts.workers, payload)
            batch = [mobile]
        rows.extend(batch)
        for row in batch:
            seek = f" · 跳转 {row['seekUs']/1000:.2f} ms" if "seekUs" in row else ""
            peak = f" · 最长 {duration(row['maxUs'])}" if "maxUs" in row else ""
            phase = "文档模型 · " if "editUs" in row else f"含排队 · {row['pacing']} · " if opts.sustained else ""
            count = f"{row['n']} 组 × {row['keysPerFrame']} 次按键" if opts.bursts else f"{row['n']} 次输入"
            print(
                f"轮次 {i + 1} · {phase}{row.get('phase','手机正文')} · {count}"
                f" · P50 {duration(row['p50Us'])} · P99 {duration(row['p99Us'])}{seek}"
                f"{peak} · 达到或超过 50 ms 共 {row['over50']} 次",
                flush=True,
            )
    if opts.output:
        opts.output.write_text(json.dumps(rows, ensure_ascii=False, indent=2) + "\n")
    return int(not all(row["passed"] for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
