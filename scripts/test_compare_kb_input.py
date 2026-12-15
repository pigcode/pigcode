"""逐帧回归判定。使用合成数据，无需启动桌面端或施加系统负载。"""
from __future__ import annotations

import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest

import compare_kb_input as bench


def samples(stalls: int, phase: str = "同时查找") -> list[dict]:
    rows = []
    for i in range(6):
        for name in bench.PHASES:
            values = [1_500] * 120
            if i < stalls and name == phase:
                values[0] = 50_000
            # 错误的汇总值不应影响判定。每轮只有一个慢帧时单轮 P99 仍然达标。
            rows.append(dict(phase=name, n=120, workers=12, block=4974, verified=True,
                             frameUs=values, over50=0, p99Us=1_500, passed=True))
    return rows


def read(rows: list[dict]) -> bench.Run:
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "frames.json"
        path.write_text(json.dumps(rows), encoding="utf-8")
        return bench.read_run(path)


def passes(before: list[dict], after: list[dict]) -> bool:
    with contextlib.redirect_stdout(io.StringIO()):
        return bench.compare(read(before), read(after))


class FrameComparison(unittest.TestCase):
    def test_individual_stalls_count_even_when_p99_passes(self):
        self.assertFalse(passes(samples(2), samples(6)))
        self.assertTrue(passes(samples(6), samples(2)))

    def test_faster_find_cannot_hide_slower_typing(self):
        self.assertFalse(passes(samples(6), samples(1, "正文")))

    def test_same_count_in_a_single_round_can_fail_p99(self):
        together = samples(1)
        together[1]["frameUs"][-1] = 50_001
        self.assertFalse(passes(samples(2), together))

    def test_reject_incomplete_or_unverified_rows(self):
        for patch in (dict(verified=False), dict(n=119), dict(frameUs=[True] * 120),
                      dict(frameUs=[-1] * 120), dict(workers=8), dict(phase="正文")):
            rows = samples(2)
            rows[-1].update(patch)
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                read(rows)

    def test_compare_only_like_conditions(self):
        for patch in (dict(workers=0), dict(block=7)):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                passes(samples(2), [row | patch for row in samples(2)])
        with self.assertRaises(ValueError):
            passes(samples(2), samples(2)[:-2])


if __name__ == "__main__":
    unittest.main()
