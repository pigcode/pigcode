#!/usr/bin/env python3
"""比较两份同场景的桌面输入记录，支持 --desktop、--panels、--bursts 和 --sustained。"""
from __future__ import annotations

import argparse
import json
import math
import statistics
from pathlib import Path
from typing import NamedTuple

PHASES = ("正文", "同时查找")
PANELS = ("展开标签与大纲",)
BURSTS = ("连续按键",)
SUSTAINED = ("先写", "续写")
LIMIT_US = 50_000


class Peak(NamedTuple):
    run: int
    index: int
    elapsed: int
    wait: int | None
    frame: int
    cpu: int | None


class Stalls(NamedTuple):
    late: int
    frame: int
    combined: int
    longest: int


def count_stalls(wait: list[int], frame: list[int], elapsed: list[int]) -> Stalls:
    """按首次越过阈值的阶段计数，连续等待不能跨越两轮或两个阶段。"""
    late = processing = combined = streak = longest = 0
    for ready, active, total in zip(wait, frame, elapsed, strict=True):
        if total < LIMIT_US:
            streak = 0
            continue
        streak += 1
        longest = max(streak, longest)
        if ready >= LIMIT_US:
            late += 1
        elif active >= LIMIT_US:
            processing += 1
        else:
            combined += 1
    return Stalls(late, processing, combined, longest)


class Run(NamedTuple):
    workers: int
    block: int
    phases: dict[str, list[list[int]]]
    peaks: dict[str, Peak]
    stalls: dict[str, list[Stalls]]
    rate: int = 0
    pacing: str = ""


def samples_ok(samples, size: int) -> bool:
    return (isinstance(samples, list) and len(samples) == size
            and all(type(v) is int and v >= 0 for v in samples))


def read_run(path: Path) -> Run:
    rows = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(rows, list) or not rows or not isinstance(rows[0], dict):
        raise ValueError(f"{path} 缺少完整的桌面端测量轮次")
    groups = next((g for g in (PHASES, PANELS, BURSTS, SUSTAINED) if rows[0].get("phase") == g[0]), None)
    if not groups or len(rows) % len(groups):
        raise ValueError(f"{path} 没有识别到完整的桌面输入场景")
    phases: dict[str, list[list[int]]] = {phase: [] for phase in groups}
    peaks: dict[str, Peak] = {}
    stalls: dict[str, list[Stalls]] = {phase: [] for phase in groups}
    conditions = set()
    size = 480 if groups == SUSTAINED and rows[0].get("n") == 480 else 120
    for i, row in enumerate(rows):
        phase = groups[i % len(groups)]
        if not isinstance(row, dict) or row.get("phase") != phase or row.get("verified") is not True:
            raise ValueError(f"{path} 第 {i + 1} 项缺少已校验的「{phase}」数据")
        samples = row.get("frameUs")
        if (
            not samples_ok(samples, size)
            or type(row.get("n")) is not int or row["n"] != len(samples)
            or any(type(row.get(k)) is not int or row[k] < 0 for k in ("workers", "block"))
        ):
            raise ValueError(f"{path} 第 {i + 1} 项的帧数、耗时或测量条件无效")
        # A missing thread clock is allowed, a truncated sample array is not.
        cpu = row.get("cpuUs")
        if "cpuUs" in row and (
            not isinstance(cpu, list) or len(cpu) != size
            or any(v is not None and (type(v) is not int or v < 0) for v in cpu)
        ):
            raise ValueError(f"{path} 第 {i + 1} 项的线程耗时与输入记录不对应")
        rate = 0
        pacing = ""
        if groups == BURSTS and (
            type(row.get("keysPerFrame")) is not int or row["keysPerFrame"] != 8
            or not samples_ok(row.get("commits"), size) or min(row["commits"]) == 0
        ):
            raise ValueError(f"{path} 第 {i + 1} 项的按键批次或界面提交计数无效")
        if groups == SUSTAINED:
            rate = row.get("rate")
            # Older samples used thread::sleep exclusively.
            pacing = row.get("pacing", "sleep")
            if pacing not in ("sleep", "kqueue"):
                raise ValueError(f"{path} 第 {i + 1} 项的定时方式无效")
            wait, elapsed = row.get("readyUs"), row.get("responseUs")
            if (type(rate) is not int or rate <= 0 or not samples_ok(elapsed, size)
                    or not samples_ok(wait, size)
                    or any(c - a - b not in (0, 1) for a, b, c in zip(wait, samples, elapsed))):
                raise ValueError(f"{path} 第 {i + 1} 项缺少有效的输入频率、排队或完整响应计时")
            stalls[phase].append(count_stalls(wait, samples, elapsed))
            samples = elapsed
        # Only break down the actual peak. The longest CPU sample and
        # longest wait may have happened on entirely different keystrokes.
        position = samples.index(max(samples))
        if phase not in peaks or samples[position] > peaks[phase].elapsed:
            peaks[phase] = Peak(
                len(phases[phase]) + 1, position + 1, samples[position],
                row["readyUs"][position] if rate else None, row["frameUs"][position],
                cpu[position] if cpu is not None else None,
            )
        phases[phase].append(samples)
        conditions.add((row["workers"], row["block"], rate, pacing))
    if len(conditions) != 1:
        raise ValueError(f"{path} 混用了不同负载、段落、输入频率或定时方式")
    workers, block, rate, pacing = conditions.pop()
    return Run(workers, block, phases, peaks, stalls, rate, pacing)


