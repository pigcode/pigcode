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


def panels() -> list[dict]:
    return [dict(phase=bench.PANELS[0], n=120, workers=12, block=5001, verified=True,
                 frameUs=[1_500] * 120) for _ in range(3)]


def sustained() -> list[dict]:
    return [dict(phase=name, n=120, workers=12, block=4974, verified=True, rate=15,
                 frameUs=[1_500] * 120, readyUs=[300] * 120, responseUs=[1_800] * 120)
            for name in bench.SUSTAINED]


def read(rows: list[dict]) -> bench.Run:
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "frames.json"
        path.write_text(json.dumps(rows), encoding="utf-8")
        return bench.read_run(path)


def passes(before: list[dict], after: list[dict]) -> bool:
    with contextlib.redirect_stdout(io.StringIO()):
        return bench.compare(read(before), read(after))


class FrameComparison(unittest.TestCase):
    def test_peak_breakdown_uses_the_exact_input_in_the_right_run(self):
        rows = sustained() + sustained()
        for row in rows:
            row["cpuUs"] = [1_499] * 120
        row = rows[-1]
        row["frameUs"][17] = 35_000
        row["readyUs"][17] = 12_000
        row["responseUs"][17] = 47_000
        row["cpuUs"][17] = 860
        row["readyUs"][3] = 20_000
        row["responseUs"][3] = 21_500
        run = read(rows)
        self.assertEqual(run.peaks["续写"], bench.Peak(2, 18, 47_000, 12_000, 35_000, 860))
        self.assertFalse(passes(sustained() + sustained(), rows))

    def test_clock_missing_or_unavailable_never_becomes_a_zero(self):
        self.assertIsNone(read(panels()).peaks[bench.PANELS[0]].cpu)
        rows = panels()
        rows[0]["cpuUs"] = [None] * 120
        self.assertIsNone(read(rows).peaks[bench.PANELS[0]].cpu)
        for bad in (None, [], [1] * 119, [True] * 120, [-1] * 120):
            rows[0]["cpuUs"] = bad
            with self.subTest(bad=str(bad)[:8]), self.assertRaises(ValueError):
                read(rows)

    def test_individual_stalls_count_even_when_p99_passes(self):
        self.assertFalse(passes(samples(2), samples(6)))
        self.assertTrue(passes(samples(6), samples(2)))

    def test_faster_find_cannot_hide_slower_typing(self):
        self.assertFalse(passes(samples(6), samples(1, "正文")))

    def test_same_count_in_a_single_round_can_fail_p99(self):
        together = samples(1)
        together[1]["frameUs"][-1] = 50_001
        self.assertFalse(passes(samples(2), together))

    def test_one_longer_panel_stall_does_not_hide_behind_a_faster_p99(self):
        old, new = panels(), panels()
        old[0]["frameUs"][:2] = [80_518, 56_628]
        new[0]["frameUs"][0] = 101_556
        self.assertFalse(passes(old, new))
        self.assertFalse(passes(new, new))

    def test_panels_check_pooled_p99_and_variation_between_runs(self):
        uniform = panels()
        for row in uniform:
            row["frameUs"][:2] = [3_000, 3_000]
        self.assertFalse(passes(panels(), uniform))
        self.assertTrue(passes(uniform, panels()))
        # Identical pooled P99, different distribution across rounds.
        variable = panels()
        variable[0]["frameUs"][:6] = [3_000] * 6
        self.assertFalse(passes(uniform, variable))
        self.assertTrue(passes(variable, uniform))

    def test_keyboard_bursts_require_eight_keys_and_a_visible_commit(self):
        rows = [r | dict(phase="连续按键", keysPerFrame=8, commits=[2] * 120) for r in panels()]
        self.assertTrue(passes(rows, rows))
        for patch in (dict(keysPerFrame=1), dict(commits=[0]*120), dict(commits=None)):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                read([rows[0] | patch])
        with self.assertRaises(ValueError):
            passes(rows, panels())

    def test_sustained_checks_peak_including_queue_in_each_phase(self):
        for k, _ in enumerate(bench.SUSTAINED):
            rows = sustained()
            rows[k]["readyUs"][0] = 13_500
            rows[k]["responseUs"][0] = 15_001  # rounded microseconds
            self.assertFalse(passes(sustained(), rows))
            self.assertTrue(passes(rows, sustained()))

    def test_queue_backlog_is_not_counted_twice_or_joined_across_rounds(self):
        rows = sustained() + sustained()
        for row, index, waiting, active in [
            (rows[1], -3, 302_948, 47_933),
            (rows[1], -2, 100_804, 77_391),
            (rows[1], -1, 31_644, 136_336),
            (rows[3], 0, 25_000, 25_000),
        ]:
            row["readyUs"][index] = waiting
            row["frameUs"][index] = active
            row["responseUs"][index] = waiting + active
        self.assertEqual(read(rows).stalls["续写"], [
            bench.Stalls(2, 1, 0, 3), bench.Stalls(0, 0, 1, 1)])
        self.assertFalse(passes(rows, rows))

    def test_a_single_missed_deadline_cannot_hide_behind_the_old_peak(self):
        rows = sustained()
        rows[0]["readyUs"][90] = 48_500
        rows[0]["responseUs"][90] = 50_000
        self.assertFalse(passes(rows, rows))
        self.assertTrue(passes(rows, sustained()))

    def test_extended_samples_cannot_be_mixed_with_short_or_truncated_runs(self):
        extended = sustained()
        for row in extended:
            for key in ("frameUs", "readyUs", "responseUs"):
                row[key] *= 4
            row["n"] = 480
        self.assertTrue(passes(extended, extended))
        with self.assertRaises(ValueError):
            passes(extended, sustained())
        with self.assertRaises(ValueError):
            read([extended[0], sustained()[1]])
        extended[-1]["responseUs"].pop()
        with self.assertRaises(ValueError):
            read(extended)

    def test_deadline_mode_cannot_be_mistaken_for_a_product_speedup(self):
        regular = sustained()
        exact = [row | {"pacing": "kqueue"} for row in regular]
        self.assertTrue(passes(regular, [r | {"pacing": "sleep"} for r in regular]))
        self.assertTrue(passes(exact, exact))
        with self.assertRaises(ValueError):
            passes(regular, exact)
        with self.assertRaises(ValueError):
            read([regular[0], exact[1]])
        for name in ("", "unknown", None, []):
            with self.subTest(name=name), self.assertRaises(ValueError):
                read([r | {"pacing": name} for r in regular])

    def test_reject_invalid_queue_timing_rate_or_scenario(self):
        for patch in (dict(rate=0), dict(readyUs=None), dict(responseUs=[500] * 120),
                      dict(readyUs=[False] * 120), dict(responseUs=[2_000] * 120)):
            rows = sustained()
            rows[0].update(patch)
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                read(rows)
        with self.assertRaises(ValueError):
            passes(sustained(), [row | dict(rate=30) for row in sustained()])
        with self.assertRaises(ValueError):
            passes(sustained(), samples(0))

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
