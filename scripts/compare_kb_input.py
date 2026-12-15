#!/usr/bin/env python3
"""比较两份 benchmark_kb_input.py --desktop --output 的原始计时。"""
from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
from typing import NamedTuple

PHASES = ("正文", "同时查找")
LIMIT_US = 50_000


class Run(NamedTuple):
    workers: int
    block: int
    phases: dict[str, list[list[int]]]


def read_run(path: Path) -> Run:
    rows = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(rows, list) or not rows or len(rows) % len(PHASES):
        raise ValueError(f"{path} 缺少完整的桌面端测量轮次")
    phases: dict[str, list[list[int]]] = {phase: [] for phase in PHASES}
    conditions = set()
    for i, row in enumerate(rows):
        phase = PHASES[i % len(PHASES)]
        if not isinstance(row, dict) or row.get("phase") != phase or row.get("verified") is not True:
            raise ValueError(f"{path} 第 {i + 1} 项缺少已校验的「{phase}」数据")
        samples = row.get("frameUs")
        if (
            not isinstance(samples, list)
            or len(samples) != 120
            or row.get("n") != len(samples)
            or any(type(v) is not int or v < 0 for v in samples)
            or any(type(row.get(k)) is not int or row[k] < 0 for k in ("workers", "block"))
        ):
            raise ValueError(f"{path} 第 {i + 1} 项的帧数、耗时或测量条件无效")
        phases[phase].append(samples)
        conditions.add((row["workers"], row["block"]))
    if len(conditions) != 1:
        raise ValueError(f"{path} 混用了不同负载或段落")
    workers, block = conditions.pop()
    return Run(workers, block, phases)


def percentile(ordered: list[int], ratio: float) -> int:
    return ordered[math.ceil(len(ordered) * ratio) - 1]


def compare(before: Run, after: Run) -> bool:
    if before.workers != after.workers or before.block != after.block:
        raise ValueError("两版的后台线程数或输入段落不同")
    rounds = len(before.phases[PHASES[0]])
    if rounds != len(after.phases[PHASES[0]]):
        raise ValueError("两版的测量轮次不同")
    print(f"两版各 {rounds} 轮，{before.workers} 个后台线程，第 {before.block + 1} 个段落")
    passed = True
    for phase in PHASES:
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