def percentile(ordered: list[int], ratio: float) -> int:
    return ordered[math.ceil(len(ordered) * ratio) - 1]


def compare(before: Run, after: Run) -> bool:
    if before.workers != after.workers or before.block != after.block:
        raise ValueError("两版的后台线程数或输入段落不同")
    if before.phases.keys() != after.phases.keys() or before.rate != after.rate:
        raise ValueError("两版的输入场景或输入频率不同")
    if before.pacing != after.pacing:
        raise ValueError("两版的定时方式不同，请用相同的 --pacing 复测")
    groups = tuple(before.phases)
    rounds = len(before.phases[groups[0]])
    if len(before.phases[groups[0]][0]) != len(after.phases[groups[0]][0]):
        raise ValueError("两版每轮输入次数不同")
    if rounds != len(after.phases[groups[0]]):
        raise ValueError("两版的测量轮次不同")
    print(f"两版各 {rounds} 轮，{before.workers} 个后台线程，第 {before.block + 1} 个段落")
    passed = True
    if before.rate:
        print(f"每秒 {before.rate} 次，定时方式 {before.pacing}，按计划输入时刻计时，包含系统排队")
    for phase in groups:
        current = after.phases[phase]
        # 始终从每帧数据重算。单轮的分位数不能用来合并分位数。
        old, new = (
            sorted(v for batch in run.phases[phase] for v in batch)
            for run in (before, after)
        )
        previous, total = (sum(v >= LIMIT_US for v in samples) for samples in (old, new))
        print(f"{phase} · ≥50 ms {previous} → {total} / {len(new)}")
        for name, q in (("P50", 0.50), ("P95", 0.95), ("P99", 0.99), ("最长", 1.0)):
            a, b = percentile(old, q), percentile(new, q)
            print(f"  {name}  {a / 1000:.3f} → {b / 1000:.3f} ms")
        for name, run in (("旧版", before), ("新版", after)):
            peak = run.peaks[phase]
            wait = f" · 开始前等待 {peak.wait / 1000:.3f} ms" if peak.wait is not None else ""
            cpu = f"{peak.cpu / 1000:.3f} ms" if peak.cpu is not None else "无数据"
            print(f"  {name}峰值在第 {peak.run} 轮第 {peak.index} 次{wait}"
                  f" · 处理耗时 {peak.frame / 1000:.3f} ms · 其中线程 CPU {cpu}")
            if run.rate and peak.elapsed >= LIMIT_US:
                stats = run.stalls[phase]
                print(f"  {name}达到阈值的输入 · 开始前已超时 {sum(s.late for s in stats)}"
                      f" · 开始未超时但处理超时 {sum(s.frame for s in stats)}"
                      f" · 仅合计超时 {sum(s.combined for s in stats)}"
                      f" · 最长连续 {max(s.longest for s in stats)} 次")
        if groups in (PANELS, BURSTS):
            if new[-1] >= LIMIT_US:
                print("  多面板单次更新达到或超过 50 ms，请检查峰值所在的输入")
                passed = False
            deviations = [
                statistics.pstdev(percentile(sorted(r), .99) for r in run.phases[phase])
                for run in (before, after)
            ]
            if rounds > 1:
                print(f"  各轮 P99 标准差  {deviations[0]/1000:.3f} → {deviations[1]/1000:.3f} ms")
                if deviations[1] > deviations[0]:
                    print("  多面板各轮 P99 波动增大，请交替复测")
                    passed = False
            if percentile(new, .99) > percentile(old, .99):
                print("  多面板 P99 上升，请交替复测")
                passed = False
        if groups == SUSTAINED and new[-1] >= LIMIT_US:
            print("  固定节奏下有单次响应达到或超过 50 ms，请检查等待和处理时间")
            passed = False
        if groups == SUSTAINED and max(new) > max(old):
            print("  含排队的响应峰值上升，请交替复测")
            passed = False
        if total > previous:
            print(f"  慢帧增加了 {total - previous} 次")
            passed = False
        for i, batch in enumerate(current, 1):
            if percentile(sorted(batch), 0.99) >= LIMIT_US:
                print(f"  新版第 {i} 轮 P99 达到或超过 50 ms")
                passed = False
    return passed


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path, help="旧版 JSON")
    parser.add_argument("after", type=Path, help="新版 JSON")
    args = parser.parse_args()
    try:
        passed = compare(read_run(args.before), read_run(args.after))
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
